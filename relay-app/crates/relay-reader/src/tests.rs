use super::*;
use crate::config::ReaderConfig;
use crate::state::{
    compute_archive_tree_stats, ArchiveTreeStats, ClipRelayReaderApp, ItemDetail, ListNavStep,
    NativeCopyPayload, NavSection, PreviewLoaded, ReaderEvent,
};
use crate::theme::{self, macos_light_for, FontScalePreset, MacPalette};
use crate::worker::{
    format_reader_preview_text, load_preview_with_cache, prepare_native_copy_payload, send_status,
};
use cpui::{App, Key, Shortcut, Ui, Waker, Window};
use relay_core::direct_paste::{CapturedPasteTarget, TargetWindow, DEFAULT_PASTE_TARGET_TTL};
use relay_core::hotkey::{HotkeyParseError, HotkeyStatus, DEFAULT_READER_HOTKEY};
use relay_core::ingest::{
    build_outbound_payload_from_loaded, is_plain_text_excluded, save_item_bytes_to_disk,
    LoadedRelayItem,
};
use relay_core::protocol::{ActiveArchiveCache, ArchiveEntryMeta};
use relay_core::storage::{ItemKind, RelayDb, RelayItemSummary};
use relay_ui_common::{MultipartState, ThemeChoice};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn extract_production_rs_source(raw: &str) -> Option<String> {
    let normalized = raw.replace("\r\n", "\n");
    if normalized
        .lines()
        .any(|line| line.trim() == "#![cfg(test)]")
    {
        return None;
    }
    let lines: Vec<&str> = normalized.lines().collect();
    let mut cut_at = lines.len();
    for i in 0..lines.len() {
        if lines[i].trim() == "#[cfg(test)]" {
            if let Some(next_non_empty) = lines[i + 1..].iter().find(|l| !l.trim().is_empty()) {
                let next = next_non_empty.trim();
                if next.starts_with("mod ") && next.contains('{') {
                    cut_at = i;
                    break;
                }
            }
        }
    }
    let prod = lines[..cut_at].join("\n");
    let has_prod_code = prod.lines().any(|line| {
        let trimmed = line.trim();
        !trimmed.is_empty() && !trimmed.starts_with("//")
    });
    if !has_prod_code {
        return None;
    }
    Some(prod)
}

fn collect_production_rs_sources_under(src_root: &Path) -> Vec<(PathBuf, String)> {
    fn walk(dir: &Path, out: &mut Vec<(PathBuf, String)>) {
        let mut entries: Vec<_> = std::fs::read_dir(dir)
            .expect("read src dir")
            .map(|e| e.expect("dir entry").path())
            .collect();
        entries.sort();
        for path in entries {
            if path.is_dir() {
                if path.file_name().and_then(|n| n.to_str()) == Some("tests") {
                    continue;
                }
                walk(&path, out);
            } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
                if path.file_name().and_then(|n| n.to_str()) == Some("tests.rs") {
                    continue;
                }
                let raw = std::fs::read_to_string(&path).expect("read rs source");
                if let Some(prod) = extract_production_rs_source(&raw) {
                    out.push((path, prod));
                }
            }
        }
    }
    let mut out = Vec::new();
    walk(src_root, &mut out);
    out
}

fn collect_production_rs_sources() -> Vec<(PathBuf, String)> {
    let src_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let out = collect_production_rs_sources_under(&src_root);
    assert!(
        !out.is_empty(),
        "expected production .rs files under {}",
        src_root.display()
    );
    out
}

#[test]
fn collect_production_rs_sources_skips_tests_dir_and_cfg_test_only_files() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    std::fs::create_dir_all(root.join("native_host/tests")).expect("mkdir native_host/tests");
    std::fs::write(
        root.join("main.rs"),
        "#[cfg(test)]\nmod tests;\nfn main() { let _ = 1; }\n",
    )
    .expect("write main.rs");
    std::fs::write(root.join("tests.rs"), "fn top_level_test() {}\n").expect("write tests.rs");
    std::fs::write(
        root.join("native_host/tests/mod.rs"),
        "fn nested_test_dir_file() {}\n",
    )
    .expect("write native_host/tests/mod.rs");
    std::fs::write(
        root.join("native_host/tests/benchmarks.rs"),
        "fn nested_bench_file() {}\n",
    )
    .expect("write native_host/tests/benchmarks.rs");
    std::fs::write(
        root.join("inner_cfg_test_only.rs"),
        "#![cfg(test)]\nfn inner_attr_test() {}\n",
    )
    .expect("write inner_cfg_test_only.rs");
    std::fs::write(
        root.join("inline_cfg_test_only.rs"),
        "#[cfg(test)]\nmod extra_tests {\n    fn only_test() {}\n}\n",
    )
    .expect("write inline_cfg_test_only.rs");
    std::fs::write(
        root.join("mixed.rs"),
        "pub fn prod_fn() {}\n\n#[cfg(test)]\nmod tests {\n    fn test_only() {}\n}\n",
    )
    .expect("write mixed.rs");

    let collected = collect_production_rs_sources_under(root);
    let names: Vec<String> = collected
        .iter()
        .map(|(p, _)| p.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/"))
        .collect();
    assert_eq!(names, vec!["main.rs", "mixed.rs"]);
    assert!(
        collected[0].1.contains("fn main()"),
        "main.rs must not be truncated at `#[cfg(test)] mod tests;`"
    );
    assert!(collected[1].1.contains("pub fn prod_fn()"));
    assert!(
        !collected[1].1.contains("fn test_only()"),
        "inline #[cfg(test)] mod tests block must be stripped"
    );
}
use cpui::{Context, Offscreen};
use relay_core::ingest::ingest_text;
use relay_core::protocol::ArchiveReassembler;
use relay_core::storage::RelaySettings;

#[test]
fn parses_quit_native_host_and_external_db_cli_modes() {
    assert_eq!(
        parse_launch_mode_from(["clip-relay-reader.exe"]),
        ReaderLaunchMode::Gui(None)
    );
    assert_eq!(
        parse_launch_mode_from(["clip-relay-reader.exe", "--quit"]),
        ReaderLaunchMode::QuitRunning
    );
    assert_eq!(
        parse_launch_mode_from(["clip-relay-reader.exe", "--native-host"]),
        ReaderLaunchMode::NativeHost
    );
    assert_eq!(
        parse_launch_mode_from([
            "clip-relay-reader.exe",
            "chrome-extension://aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/"
        ]),
        ReaderLaunchMode::NativeHost
    );
    assert_eq!(
        parse_launch_mode_from(["clip-relay-reader.exe", r"C:\data\backup.db"]),
        ReaderLaunchMode::Gui(Some(PathBuf::from(r"C:\data\backup.db")))
    );
}

#[test]
fn renders_all_macos_reader_views_offscreen_in_light_and_dark_themes() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_path = tmp.path().join("reader_ui.db");
    let mut db = RelayDb::open_path(&db_path).expect("open db");
    let mut ra = ArchiveReassembler::default();
    let settings = RelaySettings::default();

    let bc = "File: src/app.rs\n```rust\npub fn demo() -> u32 { 7 }\n```\n\nFile: .env\n```dotenv\nTOKEN=secret\n```\n";
    let _ = ingest_text(&mut db, &mut ra, bc.to_string(), &settings).expect("ingest code");
    let _ = ingest_text(&mut db, &mut ra, "只读模式纯文本条目".to_string(), &settings)
        .expect("ingest text");
    db.prepare_clean_close();
    drop(db);

    let mut app = ClipRelayReaderApp::new(ReaderConfig::default(), Some(db_path));
    app.bg_started = true; // Avoid spawning PipeServer/watcher threads in pure offscreen test
    assert_eq!(app.items.len(), 2);

    let mut target = Offscreen::new(1080.0, 720.0, 1.0).expect("offscreen");
    let mut ctx_light = Context::new(macos_light_for(FontScalePreset::Standard));
    let mut ctx_dark = Context::new(macos_dark_for(FontScalePreset::Standard));

    for section in [
        NavSection::Overview,
        NavSection::AllItems,
        NavSection::Bridge,
        NavSection::Preferences,
    ] {
        app.nav = section;
        ctx_light.frame(&mut target, &mut app);
        ctx_dark.frame(&mut target, &mut app);
    }
}

#[test]
fn reader_preview_cache_bypasses_sqlite_on_hits_and_evicts_on_switch() {
    use relay_core::ingest::ingest_paths;
    use relay_core::protocol::ActiveArchiveCacheStats;

    let tmp = tempfile::tempdir().expect("tempdir");
    let db_path = tmp.path().join("reader_cache.db");
    let db_path_other = tmp.path().join("reader_other.db");
    let dir_a = tmp.path().join("repo_a");
    let dir_b = tmp.path().join("repo_b");
    std::fs::create_dir_all(dir_a.join("src")).unwrap();
    std::fs::create_dir_all(dir_b.join("src")).unwrap();
    for i in 0..10 {
        std::fs::write(
            dir_a.join(format!("src/a_{i}.ts")),
            format!("export const a = {i};\n"),
        )
        .unwrap();
    }
    std::fs::write(dir_b.join("src/b_0.ts"), "export const b = 99;\n").unwrap();

    let mut db = RelayDb::open_path(&db_path).expect("open db");
    let settings = RelaySettings::default();
    let (item_a, _) = ingest_paths(&mut db, &[dir_a], &settings).expect("ingest a");
    let (item_b, _) = ingest_paths(&mut db, &[dir_b], &settings).expect("ingest b");
    db.prepare_clean_close();
    drop(db);

    let cache = ActiveArchiveCache::new();
    let hint_a = Some((item_a.kind, item_a.blob_sha256.clone()));

    // First preview opens SQLite read-only once and populates cache
    let first = load_preview_with_cache(
        &db_path,
        &cache,
        &item_a.id,
        hint_a.clone(),
        "repo_a/src/a_0.ts",
    )
    .expect("first preview");
    assert_eq!(String::from_utf8_lossy(&first.bytes), "export const a = 0;\n");
    assert_eq!(
        cache.stats(),
        ActiveArchiveCacheStats { hits: 0, misses: 1 }
    );

    // Temporarily move DB file away so any SQLite open_read_only call would fail!
    let moved_db = tmp.path().join("reader_cache_hidden.db");
    std::fs::rename(&db_path, &moved_db).expect("rename db away");

    // Next 9 previews on different files inside Archive A must succeed from cache alone
    for i in 1..10 {
        let data = load_preview_with_cache(
            &db_path,
            &cache,
            &item_a.id,
            hint_a.clone(),
            &format!("repo_a/src/a_{i}.ts"),
        )
        .expect("cached preview without sqlite");
        assert_eq!(
            String::from_utf8_lossy(&data.bytes),
            format!("export const a = {i};\n")
        );
    }
    assert_eq!(
        cache.stats(),
        ActiveArchiveCacheStats { hits: 9, misses: 1 }
    );

    // Restore DB file and verify app-level eviction on item switch and DB switch
    std::fs::rename(&moved_db, &db_path).expect("restore db");
    let mut app = ClipRelayReaderApp::new(ReaderConfig::default(), Some(db_path.clone()));
    app.bg_started = true;
    let _ = load_preview_with_cache(
        &db_path,
        &app.archive_cache,
        &item_a.id,
        hint_a.clone(),
        "repo_a/src/a_0.ts",
    )
    .expect("warm app cache");
    assert_eq!(
        app.archive_cache.cached_sha256().as_deref(),
        Some(item_a.blob_sha256.as_str())
    );

    // Switching selected item to Archive B immediately evicts Archive A
    app.select_item(item_b.id.clone());
    assert!(app.archive_cache.cached_sha256().is_none());

    // Warm with Archive B, then switch DB path -> clears cache
    let _ = load_preview_with_cache(
        &db_path,
        &app.archive_cache,
        &item_b.id,
        Some((item_b.kind, item_b.blob_sha256.clone())),
        "repo_b/src/b_0.ts",
    )
    .expect("warm b");
    assert_eq!(
        app.archive_cache.cached_sha256().as_deref(),
        Some(item_b.blob_sha256.as_str())
    );
    app.switch_db_path(db_path_other, false);
    assert!(app.archive_cache.cached_sha256().is_none());
    assert_eq!(app.archive_cache.cached_bytes(), 0);

    // Concurrent cache misses on the same archive coalesce to a single load
    let sf_cache = Arc::new(ActiveArchiveCache::new());
    let barrier = Arc::new(std::sync::Barrier::new(6));
    let mut handles = Vec::new();
    for i in 0..6 {
        let db_p = db_path.clone();
        let cache_c = Arc::clone(&sf_cache);
        let barrier_c = Arc::clone(&barrier);
        let id_c = item_a.id.clone();
        let hint_c = Some((item_a.kind, item_a.blob_sha256.clone()));
        handles.push(std::thread::spawn(move || {
            barrier_c.wait();
            let data = load_preview_with_cache(
                &db_p,
                &cache_c,
                &id_c,
                hint_c,
                &format!("repo_a/src/a_{i}.ts"),
            )
            .expect("concurrent reader preview");
            assert_eq!(
                String::from_utf8_lossy(&data.bytes),
                format!("export const a = {i};\n")
            );
        }));
    }
    for h in handles {
        h.join().unwrap();
    }
    assert_eq!(
        sf_cache.stats(),
        ActiveArchiveCacheStats { hits: 5, misses: 1 }
    );

    // Entering mini mode has no preview pane and must release cached archive memory.
    let _ = load_preview_with_cache(
        &db_path,
        &app.archive_cache,
        &item_a.id,
        hint_a.clone(),
        "repo_a/src/a_0.ts",
    )
    .expect("repopulate cache before mini mode");
    assert_eq!(
        app.archive_cache.cached_sha256().as_deref(),
        Some(item_a.blob_sha256.as_str())
    );
    app.set_mini_mode(true);
    assert!(app.archive_cache.cached_sha256().is_none());
    assert_eq!(app.archive_cache.cached_bytes(), 0);

    // Content-addressed singleflight load by blob_sha256 must not fail with "条目不存在"
    // when the leader's item_id was deleted while the shared blob still exists.
    let shared_cache = ActiveArchiveCache::new();
    let loaded = load_preview_with_cache(
        &db_path,
        &shared_cache,
        "deleted-leader-item-id",
        hint_a,
        "repo_a/src/a_3.ts",
    )
    .expect("content-addressed blob load should succeed despite stale leader item_id");
    assert_eq!(String::from_utf8_lossy(&loaded.bytes), "export const a = 3;\n");
}

#[test]
fn debounces_rapid_search_input_and_clears_immediately_on_empty_query() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_path = tmp.path().join("reader_search_debounce.db");
    let mut db = RelayDb::open_path(&db_path).expect("open db");
    let mut ra = ArchiveReassembler::default();
    let settings = RelaySettings::default();

    let archive = match ingest_text(
        &mut db,
        &mut ra,
        "File: src/reader_target_mod.rs\n```rust\npub fn ok() -> bool { true }\n```\n"
            .to_string(),
        &settings,
    )
    .unwrap()
    {
        relay_core::ingest::TextIngestOutcome::Stored(it) => it,
        _ => panic!("expected stored"),
    };
    let _ = ingest_text(&mut db, &mut ra, "Unrelated note".to_string(), &settings).unwrap();
    db.prepare_clean_close();
    drop(db);

    let mut app = ClipRelayReaderApp::new(ReaderConfig::default(), Some(db_path));
    app.bg_started = true;
    let t0 = Instant::now();

    for (idx, partial) in ["r", "re", "rea", "reader_target_mod.rs"]
        .into_iter()
        .enumerate()
    {
        app.search_query = partial.to_string();
        let dispatched = app.sync_search_query_at(t0 + Duration::from_millis((idx as u64) * 35));
        assert!(!dispatched, "should not dispatch during rapid typing at step {idx}");
        assert_eq!(app.search_debounce.seq(), 0);
    }

    // Before 175ms elapsed from last keystroke (t0 + 105ms + 175ms = t0 + 280ms)
    assert!(!app.sync_search_query_at(t0 + Duration::from_millis(240)));
    assert_eq!(app.search_debounce.seq(), 0);

    // After debounce window elapses, exactly one search is dispatched
    assert!(app.sync_search_query_at(t0 + Duration::from_millis(290)));
    assert_eq!(app.search_debounce.seq(), 1);
    assert_eq!(app.search_debounce.last_dispatched(), "reader_target_mod.rs");

    // Wait for async read-only search result
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        app.drain_events();
        if app.search_match_ids.is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(app
        .search_match_ids
        .as_ref()
        .map(|ids| ids.contains(&archive.id) && ids.len() == 1)
        .unwrap_or(false));

    // Edit and backspace back to the prior query within the debounce window:
    // Scheduled clears search_match_ids, so backspacing must re-schedule and re-dispatch.
    app.search_query = "reader_target_mod.rsx".to_string();
    assert!(!app.sync_search_query_at(t0 + Duration::from_millis(300)));
    assert!(app.search_match_ids.is_none());
    assert_eq!(
        app.search_debounce.pending_query(),
        Some("reader_target_mod.rsx")
    );

    app.search_query = "reader_target_mod.rs".to_string();
    let backspace_at = t0 + Duration::from_millis(350);
    assert!(!app.sync_search_query_at(backspace_at));
    assert!(app.search_match_ids.is_none());
    assert_eq!(
        app.search_debounce.pending_query(),
        Some("reader_target_mod.rs")
    );
    assert_eq!(
        app.search_debounce.pending_deadline(),
        Some(backspace_at + relay_ui_common::SEARCH_DEBOUNCE_WINDOW)
    );
    assert_eq!(app.search_debounce.seq(), 1);

    // Before the re-scheduled deadline elapses, no dispatch occurs
    assert!(!app.sync_search_query_at(backspace_at + Duration::from_millis(100)));
    assert_eq!(app.search_debounce.seq(), 1);

    // Once the re-scheduled deadline elapses, search dispatches again and restores matches
    assert!(app.sync_search_query_at(backspace_at + relay_ui_common::SEARCH_DEBOUNCE_WINDOW));
    assert_eq!(app.search_debounce.seq(), 2);
    assert_eq!(app.search_debounce.last_dispatched(), "reader_target_mod.rs");

    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        app.drain_events();
        if app.search_match_ids.is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(app
        .search_match_ids
        .as_ref()
        .map(|ids| ids.contains(&archive.id) && ids.len() == 1)
        .unwrap_or(false));

    // Clearing query immediately resets search results without debounce
    app.search_query.clear();
    assert!(!app.sync_search_query_at(
        backspace_at + relay_ui_common::SEARCH_DEBOUNCE_WINDOW + Duration::from_millis(10)
    ));
    assert!(app.search_match_ids.is_none());
    assert!(app.search_debounce.last_dispatched().is_empty());
    assert!(app.search_debounce.pending_query().is_none());
    assert!(app.search_debounce.pending_deadline().is_none());
}

#[test]
fn native_copy_applies_temp_unchecked_overrides_for_redacted_plain_text() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_path = tmp.path().join("reader_native_copy_redact.db");
    let mut db = RelayDb::open_path(&db_path).expect("open db");
    let mut ra = ArchiveReassembler::default();
    let settings = RelaySettings::default();

    let aws_key = ["AKIA", "9X8Y7Z6W5V4U3T2S"].concat();
    let secret_text = format!("export AWS_ACCESS_KEY_ID={aws_key}\n");
    let item = match ingest_text(&mut db, &mut ra, secret_text, &settings).unwrap() {
        relay_core::ingest::TextIngestOutcome::Stored(it) => it,
        _ => panic!("expected stored plain text"),
    };
    assert!(!item.unchecked_paths.is_empty());
    db.prepare_clean_close();
    drop(db);

    // Before redaction (no override): native copy must refuse excluded secret plain text
    let err = prepare_native_copy_payload(&db_path, &item.id, None, false)
        .err()
        .expect("excluded plain text must fail native copy before redaction");
    assert!(err.contains("一键脱敏"));

    // After one-click redaction in read-only reader: relay.db is untouched,
    // temp_unchecked_overrides clears the plain-text exclusion in memory, and native copy succeeds!
    let empty_override: Vec<String> = Vec::new();
    match prepare_native_copy_payload(&db_path, &item.id, Some(&empty_override), true)
        .expect("redacted plain text with temp_unchecked_overrides must succeed")
    {
        NativeCopyPayload::Text { text, .. } => {
            assert!(text.contains("[REDACTED:AWS_ACCESS_KEY]"));
            assert!(!text.contains(&aws_key));
        }
        _ => panic!("expected NativeCopyPayload::Text"),
    }

    // After undo (override restored to DB default): native copy is blocked again
    assert!(prepare_native_copy_payload(
        &db_path,
        &item.id,
        Some(&item.unchecked_paths),
        false
    )
    .is_err());
}

#[test]
fn cached_archive_preview_still_applies_redaction_on_cache_hit() {
    use relay_core::protocol::ActiveArchiveCacheStats;

    let tmp = tempfile::tempdir().expect("tempdir");
    let db_path = tmp.path().join("reader_cache_hit_redact_preview.db");
    let mut db = RelayDb::open_path(&db_path).expect("open db");
    let mut ra = ArchiveReassembler::default();
    let settings = RelaySettings::default();

    let aws_key = ["AKIA", "9X8Y7Z6W5V4U3T2S"].concat();
    let blockclip = format!(
        "File: src/config.ts\n```ts\nexport const AWS_KEY = \"{aws_key}\";\n```\n"
    );
    let item = match ingest_text(&mut db, &mut ra, blockclip, &settings).unwrap() {
        relay_core::ingest::TextIngestOutcome::Stored(it) => it,
        _ => panic!("expected stored archive"),
    };
    let entry_path = item.manifest[0].path.clone();
    let hint = Some((item.kind, item.blob_sha256.clone()));
    db.prepare_clean_close();
    drop(db);

    let cache = ActiveArchiveCache::new();

    // 1. Cold load warms cache (miss = 1, hit = 0), unredacted preview contains raw secret
    let cold = load_preview_with_cache(&db_path, &cache, &item.id, hint.clone(), &entry_path)
        .expect("cold load");
    let cold_text = format_reader_preview_text(&cold, false);
    assert!(cold_text.contains(&aws_key));
    assert_eq!(cache.stats(), ActiveArchiveCacheStats { hits: 0, misses: 1 });

    // 2. Warm load hits cache (miss = 1, hit = 1) and with is_redacted=true must redact!
    let warm = load_preview_with_cache(&db_path, &cache, &item.id, hint, &entry_path)
        .expect("warm load");
    let warm_text = format_reader_preview_text(&warm, true);
    assert!(warm_text.contains("[REDACTED:AWS_ACCESS_KEY]"));
    assert!(
        !warm_text.contains(&aws_key),
        "cache-hit reader preview must not leak raw secret when redacted"
    );
    assert_eq!(cache.stats(), ActiveArchiveCacheStats { hits: 1, misses: 1 });
}

#[test]
fn reader_redaction_uncheck_then_recheck_secret_file_still_restores_exclusion_on_undo() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_path = tmp.path().join("reader_toggle_secret_cb.db");
    let mut db = RelayDb::open_path(&db_path).expect("open db");
    let mut ra = ArchiveReassembler::default();
    let settings = RelaySettings::default();

    let aws_key = ["AKIA", "6M5N4P3Q2R1S0T9U"].concat();
    let blockclip = format!(
        "File: src/config.ts\n```ts\nexport const AWS_KEY = \"{aws_key}\";\n```\n\
         File: src/readme.md\n```md\n# hello\n```\n"
    );
    let item = match ingest_text(&mut db, &mut ra, blockclip, &settings).unwrap() {
        relay_core::ingest::TextIngestOutcome::Stored(it) => it,
        _ => panic!("expected stored archive"),
    };
    let config_path = item
        .manifest
        .iter()
        .find(|m| m.path.ends_with("src/config.ts"))
        .unwrap()
        .path
        .clone();
    let readme_path = item
        .manifest
        .iter()
        .find(|m| m.path.ends_with("src/readme.md"))
        .unwrap()
        .path
        .clone();
    assert!(item.unchecked_paths.contains(&config_path));
    db.prepare_clean_close();
    drop(db);

    let mut app = ClipRelayReaderApp::new(ReaderConfig::default(), Some(db_path));
    app.bg_started = true;
    app.detail_cache.insert(
        item.id.clone(),
        Arc::new(ItemDetail {
            manifest: item.manifest.clone(),
            default_unchecked: item.unchecked_paths.clone(),
        }),
    );

    // 1. Enable redaction -> src/config.ts is auto-rechecked in session view.
    app.apply_redaction_toggle(&item.id, item.kind, true);
    assert!(app.redacted_items.contains(&item.id));
    assert!(!app.effective_unchecked_for(&item.id).contains(&config_path));

    // 2. While redacted, user manually unchecks src/config.ts and also unchecks src/readme.md.
    app.apply_temp_unchecked_override(
        &item.id,
        vec![config_path.clone(), readme_path.clone()],
    );
    assert!(app.effective_unchecked_for(&item.id).contains(&config_path));
    assert!(app.effective_unchecked_for(&item.id).contains(&readme_path));

    // 3. Still redacted, user re-checks src/config.ts (leaving only src/readme.md unchecked).
    app.apply_temp_unchecked_override(&item.id, vec![readme_path.clone()]);
    assert!(!app.effective_unchecked_for(&item.id).contains(&config_path));

    // 4. Undo redaction -> src/config.ts MUST be excluded again while keeping src/readme.md unchecked.
    app.apply_redaction_toggle(&item.id, item.kind, false);
    assert!(!app.redacted_items.contains(&item.id));
    let restored = app.effective_unchecked_for(&item.id);
    assert!(
        restored.contains(&config_path),
        "undoing redaction in relay-reader must restore exclusion of src/config.ts"
    );
    assert!(
        restored.contains(&readme_path),
        "undoing redaction must preserve manual uncheck of normal file src/readme.md"
    );
}

fn color_dist(a: cpui::Color, b: cpui::Color) -> f32 {
    let dr = a.r - b.r;
    let dg = a.g - b.g;
    let db = a.b - b.b;
    (dr * dr + dg * dg + db * db).sqrt()
}

#[test]
fn mini_mode_action_button_hover_colors_stay_distinct_from_row_hover_in_light_and_dark() {
    for (name, theme) in [
        ("light", theme::macos_light()),
        ("dark", theme::macos_dark()),
    ] {
        let pal = MacPalette::for_theme(&theme);
        for (label, c) in [
            ("row_hover_bg", pal.row_hover_bg),
            ("btn_bg", pal.btn_bg),
            ("btn_border", pal.btn_border),
            ("btn_hover_bg", pal.btn_hover_bg),
            ("btn_hover_border", pal.btn_hover_border),
            ("accent", theme.accent),
            ("accent_hover", theme.accent_hover),
        ] {
            assert!(
                c.a >= 0.99,
                "{name} {label} must be opaque to prevent hover alpha flash"
            );
        }
        assert!(
            color_dist(pal.btn_bg, pal.row_hover_bg) >= 0.04,
            "{name} mini button bg must stay distinct from hovered row"
        );
        assert!(
            color_dist(pal.btn_hover_bg, pal.row_hover_bg) >= 0.04,
            "{name} mini button hover bg must not blend into hovered row"
        );
        assert!(
            color_dist(pal.btn_hover_bg, theme.muted) >= 0.04,
            "{name} mini button hover bg must not blend into theme.muted"
        );
        assert!(
            color_dist(pal.btn_hover_border, pal.row_hover_bg) >= 0.12,
            "{name} mini button hover border must stay clearly visible on hovered row"
        );
        assert!(
            color_dist(theme.accent_hover, pal.row_hover_bg) >= 0.25,
            "{name} connected AI inject button hover bg must stand out on hovered row"
        );
    }
}

#[test]
fn mini_mode_and_full_mode_render_cleanly_in_light_and_dark_themes() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_path = tmp.path().join("reader_render_regression.db");
    let mut db = RelayDb::open_path(&db_path).expect("open db");
    let mut ra = ArchiveReassembler::default();
    let settings = RelaySettings::default();
    let _ = ingest_text(
        &mut db,
        &mut ra,
        "File: src/app.rs\n```rust\nfn main() {}\n```\n".to_string(),
        &settings,
    )
    .expect("ingest archive");
    let _ = ingest_text(&mut db, &mut ra, "plain text note".to_string(), &settings)
        .expect("ingest text");
    let items = db.list_item_summaries().expect("list");
    let stats = db.stats().expect("stats");
    db.prepare_clean_close();
    drop(db);

    let mut app = ClipRelayReaderApp::new(ReaderConfig::default(), Some(db_path));
    app.bg_started = true;
    app.items = items;
    app.stats = stats;
    app.selected_id = app.items.first().map(|it| it.id.clone());

    // 1. Render mini mode (both disconnected and connected) in dark & light themes
    app.mini_mode = true;
    let mut mini_target = Offscreen::new(390.0, 580.0, 1.0).expect("mini offscreen");
    for connected in [false, true] {
        app.bridge_clients = if connected { 1 } else { 0 };
        let mut ctx_dark = Context::new(theme::macos_dark());
        ctx_dark.frame(&mut mini_target, &mut app);
        let mut ctx_light = Context::new(theme::macos_light());
        ctx_light.frame(&mut mini_target, &mut app);
    }

    // 2. Render full mode across Overview / AllItems / Bridge / Preferences nav tabs in dark & light themes
    app.mini_mode = false;
    let mut full_target = Offscreen::new(1020.0, 680.0, 1.0).expect("full offscreen");
    for nav in [
        NavSection::Overview,
        NavSection::AllItems,
        NavSection::Bridge,
        NavSection::Preferences,
    ] {
        app.nav = nav;
        let mut ctx_dark = Context::new(theme::macos_dark());
        ctx_dark.frame(&mut full_target, &mut app);
        let mut ctx_light = Context::new(theme::macos_light());
        ctx_light.frame(&mut full_target, &mut app);
    }
}

#[test]
fn reader_close_to_tray_consumes_pending_hide_in_ui_and_disables_popups_outside() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_path = tmp.path().join("reader_close_regression.db");
    let mut db = RelayDb::open_path(&db_path).expect("open db");
    let mut ra = ArchiveReassembler::default();
    let settings = RelaySettings::default();
    let item = match ingest_text(
        &mut db,
        &mut ra,
        "File: src/lib.rs\n```rust\npub fn ok() {}\n```\n".to_string(),
        &settings,
    )
    .expect("ingest")
    {
        relay_core::ingest::TextIngestOutcome::Stored(it) => it,
        _ => panic!("expected stored"),
    };
    let blob_ref = db.get_item_blob_ref(&item.id).unwrap().unwrap();
    let raw_bytes = db.get_blob_by_sha256(&blob_ref.blob_sha256).unwrap();
    db.prepare_clean_close();
    drop(db);

    let mut app = ClipRelayReaderApp::new(ReaderConfig::default(), Some(db_path));
    app.bg_started = true;
    let mut target = Offscreen::new(900.0, 620.0, 1.0).expect("offscreen");
    let mut ctx = Context::new(theme::macos_dark());
    let open_out = ctx.frame(&mut target, &mut app);
    assert!(!open_out.hide_window);

    // Seed active archive cache to verify hiding to tray clears it immediately
    let _ = app
        .archive_cache
        .get_or_load(&blob_ref.blob_sha256, || {
            relay_core::protocol::IndexedZipArchive::new(raw_bytes.clone())
        })
        .expect("seed cache");
    assert_eq!(
        app.archive_cache.cached_sha256().as_deref(),
        Some(blob_ref.blob_sha256.as_str())
    );

    // When pending_hide_to_tray is flagged (e.g. close_requested -> false), next ui() frame
    // must emit hide_window=true immediately and clear archive_cache without waiting for App::update().
    app.pending_hide_to_tray = true;
    let hide_out = ctx.frame(&mut target, &mut app);
    assert!(
        hide_out.hide_window,
        "reader ui() must emit hide_window=true immediately on pending_hide_to_tray"
    );
    assert!(
        !app.pending_hide_to_tray,
        "ui() must consume pending_hide_to_tray immediately"
    );
    assert!(
        app.archive_cache.cached_sha256().is_none(),
        "hiding to tray must evict cached archive immediately"
    );

    // Without tray initialized, close_requested() must allow immediate window close
    assert!(app.close_requested(Window::MAIN));

    // Guard against re-enabling popups_outside(true) which pushed tooltips far to the right
    for (path, prod_src) in collect_production_rs_sources() {
        assert!(
            !prod_src.contains(".popups_outside(true)"),
            "{} must keep popups_outside disabled so tooltips stay anchored inside window",
            path.display()
        );
    }
}

#[test]
fn mini_mode_cold_cache_redaction_toggle_unblocks_and_reblocks_all_export_paths() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_path = tmp.path().join("mini_redaction_cold.db");
    let mut db = RelayDb::open_path(&db_path).expect("open db");
    let mut ra = ArchiveReassembler::default();
    let settings = RelaySettings::default();
    let aws_key = ["AKIA", "9X8Y7Z6W5V4U3T2S"].concat();
    let secret_item = match ingest_text(
        &mut db,
        &mut ra,
        format!("AWS_ACCESS_KEY_ID={aws_key}\n"),
        &settings,
    )
    .expect("ingest secret")
    {
        relay_core::ingest::TextIngestOutcome::Stored(it) => it,
        _ => panic!("expected stored secret item"),
    };
    let clean_item = match ingest_text(
        &mut db,
        &mut ra,
        "clean companion note\n".to_string(),
        &settings,
    )
    .expect("ingest clean")
    {
        relay_core::ingest::TextIngestOutcome::Stored(it) => it,
        _ => panic!("expected stored clean item"),
    };
    db.prepare_clean_close();
    drop(db);

    let mut app = ClipRelayReaderApp::new(ReaderConfig::default(), Some(db_path.clone()));
    app.bg_started = true;
    app.mini_mode = true;
    assert!(
        app.detail_cache.is_empty(),
        "mini-mode must start with cold detail_cache"
    );
    let secret_summary = app
        .items
        .iter()
        .find(|it| it.id == secret_item.id)
        .expect("secret summary loaded");
    assert!(secret_summary.plain_text_secret_excluded);

    // 1. Before redaction: native copy, single AI export, merge export, and browser push all fail
    assert!(prepare_native_copy_payload(
        &db_path,
        &secret_item.id,
        app.temp_unchecked_overrides
            .get(&secret_item.id)
            .map(|v| v.as_slice()),
        app.redacted_items.contains(&secret_item.id),
    )
    .is_err());
    assert!(native_host::prepare_export_bytes_with_shutdown(
        &db_path,
        std::slice::from_ref(&secret_item.id),
        &app.temp_unchecked_overrides,
        &app.redacted_items,
        false,
        false,
        500,
        None,
    )
    .is_err());

    // 2. Enable redaction in mini-mode while detail_cache is cold
    app.apply_redaction_toggle(&secret_item.id, ItemKind::Text, true);
    assert!(app.redacted_items.contains(&secret_item.id));
    assert_eq!(
        app.temp_unchecked_overrides.get(&secret_item.id),
        Some(&Vec::<String>::new())
    );

    // 2a. Native copy succeeds with masked secret
    match prepare_native_copy_payload(
        &db_path,
        &secret_item.id,
        app.temp_unchecked_overrides
            .get(&secret_item.id)
            .map(|v| v.as_slice()),
        app.redacted_items.contains(&secret_item.id),
    )
    .expect("redacted native copy")
    {
        NativeCopyPayload::Text { text, .. } => {
            assert!(text.contains("[REDACTED:AWS_ACCESS_KEY]"));
            assert!(!text.contains(&aws_key));
        }
        _ => panic!("expected text payload"),
    }

    // 2b. Single-item AI export & browser push path succeeds with masked secret
    let single_push = native_host::prepare_export_bytes_with_shutdown(
        &db_path,
        std::slice::from_ref(&secret_item.id),
        &app.temp_unchecked_overrides,
        &app.redacted_items,
        false,
        false,
        500,
        None,
    )
    .expect("redacted single export/push");
    let single_text = String::from_utf8(single_push.raw_bytes).expect("utf8");
    assert!(single_text.contains("[REDACTED:AWS_ACCESS_KEY]"));
    assert!(!single_text.contains(&aws_key));

    // 2c. Multi-item merge copy / browser push succeeds with masked secret
    let merged = native_host::prepare_export_bytes_with_shutdown(
        &db_path,
        &[secret_item.id.clone(), clean_item.id.clone()],
        &app.temp_unchecked_overrides,
        &app.redacted_items,
        false,
        false,
        500,
        None,
    )
    .expect("redacted merge export");
    assert!(!merged.is_plain_text);
    assert_eq!(merged.file_count, 2);

    // 3. Undo redaction in mini-mode restores default exclusion so unredacted exports fail again
    app.apply_redaction_toggle(&secret_item.id, ItemKind::Text, false);
    assert!(!app.redacted_items.contains(&secret_item.id));
    assert!(!app.temp_unchecked_overrides.contains_key(&secret_item.id));
    assert!(prepare_native_copy_payload(
        &db_path,
        &secret_item.id,
        app.temp_unchecked_overrides
            .get(&secret_item.id)
            .map(|v| v.as_slice()),
        app.redacted_items.contains(&secret_item.id),
    )
    .is_err());
    assert!(native_host::prepare_export_bytes_with_shutdown(
        &db_path,
        std::slice::from_ref(&secret_item.id),
        &app.temp_unchecked_overrides,
        &app.redacted_items,
        false,
        false,
        500,
        None,
    )
    .is_err());
    // Multi-item merge export [secret, clean] must also be blocked again after undoing redaction.
    let merge_err = native_host::prepare_export_bytes_with_shutdown(
        &db_path,
        &[secret_item.id.clone(), clean_item.id.clone()],
        &app.temp_unchecked_overrides,
        &app.redacted_items,
        false,
        false,
        500,
        None,
    )
    .expect_err("merge after undo must be blocked while secret item is excluded");
    assert!(
        merge_err.contains("默认排除") || merge_err.contains("一键脱敏"),
        "unexpected merge block error: {merge_err}"
    );

    // 4. Cold -> Warm roundtrip: enable redaction in mini-mode (cold detail_cache),
    // then warm-load detail_cache as when expanding into full-mode inspector, then undo
    // redaction in full-mode inspector -> default exclusion must be restored.
    assert!(app.detail_cache.is_empty());
    app.apply_redaction_toggle(&secret_item.id, ItemKind::Text, true);
    assert!(app.redacted_items.contains(&secret_item.id));
    assert_eq!(
        app.temp_unchecked_overrides.get(&secret_item.id),
        Some(&Vec::<String>::new())
    );

    let loaded_meta = RelayDb::with_read_only_retry(&db_path, |ro| {
        ro.get_item_meta(&secret_item.id)
    })
    .expect("read db meta")
    .expect("meta exists");
    app.detail_cache.insert(
        secret_item.id.clone(),
        Arc::new(ItemDetail {
            manifest: loaded_meta.manifest,
            default_unchecked: loaded_meta.unchecked_paths,
        }),
    );
    assert!(
        app.effective_unchecked_for(&secret_item.id).is_empty(),
        "while redacted, warm inspector must see empty effective unchecked list"
    );

    // Now undo redaction from warm inspector
    app.apply_redaction_toggle(&secret_item.id, ItemKind::Text, false);
    assert!(!app.redacted_items.contains(&secret_item.id));
    assert!(!app.temp_unchecked_overrides.contains_key(&secret_item.id));
    assert!(
        !app.effective_unchecked_for(&secret_item.id).is_empty(),
        "undoing cold-enabled redaction after warm load must restore DB unchecked_paths"
    );
    assert!(prepare_native_copy_payload(
        &db_path,
        &secret_item.id,
        app.temp_unchecked_overrides
            .get(&secret_item.id)
            .map(|v| v.as_slice()),
        app.redacted_items.contains(&secret_item.id),
    )
    .is_err());

    // 5. Read-only DB invariant: relay.db still has original unchecked_paths intact
    let db_meta = RelayDb::with_read_only_retry(&db_path, |ro| {
        ro.get_item_meta(&secret_item.id)
    })
    .expect("read db")
    .expect("meta exists");
    assert!(is_plain_text_excluded(&db_meta));
}

#[test]
fn mini_mode_row_expand_and_multipart_expand_switch_nav_to_item_view() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_path = tmp.path().join("mini_expand_nav.db");
    let mut db = RelayDb::open_path(&db_path).expect("open db");
    let mut ra = ArchiveReassembler::default();
    let settings = RelaySettings::default();
    let text_item = match ingest_text(&mut db, &mut ra, "hello mini row\n".to_string(), &settings)
        .expect("ingest")
    {
        relay_core::ingest::TextIngestOutcome::Stored(it) => it,
        _ => panic!("expected stored"),
    };
    db.prepare_clean_close();
    drop(db);

    let mut app = ClipRelayReaderApp::new(ReaderConfig::default(), Some(db_path));
    app.bg_started = true;

    // 1. Clicking a row in mini-mode from Overview / Bridge / Preferences exits mini-mode,
    // switches to AllItems, selects the item, and starts loading its inspector detail.
    for start_nav in [
        NavSection::Overview,
        NavSection::Bridge,
        NavSection::Preferences,
        NavSection::Archives, // text item doesn't match Archives filter
    ] {
        app.mini_mode = true;
        app.nav = start_nav;
        app.selected_id = None;
        app.detail_loading_id = None;
        app.expand_to_item_inspector(text_item.id.clone());
        assert!(!app.mini_mode, "row click must exit mini_mode");
        assert_eq!(
            app.nav,
            NavSection::AllItems,
            "row click from {start_nav:?} must switch to AllItems"
        );
        assert_eq!(app.selected_id.as_deref(), Some(text_item.id.as_str()));
        assert_eq!(
            app.detail_loading_id.as_deref(),
            Some(text_item.id.as_str())
        );
    }

    // 2. Expanding mini-mode while multipart is active switches non-item nav to AllItems
    let mut copied = HashSet::new();
    copied.insert(0);
    app.multipart = Some(MultipartState {
        archive_name: "large-repo.zip".to_string(),
        parts: vec!["p1".into(), "p2".into(), "p3".into()],
        copied_parts: copied,
        last_copied_idx: 0,
    });
    for start_nav in [
        NavSection::Overview,
        NavSection::Bridge,
        NavSection::Preferences,
    ] {
        app.mini_mode = true;
        app.nav = start_nav;
        app.set_mini_mode(false);
        assert!(!app.mini_mode);
        assert_eq!(
            app.nav,
            NavSection::AllItems,
            "expanding with active multipart from {start_nav:?} must switch to AllItems"
        );
    }

    // 3. Expanding without multipart preserves Overview nav
    app.multipart = None;
    app.mini_mode = true;
    app.nav = NavSection::Overview;
    app.set_mini_mode(false);
    assert_eq!(app.nav, NavSection::Overview);

    // 4. next_multipart_index picks the next uncopied part
    let mut copied2 = HashSet::new();
    copied2.insert(0);
    copied2.insert(1);
    let mp = MultipartState {
        archive_name: "demo.zip".to_string(),
        parts: vec!["p1".into(), "p2".into(), "p3".into(), "p4".into()],
        copied_parts: copied2,
        last_copied_idx: 1,
    };
    assert_eq!(ClipRelayReaderApp::next_multipart_index(&mp), 2);

    // 5. mini_multipart_window bounds visible parts to at most 10 (2 rows of 5) around focus
    assert_eq!(ClipRelayReaderApp::mini_multipart_window(8, 0, 10), 0..8);
    assert_eq!(ClipRelayReaderApp::mini_multipart_window(10, 9, 10), 0..10);
    assert_eq!(ClipRelayReaderApp::mini_multipart_window(40, 0, 10), 0..10);
    assert_eq!(ClipRelayReaderApp::mini_multipart_window(40, 15, 10), 10..20);
    assert_eq!(ClipRelayReaderApp::mini_multipart_window(40, 39, 10), 30..40);
}

#[test]
fn mini_mode_renders_secret_controls_multipart_bar_and_busy_footer_at_320px_min_width() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_path = tmp.path().join("mini_320_render.db");
    let mut db = RelayDb::open_path(&db_path).expect("open db");
    let mut ra = ArchiveReassembler::default();
    let settings = RelaySettings::default();
    let aws_key = ["AKIA", "9X8Y7Z6W5V4U3T2S"].concat();
    let secret_item = match ingest_text(
        &mut db,
        &mut ra,
        format!("PROD_AWS_KEY={aws_key}\n"),
        &settings,
    )
    .expect("ingest secret")
    {
        relay_core::ingest::TextIngestOutcome::Stored(it) => it,
        _ => panic!("expected stored"),
    };
    let _ = ingest_text(
        &mut db,
        &mut ra,
        "File: src/main.rs\n```rust\nfn main() {}\n```\n".to_string(),
        &settings,
    )
    .expect("ingest archive");
    let _ = ingest_text(&mut db, &mut ra, "Regular plain note\n".to_string(), &settings)
        .expect("ingest clean");
    db.prepare_clean_close();
    drop(db);

    // Verify opaque redaction shield button colors and contrast against row_hover_bg in both themes
    for (name, theme) in [("light", theme::macos_light()), ("dark", theme::macos_dark())] {
        let pal = MacPalette::for_theme(&theme);
        for (label, c) in [
            ("pill_danger_bg", pal.pill_danger_bg),
            ("pill_danger_border", pal.pill_danger_border),
            ("pill_danger_fg", pal.pill_danger_fg),
            ("pill_ok_bg", pal.pill_ok_bg),
            ("pill_ok_border", pal.pill_ok_border),
            ("pill_ok_fg", pal.pill_ok_fg),
            ("nav_active_bg", pal.nav_active_bg),
            ("card_bg", pal.card_bg),
        ] {
            assert!(c.a >= 0.99, "{name} {label} must be opaque");
        }
        assert!(
            color_dist(pal.pill_danger_bg, pal.row_hover_bg) >= 0.04,
            "{name} unredacted shield bg must stay distinct from hovered row"
        );
        assert!(
            color_dist(pal.pill_danger_border, pal.row_hover_bg) >= 0.12,
            "{name} unredacted shield hover bg/border must not blend into hovered row"
        );
        assert!(
            color_dist(pal.pill_danger_fg, pal.row_hover_bg) >= 0.25,
            "{name} unredacted shield hover border/icon must stand out on hovered row"
        );
        assert!(
            color_dist(pal.pill_ok_bg, pal.row_hover_bg) >= 0.04,
            "{name} redacted shield bg must stay distinct from hovered row"
        );
        assert!(
            color_dist(pal.pill_ok_border, pal.row_hover_bg) >= 0.12,
            "{name} redacted shield hover bg/border must not blend into hovered row"
        );
        assert!(
            color_dist(pal.pill_ok_fg, pal.row_hover_bg) >= 0.25,
            "{name} redacted shield hover border/icon must stand out on hovered row"
        );
    }

    let mut app = ClipRelayReaderApp::new(ReaderConfig::default(), Some(db_path));
    app.bg_started = true;
    app.mini_mode = true;
    app.bridge_clients = 1;
    app.busy_count = 1;
    app.status_text = "正在导出大归档…".to_string();
    let mut copied = HashSet::new();
    for idx in 0..12 {
        copied.insert(idx);
    }
    app.multipart = Some(MultipartState {
        archive_name: "clip-relay-workspace-archive.zip".to_string(),
        parts: (1..=36).map(|i| format!("part-{i}")).collect(),
        copied_parts: copied,
        last_copied_idx: 11,
    });

    let dump = std::env::var_os("CLIP_RELAY_DUMP_SCREENSHOTS").is_some();
    let dump_dir = std::env::temp_dir();
    let save_png = |target: &Offscreen, filename: &str| {
        let path = dump_dir.join(filename);
        let snap = target.snapshot();
        let mut rgba = Vec::with_capacity((snap.width * snap.height * 4) as usize);
        for &px in &snap.pixels {
            let r = ((px >> 16) & 0xff) as u8;
            let g = ((px >> 8) & 0xff) as u8;
            let b = (px & 0xff) as u8;
            rgba.extend_from_slice(&[r, g, b, 255]);
        }
        image::save_buffer(
            &path,
            &rgba,
            snap.width,
            snap.height,
            image::ColorType::Rgba8,
        )
        .expect("save screenshot png");
    };

    // Render at minimum width 320x420 (and Comfort font scale) to verify no overflow or list starvation
    let mut target_320 = Offscreen::new(320.0, 460.0, 1.0).expect("320 offscreen");
    let mut ctx_light = Context::new(theme::macos_light_for(theme::FontScalePreset::Comfort));
    let mut ctx_dark = Context::new(theme::macos_dark_for(theme::FontScalePreset::Comfort));
    ctx_light.frame(&mut target_320, &mut app);
    if dump {
        save_png(&target_320, "mini_mode_320_light_unredacted.png");
    }
    ctx_dark.frame(&mut target_320, &mut app);
    if dump {
        save_png(&target_320, "mini_mode_320_dark_unredacted.png");
    }

    // Toggle redaction on secret item and render again at 390x580
    app.apply_redaction_toggle(&secret_item.id, ItemKind::Text, true);
    let mut target_390 = Offscreen::new(390.0, 580.0, 1.0).expect("390 offscreen");
    let mut ctx_light_std = Context::new(theme::macos_light());
    let mut ctx_dark_std = Context::new(theme::macos_dark());
    ctx_light_std.frame(&mut target_390, &mut app);
    if dump {
        save_png(&target_390, "mini_mode_390_light_redacted.png");
    }
    ctx_dark_std.frame(&mut target_390, &mut app);
    if dump {
        save_png(&target_390, "mini_mode_390_dark_redacted.png");
    }
}

fn wait_until_reader_idle(app: &mut ClipRelayReaderApp) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while app.busy_count > 0 && Instant::now() < deadline {
        app.drain_events();
        if app.busy_count > 0 {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    app.drain_events();
    assert_eq!(app.busy_count, 0, "async reader task timed out");
}

#[test]
fn keyboard_list_navigation_and_actions_in_full_and_mini_mode() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_path = tmp.path().join("reader_keyboard.db");
    let mut db = RelayDb::open_path(&db_path).expect("open db");
    let mut ra = ArchiveReassembler::default();
    let settings = RelaySettings::default();

    let _ = ingest_text(&mut db, &mut ra, "first plain text entry".to_string(), &settings)
        .expect("ingest text 1");
    std::thread::sleep(Duration::from_millis(5));
    let bc = "File: src/lib.rs\n```rust\npub fn hi() {}\n```\n";
    let _ = ingest_text(&mut db, &mut ra, bc.to_string(), &settings).expect("ingest code");
    std::thread::sleep(Duration::from_millis(5));
    let _ = ingest_text(&mut db, &mut ra, "third plain text entry".to_string(), &settings)
        .expect("ingest text 3");
    db.prepare_clean_close();
    drop(db);

    let clip_sink = Arc::new(Mutex::new(Vec::<String>::new()));
    let mut app = ClipRelayReaderApp::new(ReaderConfig::default(), Some(db_path));
    app.bg_started = true;
    app.test_clipboard_sink = Some(Arc::clone(&clip_sink));
    app.nav = NavSection::AllItems;
    assert_eq!(app.items.len(), 3);
    let id0 = app.items[0].id.clone();
    let id1 = app.items[1].id.clone();
    let id2 = app.items[2].id.clone();
    assert_eq!(app.selected_id.as_deref(), Some(id0.as_str()));

    let mut target = Offscreen::new(1080.0, 720.0, 1.0).expect("offscreen");
    let mut ctx = Context::new(macos_light_for(FontScalePreset::Standard));
    ctx.frame(&mut target, &mut app);

    // ArrowDown -> id1, ArrowDown -> id2, ArrowDown clamps at id2
    ctx.input.push_key(Key::Down);
    ctx.frame(&mut target, &mut app);
    assert_eq!(app.selected_id.as_deref(), Some(id1.as_str()));
    assert!(!app.scroll_to_selected, "scroll_to_selected consumed during settle pass");

    // Direct step_selection sets scroll_to_selected, which the next frame consumes via ui.scroll_to_row
    app.step_selection(ListNavStep::Down);
    assert_eq!(app.selected_id.as_deref(), Some(id2.as_str()));
    assert!(app.scroll_to_selected);
    ctx.frame(&mut target, &mut app);
    assert!(!app.scroll_to_selected);

    ctx.input.push_key(Key::Down);
    ctx.frame(&mut target, &mut app);
    assert_eq!(app.selected_id.as_deref(), Some(id2.as_str()));

    // Home -> id0, End -> id2, Up -> id1
    ctx.input.push_key(Key::Home);
    ctx.frame(&mut target, &mut app);
    assert_eq!(app.selected_id.as_deref(), Some(id0.as_str()));

    ctx.input.push_key(Key::End);
    ctx.frame(&mut target, &mut app);
    assert_eq!(app.selected_id.as_deref(), Some(id2.as_str()));

    ctx.input.push_key(Key::Up);
    ctx.frame(&mut target, &mut app);
    assert_eq!(app.selected_id.as_deref(), Some(id1.as_str()));

    // Absent selected_id fallback: Down -> first, Up -> last
    app.selected_id = None;
    ctx.input.push_key(Key::Down);
    ctx.frame(&mut target, &mut app);
    assert_eq!(app.selected_id.as_deref(), Some(id0.as_str()));

    app.selected_id = None;
    ctx.input.push_key(Key::Up);
    ctx.frame(&mut target, &mut app);
    assert_eq!(app.selected_id.as_deref(), Some(id2.as_str()));

    // Space toggles checked_ids; Escape clears checked_ids
    ctx.input.push_key(Key::Space);
    ctx.frame(&mut target, &mut app);
    assert!(app.checked_ids.contains(&id2));
    ctx.input.push_key(Key::Space);
    ctx.frame(&mut target, &mut app);
    assert!(!app.checked_ids.contains(&id2));
    ctx.input.push_key(Key::Space);
    ctx.frame(&mut target, &mut app);
    assert!(app.checked_ids.contains(&id2));
    ctx.input.push_key(Key::Escape);
    ctx.frame(&mut target, &mut app);
    assert!(app.checked_ids.is_empty());

    // Full-mode Enter triggers copy_for_ai into test clipboard sink (no OS clipboard pollution)
    wait_until_reader_idle(&mut app);
    clip_sink.lock().unwrap().clear();
    app.status_text.clear();
    ctx.input.push_key(Key::Enter);
    ctx.frame(&mut target, &mut app);
    wait_until_reader_idle(&mut app);
    assert!(!app.status_is_error, "unexpected error: {:?}", app.status_text);
    assert_eq!(clip_sink.lock().unwrap().len(), 1);
    assert!(clip_sink.lock().unwrap()[0].contains("first plain text entry"));

    // Full-mode Ctrl+Enter triggers send_to_browser (sets bridge status when pipe_server is None)
    app.status_text.clear();
    ctx.input.push_shortcut(Shortcut::command(Key::Enter));
    ctx.frame(&mut target, &mut app);
    assert!(
        app.status_text.contains("本地桥接服务尚未就绪"),
        "Expected bridge status, got {:?}",
        app.status_text
    );

    // Focus search input via Ctrl+F: Up/Down/Enter/Ctrl+Enter work, Space/Home/End do not hijack
    ctx.input.push_shortcut(Shortcut::command('f'));
    ctx.frame(&mut target, &mut app);
    ctx.frame(&mut target, &mut app); // focus applied to search text_input

    app.selected_id = Some(id0.clone());
    ctx.input.push_key(Key::Down);
    ctx.frame(&mut target, &mut app);
    assert_eq!(app.selected_id.as_deref(), Some(id1.as_str()));

    ctx.input.push_key(Key::Space);
    ctx.frame(&mut target, &mut app);
    assert!(app.checked_ids.is_empty(), "Space in search input must not toggle selection");

    ctx.input.push_key(Key::End);
    ctx.frame(&mut target, &mut app);
    assert_eq!(app.selected_id.as_deref(), Some(id1.as_str()), "End in search input must not jump list");

    // Enter while search query changed before debounce returns must clear stale search_match_ids
    // and export the newly matched item rather than the stale match.
    clip_sink.lock().unwrap().clear();
    app.search_match_ids = Some([id0.clone()].into_iter().collect());
    app.search_query = "first plain".to_string();
    ctx.input.push_key(Key::Enter);
    ctx.frame(&mut target, &mut app);
    wait_until_reader_idle(&mut app);
    assert_eq!(app.selected_id.as_deref(), Some(id2.as_str()));
    assert_eq!(clip_sink.lock().unwrap().len(), 1);
    assert!(clip_sink.lock().unwrap()[0].contains("first plain text entry"));

    // Ctrl+Enter while search input is focused still dispatches send_to_browser (not plain Enter)
    clip_sink.lock().unwrap().clear();
    app.status_text.clear();
    ctx.input.push_shortcut(Shortcut::command(Key::Enter));
    ctx.frame(&mut target, &mut app);
    wait_until_reader_idle(&mut app);
    assert!(
        app.status_text.contains("本地桥接服务尚未就绪"),
        "Expected bridge status on Ctrl+Enter in search input, got {:?}",
        app.status_text
    );
    assert!(
        clip_sink.lock().unwrap().is_empty(),
        "Ctrl+Enter must not also fire plain Enter copy"
    );

    // Non-item views (Bridge, Overview, Preferences) ignore list shortcuts
    app.search_query.clear();
    app.nav = NavSection::Bridge;
    app.selected_id = Some(id0.clone());
    let mut ctx_bridge = Context::new(macos_light_for(FontScalePreset::Standard));
    ctx_bridge.frame(&mut target, &mut app);
    ctx_bridge.input.push_key(Key::Down);
    ctx_bridge.frame(&mut target, &mut app);
    assert_eq!(app.selected_id.as_deref(), Some(id0.as_str()));

    // Empty filtered list safely no-ops (even with stale search_match_ids)
    app.nav = NavSection::AllItems;
    app.search_match_ids = Some([id0.clone()].into_iter().collect());
    app.search_query = "___no_matching_item___".to_string();
    let mut ctx_empty = Context::new(macos_light_for(FontScalePreset::Standard));
    ctx_empty.frame(&mut target, &mut app);
    wait_until_reader_idle(&mut app);
    clip_sink.lock().unwrap().clear();
    app.status_text.clear();
    for key in [Key::Down, Key::Up, Key::Home, Key::End, Key::Space, Key::Enter] {
        ctx_empty.input.push_key(key);
        ctx_empty.frame(&mut target, &mut app);
    }
    wait_until_reader_idle(&mut app);
    assert!(app.checked_ids.is_empty());
    assert!(clip_sink.lock().unwrap().is_empty());
    assert!(!app.status_text.contains("本地桥接服务尚未就绪"));

    // Mini-mode navigation, Space, Enter (native text vs archive AI copy), and Ctrl+Enter
    app.search_query.clear();
    app.mini_mode = true;
    app.selected_id = Some(id0.clone());
    let mut target_mini = Offscreen::new(390.0, 580.0, 1.0).expect("mini offscreen");
    let mut ctx_mini = Context::new(macos_light_for(FontScalePreset::Standard));
    ctx_mini.frame(&mut target_mini, &mut app);

    // Navigate down to code item (id1) and verify Enter triggers AI copy
    app.step_selection(ListNavStep::Down);
    assert_eq!(app.selected_id.as_deref(), Some(id1.as_str()));
    assert!(app.scroll_to_selected);

    wait_until_reader_idle(&mut app);
    clip_sink.lock().unwrap().clear();
    app.status_text.clear();
    ctx_mini.input.push_key(Key::Enter);
    ctx_mini.frame(&mut target_mini, &mut app);
    wait_until_reader_idle(&mut app);
    assert!(!app.scroll_to_selected, "scroll_to_selected consumed by mini list");
    assert!(!app.status_is_error, "unexpected error: {:?}", app.status_text);
    assert_eq!(clip_sink.lock().unwrap().len(), 1);
    assert!(
        clip_sink.lock().unwrap()[0].contains("<<<CLIP-RELAY-ARCHIVE-V1>>>"),
        "expected CLIP-RELAY-ARCHIVE-V1 payload, got {:?}",
        clip_sink.lock().unwrap()[0]
    );

    // Navigate to text item (id2) and verify Enter triggers native copy
    ctx_mini.input.push_key(Key::Down);
    ctx_mini.frame(&mut target_mini, &mut app);
    assert_eq!(app.selected_id.as_deref(), Some(id2.as_str()));
    wait_until_reader_idle(&mut app);
    clip_sink.lock().unwrap().clear();
    app.status_text.clear();
    ctx_mini.input.push_key(Key::Enter);
    ctx_mini.frame(&mut target_mini, &mut app);
    wait_until_reader_idle(&mut app);
    assert!(!app.status_is_error, "unexpected error: {:?}", app.status_text);
    assert_eq!(
        clip_sink.lock().unwrap().as_slice(),
        &["first plain text entry".to_string()]
    );

    // Space and Ctrl+Enter in mini-mode
    ctx_mini.input.push_key(Key::Space);
    ctx_mini.frame(&mut target_mini, &mut app);
    assert!(app.checked_ids.contains(&id2));

    app.status_text.clear();
    ctx_mini.input.push_shortcut(Shortcut::command(Key::Enter));
    ctx_mini.frame(&mut target_mini, &mut app);
    assert!(
        app.status_text.contains("本地桥接服务尚未就绪"),
        "Expected bridge status in mini-mode Ctrl+Enter, got {:?}",
        app.status_text
    );
}

#[test]
fn mini_mode_enter_blocks_secret_plain_text_and_allows_after_redaction() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_path = tmp.path().join("reader_mini_secret_enter.db");
    let mut db = RelayDb::open_path(&db_path).expect("open db");
    let mut ra = ArchiveReassembler::default();
    let settings = RelaySettings::default();

    let aws_key = ["AKIA", "9X8Y7Z6W5V4U3T2S"].concat();
    let secret_text = format!("AWS_ACCESS_KEY_ID={aws_key}\n");
    let secret_item = match ingest_text(&mut db, &mut ra, secret_text, &settings)
        .expect("ingest secret text")
    {
        relay_core::ingest::TextIngestOutcome::Stored(it) => it,
        _ => panic!("expected stored secret item"),
    };
    db.prepare_clean_close();
    drop(db);

    let clip_sink = Arc::new(Mutex::new(Vec::<String>::new()));
    let mut app = ClipRelayReaderApp::new(ReaderConfig::default(), Some(db_path));
    app.bg_started = true;
    app.mini_mode = true;
    app.test_clipboard_sink = Some(Arc::clone(&clip_sink));
    app.selected_id = Some(secret_item.id.clone());

    let mut target_mini = Offscreen::new(390.0, 580.0, 1.0).expect("mini offscreen");
    let mut ctx_mini = Context::new(macos_light_for(FontScalePreset::Standard));
    ctx_mini.frame(&mut target_mini, &mut app);

    // 1. Before redaction: pressing Enter in mini-mode must be blocked by secret guard
    app.status_text.clear();
    app.status_is_error = false;
    ctx_mini.input.push_key(Key::Enter);
    ctx_mini.frame(&mut target_mini, &mut app);
    wait_until_reader_idle(&mut app);
    assert!(
        app.status_is_error,
        "Enter on unredacted secret plain text in mini-mode must fail, got status={:?}",
        app.status_text
    );
    assert!(
        app.status_text.contains("默认排除") || app.status_text.contains("一键脱敏"),
        "unexpected secret block status: {:?}",
        app.status_text
    );
    assert!(
        clip_sink.lock().unwrap().is_empty(),
        "blocked secret item must never be written to clipboard"
    );

    // 2. Enable one-click redaction: pressing Enter in mini-mode must succeed with redacted text
    app.apply_redaction_toggle(&secret_item.id, ItemKind::Text, true);
    app.status_text.clear();
    app.status_is_error = false;
    ctx_mini.input.push_key(Key::Enter);
    ctx_mini.frame(&mut target_mini, &mut app);
    wait_until_reader_idle(&mut app);
    assert!(
        !app.status_is_error,
        "Enter after enabling redaction must succeed, got status={:?}",
        app.status_text
    );
    {
        let captured = clip_sink.lock().unwrap();
        assert_eq!(captured.len(), 1);
        assert!(
            captured[0].contains("[REDACTED:AWS_ACCESS_KEY]"),
            "expected redacted placeholder, got {:?}",
            captured[0]
        );
        assert!(
            !captured[0].contains(&aws_key),
            "raw secret must not appear in redacted clipboard output"
        );
    }

    // 3. Undo redaction: pressing Enter in mini-mode must block again
    app.apply_redaction_toggle(&secret_item.id, ItemKind::Text, false);
    app.status_text.clear();
    app.status_is_error = false;
    ctx_mini.input.push_key(Key::Enter);
    ctx_mini.frame(&mut target_mini, &mut app);
    wait_until_reader_idle(&mut app);
    assert!(app.status_is_error, "Enter after undoing redaction must be blocked again");
    assert_eq!(
        clip_sink.lock().unwrap().len(),
        1,
        "blocked Enter after undoing redaction must not write to clipboard"
    );
}

#[test]
fn plain_text_override_and_batch_combo_redaction_preserve_read_only_db() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_path = tmp.path().join("reader_override_batch_redact.db");
    let mut db = RelayDb::open_path(&db_path).expect("open db");
    let mut ra = ArchiveReassembler::default();
    let settings = RelaySettings::default();

    let aws_key_1 = ["AKIA", "9X8Y7Z6W5V4U3T2S"].concat();
    let aws_key_2 = ["AKIA", "1A2B3C4D5E6F7G8H"].concat();
    let text_1 = format!("export AWS_ACCESS_KEY_ID={aws_key_1}\n");
    let text_2 = format!("export BACKUP_KEY={aws_key_2}\n");

    let secret_1 = match ingest_text(&mut db, &mut ra, text_1.clone(), &settings)
        .expect("ingest secret 1")
    {
        relay_core::ingest::TextIngestOutcome::Stored(it) => it,
        _ => panic!("expected stored"),
    };
    let secret_2 = match ingest_text(&mut db, &mut ra, text_2.clone(), &settings)
        .expect("ingest secret 2")
    {
        relay_core::ingest::TextIngestOutcome::Stored(it) => it,
        _ => panic!("expected stored"),
    };
    let clean = match ingest_text(
        &mut db,
        &mut ra,
        "clean reader note\n".to_string(),
        &settings,
    )
    .expect("ingest clean")
    {
        relay_core::ingest::TextIngestOutcome::Stored(it) => it,
        _ => panic!("expected stored"),
    };
    db.prepare_clean_close();
    drop(db);

    let mut app = ClipRelayReaderApp::new(ReaderConfig::default(), Some(db_path.clone()));
    app.bg_started = true;
    app.checked_ids.insert(secret_1.id.clone());
    app.checked_ids.insert(secret_2.id.clone());
    app.checked_ids.insert(clean.id.clone());

    // 1. Both secret plain-text items are reported as blocked in multi-select
    let blocked = app.blocked_checked_plain_text_ids();
    assert_eq!(blocked.len(), 2);
    assert!(blocked.contains(&secret_1.id));
    assert!(blocked.contains(&secret_2.id));

    // Default native copy fails with both recovery paths mentioned
    let copy_err = prepare_native_copy_payload(
        &db_path,
        &secret_1.id,
        app.temp_unchecked_overrides
            .get(&secret_1.id)
            .map(Vec::as_slice),
        app.redacted_items.contains(&secret_1.id),
    )
    .err()
    .expect("blocked native copy must fail");
    assert!(copy_err.contains("一键脱敏") && copy_err.contains("允许原样导出"));

    // 2. Enable session-only plain-text override on secret_1 -> native copy, save, AI copy, browser send succeed UNREDACTED
    app.apply_plain_text_override_toggle(&secret_1.id, true);
    assert!(app.plain_text_override_items.contains(&secret_1.id));
    assert!(!app.redacted_items.contains(&secret_1.id));
    assert_eq!(
        app.temp_unchecked_overrides.get(&secret_1.id),
        Some(&Vec::<String>::new())
    );
    assert_eq!(app.blocked_checked_plain_text_ids(), vec![secret_2.id.clone()]);

    // Native copy succeeds unredacted
    match prepare_native_copy_payload(
        &db_path,
        &secret_1.id,
        app.temp_unchecked_overrides
            .get(&secret_1.id)
            .map(Vec::as_slice),
        app.redacted_items.contains(&secret_1.id),
    )
    .expect("overridden native copy must succeed")
    {
        NativeCopyPayload::Text { text, .. } => assert_eq!(text, text_1),
        _ => panic!("expected Text payload"),
    }

    // Save As succeeds unredacted
    let save_target = tmp.path().join("reader_overridden.txt");
    let (mut meta_for_save, raw_for_save) = RelayDb::with_read_only_retry(&db_path, |db| {
        let mut meta = db.get_item_meta(&secret_1.id)?.unwrap();
        if let Some(ov) = app.temp_unchecked_overrides.get(&secret_1.id) {
            meta.unchecked_paths = ov.clone();
        }
        let raw = db.get_item_bytes(&secret_1.id)?;
        Ok((meta, raw))
    })
    .expect("read-only load");
    save_item_bytes_to_disk(&meta_for_save, raw_for_save.clone(), &save_target)
        .expect("overridden save must succeed");
    assert_eq!(
        std::fs::read_to_string(&save_target).expect("read saved"),
        text_1
    );

    // Browser send (native_host::prepare_export_bytes_with_shutdown) succeeds unredacted
    let browser_raw = native_host::prepare_export_bytes_with_shutdown(
        &db_path,
        std::slice::from_ref(&secret_1.id),
        &app.temp_unchecked_overrides,
        &app.redacted_items,
        false,
        false,
        500,
        None,
    )
    .expect("overridden browser send must succeed");
    assert!(browser_raw.is_plain_text);
    assert_eq!(String::from_utf8(browser_raw.raw_bytes).unwrap(), text_1);

    // AI copy payload succeeds unredacted
    meta_for_save.unchecked_paths = app
        .temp_unchecked_overrides
        .get(&secret_1.id)
        .cloned()
        .unwrap_or_default();
    let ai_payload = build_outbound_payload_from_loaded(
        vec![LoadedRelayItem {
            meta: meta_for_save,
            raw_bytes: raw_for_save,
        }],
        6 * 1024 * 1024,
        500,
    )
    .expect("overridden AI copy must succeed");
    assert_eq!(ai_payload.parts, vec![text_1.clone()]);

    // 3. Mutual exclusion: enabling redaction clears override; enabling override clears redaction; restore-block re-blocks
    app.apply_redaction_toggle(&secret_1.id, ItemKind::Text, true);
    assert!(app.redacted_items.contains(&secret_1.id));
    assert!(!app.plain_text_override_items.contains(&secret_1.id));

    app.apply_plain_text_override_toggle(&secret_1.id, true);
    assert!(app.plain_text_override_items.contains(&secret_1.id));
    assert!(!app.redacted_items.contains(&secret_1.id));

    app.apply_plain_text_override_toggle(&secret_1.id, false);
    assert!(!app.plain_text_override_items.contains(&secret_1.id));
    assert!(!app.temp_unchecked_overrides.contains_key(&secret_1.id));
    assert!(prepare_native_copy_payload(
        &db_path,
        &secret_1.id,
        app.temp_unchecked_overrides
            .get(&secret_1.id)
            .map(Vec::as_slice),
        app.redacted_items.contains(&secret_1.id),
    )
    .is_err());

    // 4. Batch redact unblocks all checked secret plain-text items without auto-overriding
    let to_batch = app.blocked_checked_plain_text_ids();
    assert_eq!(to_batch.len(), 2);
    let batch_count = app.batch_redact_plain_text_items(&to_batch);
    assert_eq!(batch_count, 2);
    assert!(app.blocked_checked_plain_text_ids().is_empty());
    assert!(app.plain_text_override_items.is_empty());
    assert!(app.redacted_items.contains(&secret_1.id));
    assert!(app.redacted_items.contains(&secret_2.id));

    let combo_raw = native_host::prepare_export_bytes_with_shutdown(
        &db_path,
        &[secret_1.id.clone(), secret_2.id.clone(), clean.id.clone()],
        &app.temp_unchecked_overrides,
        &app.redacted_items,
        false,
        false,
        500,
        None,
    )
    .expect("batch-redacted combo export must succeed");
    assert!(!combo_raw.is_plain_text);
    let entries =
        relay_core::protocol::extract_all_zip_entries(&combo_raw.raw_bytes).expect("unzip");
    let combined_text: String = entries
        .iter()
        .map(|e| String::from_utf8_lossy(&e.bytes).into_owned())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(combined_text.contains("[REDACTED:AWS_ACCESS_KEY]"));
    assert!(!combined_text.contains(&aws_key_1));
    assert!(!combined_text.contains(&aws_key_2));

    // 5. relay.db remains strictly untouched (default excluded)
    RelayDb::with_read_only_retry(&db_path, |db| {
        for id in [&secret_1.id, &secret_2.id] {
            let db_meta = db.get_item_meta(id)?.unwrap();
            assert!(is_plain_text_excluded(&db_meta));
        }
        Ok(())
    })
    .expect("verify db untouched");

    // 6. Snapshot eviction and DB switch clean up plain_text_override_items
    app.apply_plain_text_override_toggle(&secret_1.id, true);
    app.apply_plain_text_override_toggle(&secret_2.id, true);
    let kept_items: Vec<RelayItemSummary> = app
        .items
        .iter()
        .filter(|it| it.id != secret_2.id)
        .cloned()
        .collect();
    app.tx
        .send(ReaderEvent::SnapshotLoaded {
            db_path: db_path.clone(),
            items: kept_items,
            stats: app.stats.clone(),
            excluded_apps: app.excluded_apps.clone(),
            fingerprint: app.last_fingerprint.clone(),
            broadcast_to_browser: false,
            silent: true,
        })
        .expect("send snapshot");
    app.drain_events();
    assert!(app.plain_text_override_items.contains(&secret_1.id));
    assert!(!app.plain_text_override_items.contains(&secret_2.id));

    let other_db = tmp.path().join("other.db");
    app.switch_db_path(other_db, false);
    assert!(app.plain_text_override_items.is_empty());
}

#[test]
fn plain_text_override_and_batch_redact_ignore_non_text_archives() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_path = tmp.path().join("reader_archive_guard.db");
    let mut db = RelayDb::open_path(&db_path).expect("open db");
    let settings = RelaySettings::default();
    let src_dir = tmp.path().join("proj");
    std::fs::create_dir_all(&src_dir).expect("mkdir");
    std::fs::write(src_dir.join(".env"), "API_KEY=secret\n").expect("write .env");
    std::fs::write(src_dir.join("main.rs"), "fn main() {}\n").expect("write main.rs");

    let (archive_item, _) =
        relay_core::ingest::ingest_paths(&mut db, &[src_dir], &settings).expect("ingest dir");
    assert_ne!(archive_item.kind, ItemKind::Text);
    assert!(
        archive_item
            .unchecked_paths
            .iter()
            .any(|p| p.ends_with(".env")),
        ".env must be default excluded in archive"
    );
    db.prepare_clean_close();
    drop(db);

    let mut app = ClipRelayReaderApp::new(ReaderConfig::default(), Some(db_path.clone()));
    app.bg_started = true;

    // Non-UI callers passing an archive ID must not clear .env exclusions
    app.apply_plain_text_override_toggle(&archive_item.id, true);
    assert!(!app.plain_text_override_items.contains(&archive_item.id));
    assert!(!app.temp_unchecked_overrides.contains_key(&archive_item.id));

    let batch_count =
        app.batch_redact_plain_text_items(std::slice::from_ref(&archive_item.id));
    assert_eq!(batch_count, 0);
    assert!(!app.redacted_items.contains(&archive_item.id));
    assert!(!app.temp_unchecked_overrides.contains_key(&archive_item.id));

    // Even with custom temp_unchecked_overrides on an archive, disable toggle is a no-op
    app.temp_unchecked_overrides.insert(
        archive_item.id.clone(),
        archive_item.unchecked_paths.clone(),
    );
    app.apply_plain_text_override_toggle(&archive_item.id, false);
    assert_eq!(
        app.temp_unchecked_overrides.get(&archive_item.id),
        Some(&archive_item.unchecked_paths)
    );
}

#[test]
fn renders_plain_text_override_and_batch_redaction_in_full_and_mini_modes() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_path = tmp.path().join("reader_override_batch_ui.db");
    let mut db = RelayDb::open_path(&db_path).expect("open db");
    let mut ra = ArchiveReassembler::default();
    let settings = RelaySettings::default();
    let aws_key = ["AKIA", "9X8Y7Z6W5V4U3T2S"].concat();
    let secret_item = match ingest_text(
        &mut db,
        &mut ra,
        format!("export AWS_ACCESS_KEY_ID={aws_key}\n"),
        &settings,
    )
    .expect("ingest secret")
    {
        relay_core::ingest::TextIngestOutcome::Stored(it) => it,
        _ => panic!("expected stored"),
    };
    let clean_item = match ingest_text(&mut db, &mut ra, "Clean note\n".to_string(), &settings)
        .expect("ingest clean")
    {
        relay_core::ingest::TextIngestOutcome::Stored(it) => it,
        _ => panic!("expected stored"),
    };
    db.prepare_clean_close();
    drop(db);

    let mut app = ClipRelayReaderApp::new(ReaderConfig::default(), Some(db_path));
    app.bg_started = true;
    app.nav = NavSection::AllItems;
    app.selected_id = Some(secret_item.id.clone());
    app.checked_ids.insert(secret_item.id.clone());
    app.checked_ids.insert(clean_item.id.clone());
    app.detail_cache.insert(
        secret_item.id.clone(),
        Arc::new(ItemDetail {
            manifest: secret_item.manifest.clone(),
            default_unchecked: secret_item.unchecked_paths.clone(),
        }),
    );
    let preview_text = format!("export AWS_ACCESS_KEY_ID={aws_key}\n");
    let preview_len = preview_text.len();
    app.active_preview = Some(PreviewLoaded {
        seq: app.preview_seq,
        item_id: secret_item.id.clone(),
        entry_path: "text".to_string(),
        is_image: false,
        is_binary: false,
        truncated: false,
        lang: "txt".to_string(),
        mime: "text/plain".to_string(),
        text: preview_text,
        bitmap: None,
        byte_len: preview_len,
    });

    let dump = std::env::var_os("CLIP_RELAY_DUMP_SCREENSHOTS").is_some();
    let save_png = |target: &Offscreen, name: &str| {
        let snap = target.snapshot();
        let mut rgba = Vec::with_capacity((snap.width * snap.height * 4) as usize);
        for &px in &snap.pixels {
            let r = ((px >> 16) & 0xff) as u8;
            let g = ((px >> 8) & 0xff) as u8;
            let b = (px & 0xff) as u8;
            rgba.extend_from_slice(&[r, g, b, 255]);
        }
        image::save_buffer(
            format!("/tmp/{name}"),
            &rgba,
            snap.width,
            snap.height,
            image::ColorType::Rgba8,
        )
        .expect("save screenshot png");
    };

    let mut full_target = Offscreen::new(1120.0, 680.0, 1.0).expect("full offscreen");
    let mut ctx_light = Context::new(theme::macos_light());
    let mut ctx_dark = Context::new(theme::macos_dark());

    // 1. Full mode: blocked single banner + multi-select blocked toolbar
    ctx_light.frame(&mut full_target, &mut app);
    if dump {
        save_png(&full_target, "reader_full_blocked_light.png");
    }

    // 2. Full mode: active override amber banner
    app.apply_plain_text_override_toggle(&secret_item.id, true);
    ctx_light.frame(&mut full_target, &mut app);
    if dump {
        save_png(&full_target, "reader_full_overridden_light.png");
    }
    ctx_dark.frame(&mut full_target, &mut app);
    if dump {
        save_png(&full_target, "reader_full_overridden_dark.png");
    }

    // 3. Mini mode: blocked multi-select bar + 3-button row (390px and 320px)
    app.apply_plain_text_override_toggle(&secret_item.id, false);
    app.mini_mode = true;
    let mut mini_390 = Offscreen::new(390.0, 560.0, 1.0).expect("390 offscreen");
    ctx_light.frame(&mut mini_390, &mut app);
    if dump {
        save_png(&mini_390, "reader_mini_blocked_390_light.png");
    }
    let mut mini_320 = Offscreen::new(320.0, 480.0, 1.0).expect("320 offscreen");
    ctx_dark.frame(&mut mini_320, &mut app);
    if dump {
        save_png(&mini_320, "reader_mini_blocked_320_dark.png");
    }

    // 4. Mini mode: item overridden from full view shows amber Lock restore-block button (3 buttons)
    app.apply_plain_text_override_toggle(&secret_item.id, true);
    ctx_light.frame(&mut mini_320, &mut app);
    if dump {
        save_png(&mini_320, "reader_mini_overridden_320_light.png");
    }
    ctx_dark.frame(&mut mini_320, &mut app);
    if dump {
        save_png(&mini_320, "reader_mini_overridden_320_dark.png");
    }
}

#[test]
fn global_hotkey_preferences_ui_suspends_app_shortcuts_and_renders_offscreen() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_path = tmp.path().join("reader_hotkey_ui.db");
    let db = RelayDb::open_path(&db_path).expect("open db");
    db.prepare_clean_close();
    drop(db);

    let mut app = ClipRelayReaderApp::new(ReaderConfig::default(), Some(db_path));
    app.bg_started = true;
    app.nav = NavSection::Preferences;
    assert!(app.hotkey_enabled);
    assert_eq!(app.hotkey_input, DEFAULT_READER_HOTKEY);
    assert_eq!(
        app.config.global_hotkey.as_deref(),
        Some(DEFAULT_READER_HOTKEY)
    );

    let mut target = Offscreen::new(1080.0, 720.0, 1.0).expect("offscreen");
    let mut ctx_light = Context::new(theme::macos_light());
    let mut ctx_dark = Context::new(theme::macos_dark());

    // While recording a hotkey in Preferences, Ctrl+Shift+M must be captured as the new hotkey
    // and must NOT toggle mini_mode (focused-only shortcuts are suspended via hotkey_recording_this_frame).
    app.ensure_hotkey_manager();
    app.set_hotkey_recording(true);
    assert!(app.hotkey_manager.as_ref().unwrap().is_suspended());
    ctx_light.input.push_shortcut(Shortcut {
        mods: cpui::Mods {
            ctrl: true,
            alt: false,
            shift: true,
            cmd: false,
        },
        key: cpui::KeyCode::Char('m'),
    });
    ctx_light.frame(&mut target, &mut app);
    assert!(!app.mini_mode, "recording hotkey must suspend Ctrl+Shift+M");
    assert!(!app.hotkey_recording);
    assert!(!app.hotkey_manager.as_ref().unwrap().is_suspended());
    assert_eq!(app.hotkey_input, "Ctrl+Shift+M");
    assert_eq!(app.config.global_hotkey.as_deref(), Some("Ctrl+Shift+M"));

    // Bare Enter while recording must not exit recording; sets missing-modifier error
    app.set_hotkey_recording(true);
    ctx_light.input.push_key(Key::Enter);
    ctx_light.frame(&mut target, &mut app);
    assert!(
        app.hotkey_recording,
        "bare Enter must not deactivate recording"
    );
    assert!(app.hotkey_error.is_some());

    // Prior error (e.g. Alt+F4 system-reserved) followed by bare Enter must refresh to MissingModifier
    ctx_light.input.push_shortcut(Shortcut {
        mods: cpui::Mods {
            ctrl: false,
            alt: true,
            shift: false,
            cmd: false,
        },
        key: cpui::KeyCode::Named(Key::F4),
    });
    ctx_light.frame(&mut target, &mut app);
    assert!(app.hotkey_recording);
    assert!(app
        .hotkey_error
        .as_deref()
        .unwrap_or("")
        .contains("系统保留"));
    ctx_light.input.push_key(Key::Enter);
    ctx_light.frame(&mut target, &mut app);
    assert!(app.hotkey_recording);
    assert_eq!(
        app.hotkey_error.as_deref(),
        Some(HotkeyParseError::MissingModifier.to_string().as_str()),
        "bare Enter after prior error must refresh to MissingModifier"
    );

    // Escape cancel after a validation error clears error and unconditionally resyncs hotkey_status
    app.hotkey_status = HotkeyStatus::Disabled;
    ctx_light.input.push_key(Key::Escape);
    ctx_light.frame(&mut target, &mut app);
    assert!(!app.hotkey_recording);
    assert!(app.hotkey_error.is_none());
    assert!(!app.hotkey_manager.as_ref().unwrap().is_suspended());
    assert_eq!(
        &app.hotkey_status,
        app.hotkey_manager.as_ref().unwrap().status(),
        "Escape cancel must resync hotkey_status from manager"
    );

    // Switching away from Preferences while hotkey_error is Some resets recording,
    // restores suspended global hotkey, and unconditionally resyncs hotkey_status.
    app.set_hotkey_recording(true);
    app.hotkey_error = Some("validation error".to_string());
    app.hotkey_status = HotkeyStatus::Disabled;
    app.nav = NavSection::AllItems;
    ctx_light.frame(&mut target, &mut app);
    assert!(!app.hotkey_recording);
    assert!(!app.hotkey_manager.as_ref().unwrap().is_suspended());
    assert_eq!(
        &app.hotkey_status,
        app.hotkey_manager.as_ref().unwrap().status(),
        "exiting recording with hotkey_error=Some must still resync hotkey_status"
    );
    app.nav = NavSection::Preferences;

    // apply_hotkey_input_text failure while recording must exit recording and unsuspend manager
    app.set_hotkey_recording(true);
    app.hotkey_input = "R".to_string();
    app.apply_hotkey_input_text();
    assert!(!app.hotkey_recording);
    assert!(!app.hotkey_manager.as_ref().unwrap().is_suspended());
    assert!(app.hotkey_error.is_some());

    // Titlebar Minimize and Close (hide-to-tray) while recording must exit recording and restore hotkey
    struct WindowActionHarness {
        app: ClipRelayReaderApp,
        action: fn(&mut ClipRelayReaderApp, &mut Ui<'_>),
    }
    impl cpui::App for WindowActionHarness {
        fn ui(&mut self, ui: &mut Ui<'_>) {
            (self.action)(&mut self.app, ui);
        }
    }

    app.set_hotkey_recording(true);
    assert!(app.hotkey_manager.as_ref().unwrap().is_suspended());
    let mut harness = WindowActionHarness {
        app,
        action: |a, ui| a.minimize_main_window(ui),
    };
    let min_out = ctx_light.frame(&mut target, &mut harness);
    assert!(min_out.minimize_window);
    assert!(!harness.app.hotkey_recording);
    assert!(!harness.app.hotkey_manager.as_ref().unwrap().is_suspended());

    harness.app.set_hotkey_recording(true);
    assert!(harness.app.hotkey_manager.as_ref().unwrap().is_suspended());
    harness.action = |a, ui| a.close_or_hide_main_window_with(true, ui);
    let hide_out = ctx_light.frame(&mut target, &mut harness);
    app = harness.app;
    assert!(hide_out.hide_window);
    assert!(!app.hotkey_recording);
    assert!(!app.hotkey_manager.as_ref().unwrap().is_suspended());

    // Disable hotkey
    app.apply_global_hotkey(None);
    assert!(!app.hotkey_enabled);
    assert_eq!(app.config.global_hotkey, None);
    assert_eq!(app.hotkey_status, HotkeyStatus::Disabled);

    // Re-enabling switch with leftover invalid text must stay enabled (no snap-back)
    app.hotkey_input = "R".to_string();
    app.toggle_hotkey_enabled(true);
    assert!(
        app.hotkey_enabled,
        "enabling switch with invalid input must keep switch ON so user can edit"
    );
    assert!(app.hotkey_error.is_some());
    app.apply_global_hotkey(None);

    // Render Preferences view in light (active) and dark (conflict) states
    let dump = std::env::var_os("CLIP_RELAY_DUMP_SCREENSHOTS").is_some();
    let dump_dir = std::env::temp_dir();
    let save_png = |target: &Offscreen, filename: &str| {
        let snap = target.snapshot();
        let mut rgba = Vec::with_capacity((snap.width * snap.height * 4) as usize);
        for &px in &snap.pixels {
            rgba.extend_from_slice(&[
                ((px >> 16) & 0xff) as u8,
                ((px >> 8) & 0xff) as u8,
                (px & 0xff) as u8,
                255,
            ]);
        }
        image::save_buffer(
            dump_dir.join(filename),
            &rgba,
            snap.width,
            snap.height,
            image::ColorType::Rgba8,
        )
        .expect("save screenshot png");
    };

    app.hotkey_enabled = true;
    app.hotkey_input = DEFAULT_READER_HOTKEY.to_string();
    app.hotkey_status = HotkeyStatus::Active(DEFAULT_READER_HOTKEY.to_string());
    ctx_light.frame(&mut target, &mut app);
    if dump {
        save_png(&target, "clip_relay_reader_prefs_hotkey_light_active.png");
    }

    app.hotkey_status = HotkeyStatus::Conflict {
        shortcut: DEFAULT_READER_HOTKEY.to_string(),
        reason: "快捷键 Ctrl+Alt+R 已被其他程序占用，请更换其他组合".to_string(),
    };
    ctx_dark.frame(&mut target, &mut app);
    if dump {
        save_png(&target, "clip_relay_reader_prefs_hotkey_dark_conflict.png");
    }
}

#[test]
fn hotkey_recording_and_exit_frame_block_list_navigation_export_and_view_shortcuts() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_path = tmp.path().join("reader_hotkey_nav_guard.db");
    let mut db = RelayDb::open_path(&db_path).expect("open db");
    let mut ra = ArchiveReassembler::default();
    let settings = RelaySettings::default();

    let _ = ingest_text(&mut db, &mut ra, "first reader note".to_string(), &settings)
        .expect("ingest 1");
    std::thread::sleep(Duration::from_millis(5));
    let _ = ingest_text(&mut db, &mut ra, "second reader note".to_string(), &settings)
        .expect("ingest 2");
    db.prepare_clean_close();
    drop(db);

    let clip_sink = Arc::new(Mutex::new(Vec::<String>::new()));
    let mut app = ClipRelayReaderApp::new(ReaderConfig::default(), Some(db_path));
    app.bg_started = true;
    app.test_clipboard_sink = Some(Arc::clone(&clip_sink));
    assert_eq!(app.items.len(), 2);
    let id0 = app.items[0].id.clone();
    let id1 = app.items[1].id.clone();
    app.selected_id = Some(id0.clone());

    let mut target = Offscreen::new(1080.0, 720.0, 1.0).expect("offscreen");
    let mut ctx = Context::new(macos_light_for(FontScalePreset::Standard));

    // 1. During active hotkey recording in Preferences, keys and shortcuts must not bleed through
    app.nav = NavSection::Preferences;
    app.set_hotkey_recording(true);
    ctx.frame(&mut target, &mut app);

    for key in [Key::Down, Key::Up, Key::Space, Key::Enter] {
        ctx.input.push_key(key);
        ctx.frame(&mut target, &mut app);
        assert!(app.hotkey_recording);
        assert_eq!(app.selected_id.as_deref(), Some(id0.as_str()));
        assert!(app.checked_ids.is_empty());
        assert!(clip_sink.lock().unwrap().is_empty());
        assert_eq!(app.nav, NavSection::Preferences);
        assert!(!app.mini_mode);
        assert!(!app.focus_search_requested);
    }

    // Recording a shortcut that matches an in-app shortcut (Ctrl+Shift+M / Ctrl+F / Ctrl+Enter)
    // must finish recording cleanly on that frame without triggering mini-mode, search, or export.
    for (shortcut, expected) in [
        (Shortcut::command('m').shift(), "Ctrl+Shift+M"),
        (Shortcut::command('f'), "Ctrl+F"),
        (Shortcut::command(Key::Enter), "Ctrl+Enter"),
    ] {
        app.nav = NavSection::Preferences;
        app.set_hotkey_recording(true);
        ctx.input.push_shortcut(shortcut);
        ctx.frame(&mut target, &mut app);
        assert!(!app.hotkey_recording, "shortcut {expected} should complete recording");
        assert_eq!(app.config.global_hotkey.as_deref(), Some(expected));
        assert_eq!(app.selected_id.as_deref(), Some(id0.as_str()));
        assert!(app.checked_ids.is_empty());
        assert!(clip_sink.lock().unwrap().is_empty());
        assert_eq!(app.nav, NavSection::Preferences);
        assert!(!app.mini_mode);
        assert!(!app.focus_search_requested);
        assert_eq!(app.busy_count, 0);
    }

    // 2. Same-frame exit from recording (e.g. leaving Preferences into AllItems while recording)
    // must still suppress list navigation, multiselect, export, and view shortcuts on that frame.
    app.nav = NavSection::AllItems;
    for key in [Key::Down, Key::Up, Key::Space, Key::Enter] {
        app.set_hotkey_recording(true);
        ctx.input.push_key(key);
        ctx.frame(&mut target, &mut app);
        assert!(!app.hotkey_recording, "leaving Preferences must reset hotkey_recording");
        assert_eq!(app.selected_id.as_deref(), Some(id0.as_str()));
        assert!(app.checked_ids.is_empty());
        assert!(clip_sink.lock().unwrap().is_empty());
        assert!(!app.mini_mode);
        assert!(!app.focus_search_requested);
        assert_eq!(app.busy_count, 0);
    }
    for shortcut in [
        Shortcut::command(Key::Enter),
        Shortcut::command('f'),
        Shortcut::command('m').shift(),
    ] {
        app.set_hotkey_recording(true);
        ctx.input.push_shortcut(shortcut);
        ctx.frame(&mut target, &mut app);
        assert!(!app.hotkey_recording);
        assert_eq!(app.selected_id.as_deref(), Some(id0.as_str()));
        assert!(app.checked_ids.is_empty());
        assert!(clip_sink.lock().unwrap().is_empty());
        assert!(!app.mini_mode);
        assert!(!app.focus_search_requested);
        assert_eq!(app.busy_count, 0);
    }

    // 3. On the next normal frame (not recording), list navigation works as expected
    ctx.input.push_key(Key::Down);
    ctx.frame(&mut target, &mut app);
    assert_eq!(app.selected_id.as_deref(), Some(id1.as_str()));
}

#[test]
fn send_status_emits_expected_status_event_flags() {
    let (tx, rx) = mpsc::channel();
    send_status(&tx, &None, "读取详情失败: mock", true, false, false);
    send_status(&tx, &None, "已导出至 test.zip (1 KB)", false, true, true);

    match rx.try_recv().expect("first status event") {
        ReaderEvent::Status {
            text,
            is_error,
            toast,
            clears_busy,
        } => {
            assert_eq!(text, "读取详情失败: mock");
            assert!(is_error);
            assert!(!toast);
            assert!(!clears_busy);
        }
        _ => panic!("expected ReaderEvent::Status"),
    }

    match rx.try_recv().expect("second status event") {
        ReaderEvent::Status {
            text,
            is_error,
            toast,
            clears_busy,
        } => {
            assert_eq!(text, "已导出至 test.zip (1 KB)");
            assert!(!is_error);
            assert!(toast);
            assert!(clears_busy);
        }
        _ => panic!("expected ReaderEvent::Status"),
    }
}

#[test]
fn toggle_theme_choice_updates_choice_pending_appearance_and_config() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_path = tmp.path().join("theme_toggle.db");
    let mut app = ClipRelayReaderApp::new(ReaderConfig::default(), Some(db_path));
    app.bg_started = true;

    app.toggle_theme_choice(true);
    assert_eq!(app.theme_choice, ThemeChoice::Light);
    assert_eq!(
        app.pending_appearance,
        Some(ThemeChoice::Light.to_appearance())
    );
    assert_eq!(app.config.theme_mode, ThemeChoice::Light.as_str());

    app.toggle_theme_choice(false);
    assert_eq!(app.theme_choice, ThemeChoice::Dark);
    assert_eq!(
        app.pending_appearance,
        Some(ThemeChoice::Dark.to_appearance())
    );
    assert_eq!(app.config.theme_mode, ThemeChoice::Dark.as_str());
}

#[test]
fn should_hide_to_tray_respects_quit_flag_config_and_tray_presence() {
    assert!(ClipRelayReaderApp::should_hide_to_tray_when(
        false, true, true
    ));
    assert!(!ClipRelayReaderApp::should_hide_to_tray_when(
        true, true, true
    ));
    assert!(!ClipRelayReaderApp::should_hide_to_tray_when(
        false, false, true
    ));
    assert!(!ClipRelayReaderApp::should_hide_to_tray_when(
        false, true, false
    ));

    let tmp = tempfile::tempdir().expect("tempdir");
    let db_path = tmp.path().join("tray_guard.db");
    let mut app = ClipRelayReaderApp::new(ReaderConfig::default(), Some(db_path));
    app.bg_started = true;
    app.config.minimize_to_tray = true;
    app.quit_requested.store(false, Ordering::SeqCst);
    assert!(app.tray.is_none());
    assert!(!app.should_hide_to_tray());
}

#[test]
fn detail_load_failure_clears_loading_state_without_decrementing_busy_count() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_path = tmp.path().join("reader_detail_fail.db");
    let mut app = ClipRelayReaderApp::new(ReaderConfig::default(), Some(db_path));
    app.bg_started = true;
    app.busy_count = 1;
    app.detail_seq = 5;
    app.detail_loading_id = Some("item-missing".to_string());

    let _ = app.tx.send(ReaderEvent::ItemDetailFailed {
        seq: 5,
        item_id: "item-missing".to_string(),
        text: "读取详情失败: SQLITE_BUSY".to_string(),
    });
    let _ = app.tx.send(ReaderEvent::Status {
        text: "预览失败: mock".to_string(),
        is_error: true,
        toast: false,
        clears_busy: false,
    });
    app.drain_events();

    assert!(
        app.detail_loading_id.is_none(),
        "ItemDetailFailed must clear detail_loading_id so inspector can retry"
    );
    assert_eq!(
        app.busy_count, 1,
        "non-busy detail/preview errors must not decrement concurrent busy_count"
    );
}

#[test]
fn register_waker_wakes_immediately_when_quit_already_requested() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_path = tmp.path().join("reader_waker_quit.db");
    let mut app = ClipRelayReaderApp::new(ReaderConfig::default(), Some(db_path));
    app.bg_started = true;
    app.quit_requested.store(true, Ordering::SeqCst);

    let woke = Arc::new(AtomicBool::new(false));
    let woke_flag = Arc::clone(&woke);
    let waker = Waker::new(move || {
        woke_flag.store(true, Ordering::SeqCst);
    });
    app.register_waker(waker);

    assert!(
        woke.load(Ordering::SeqCst),
        "register_waker must wake immediately if quit_requested was already signaled"
    );
}

#[test]
fn f5_key_triggers_refresh_and_mini_search_matches_full_search_semantics() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_path = tmp.path().join("reader_f5_search.db");
    let mut db = RelayDb::open_path(&db_path).expect("open db");
    let mut ra = ArchiveReassembler::default();
    let settings = RelaySettings::default();
    let item1 = match ingest_text(&mut db, &mut ra, "alpha note".to_string(), &settings)
        .expect("ingest 1")
    {
        relay_core::ingest::TextIngestOutcome::Stored(it) => it,
        _ => panic!("expected stored"),
    };
    let _item2 = match ingest_text(&mut db, &mut ra, "alpha second".to_string(), &settings)
        .expect("ingest 2")
    {
        relay_core::ingest::TextIngestOutcome::Stored(it) => it,
        _ => panic!("expected stored"),
    };
    db.prepare_clean_close();
    drop(db);

    let mut app = ClipRelayReaderApp::new(ReaderConfig::default(), Some(db_path));
    app.bg_started = true;
    app.search_query = "alpha".to_string();
    app.search_match_ids = Some(HashSet::from([item1.id.clone()]));
    assert_eq!(app.filtered_items().len(), 1);
    assert_eq!(
        app.filtered_mini_items().len(),
        1,
        "mini-mode search must use search_match_ids consistently with full mode"
    );

    let mut target = Offscreen::new(980.0, 640.0, 1.0).expect("offscreen");
    let mut ctx = Context::new(macos_light_for(FontScalePreset::Standard));
    ctx.frame(&mut target, &mut app);
    let busy_before = app.busy_count;
    ctx.input.push_key(Key::F5);
    ctx.frame(&mut target, &mut app);
    assert!(
        app.busy_count > busy_before,
        "pressing F5 unfocused must trigger refresh as advertised in tooltip"
    );
}

#[test]
fn escape_in_focused_search_input_blurs_without_clearing_checked_ids() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_path = tmp.path().join("reader_escape_focus_guard.db");
    let mut db = RelayDb::open_path(&db_path).expect("open db");
    let mut ra = ArchiveReassembler::default();
    let settings = RelaySettings::default();
    let item = match ingest_text(&mut db, &mut ra, "escape guard item".to_string(), &settings)
        .expect("ingest")
    {
        relay_core::ingest::TextIngestOutcome::Stored(it) => it,
        _ => panic!("expected stored"),
    };
    db.prepare_clean_close();
    drop(db);

    let mut app = ClipRelayReaderApp::new(ReaderConfig::default(), Some(db_path));
    app.bg_started = true;
    app.nav = NavSection::AllItems;
    app.checked_ids.insert(item.id.clone());

    let mut target = Offscreen::new(1080.0, 720.0, 1.0).expect("offscreen");
    let mut ctx = Context::new(macos_light_for(FontScalePreset::Standard));

    // Full mode: first Escape blurs focused search input without clearing checked_ids
    ctx.frame(&mut target, &mut app);
    ctx.input.push_shortcut(Shortcut::command('f'));
    ctx.frame(&mut target, &mut app);
    ctx.frame(&mut target, &mut app);
    assert!(
        app.input_focused_last_frame,
        "search input should be focused after Ctrl+F in full mode"
    );
    ctx.input.push_key(Key::Escape);
    ctx.frame(&mut target, &mut app);
    assert!(
        app.checked_ids.contains(&item.id),
        "Escape inside focused search input must not clear checked_ids on blur frame (full mode)"
    );
    assert!(
        !app.input_focused_last_frame,
        "search input should be blurred after Escape in full mode"
    );
    // Second Escape clears checked_ids once focus has left the input
    ctx.input.push_key(Key::Escape);
    ctx.frame(&mut target, &mut app);
    assert!(
        app.checked_ids.is_empty(),
        "Escape after search input blurs must clear checked_ids (full mode)"
    );

    // Mini mode: same blur-then-clear behavior
    app.mini_mode = true;
    app.checked_ids.insert(item.id.clone());
    let mut mini_target = Offscreen::new(420.0, 560.0, 1.0).expect("mini offscreen");
    let mut mini_ctx = Context::new(macos_light_for(FontScalePreset::Standard));
    mini_ctx.frame(&mut mini_target, &mut app);
    mini_ctx.input.push_shortcut(Shortcut::command('f'));
    mini_ctx.frame(&mut mini_target, &mut app);
    mini_ctx.frame(&mut mini_target, &mut app);
    assert!(
        app.input_focused_last_frame,
        "search input should be focused after Ctrl+F in mini mode"
    );
    mini_ctx.input.push_key(Key::Escape);
    mini_ctx.frame(&mut mini_target, &mut app);
    assert!(
        app.checked_ids.contains(&item.id),
        "Escape inside focused search input must not clear checked_ids on blur frame (mini mode)"
    );
    assert!(
        !app.input_focused_last_frame,
        "search input should be blurred after Escape in mini mode"
    );
    mini_ctx.input.push_key(Key::Escape);
    mini_ctx.frame(&mut mini_target, &mut app);
    assert!(
        app.checked_ids.is_empty(),
        "Escape after search input blurs must clear checked_ids (mini mode)"
    );
}

#[test]
fn reader_production_hovers_never_use_translucent_muted_alpha() {
    for (path, prod_src) in collect_production_rs_sources() {
        assert!(
            !prod_src.contains("s.bg(t.muted.alpha("),
            "{} hover backgrounds must use opaque MacPalette tokens instead of translucent t.muted.alpha()",
            path.display()
        );
    }
}

#[test]
fn reader_archive_tree_stats_matches_reference_and_caches_across_hits() {
    let make_entry = |path: &str, is_sensitive: bool, secret_match_count: usize| {
        ArchiveEntryMeta {
            path: path.to_string(),
            size: 64,
            estimated_tokens: 20,
            mime: "text/plain".to_string(),
            language: "rs".to_string(),
            is_binary: false,
            is_media: false,
            is_sensitive,
            secret_match_count,
            secret_rules: if secret_match_count > 0 {
                vec!["GITHUB_PAT".to_string()]
            } else {
                Vec::new()
            },
        }
    };

    // 1. Empty manifest and saturating_sub parity
    assert_eq!(
        compute_archive_tree_stats(&[], &["extra.rs".to_string()]),
        ArchiveTreeStats {
            total_files: 0,
            checked_total: 0,
            secret_match_total: 0,
        }
    );

    let manifest = vec![
        make_entry("src/lib.rs", false, 0),
        make_entry("src/secret.env", true, 4),
        make_entry("docs/guide.md", false, 1),
    ];
    let default_unchecked = vec!["src/secret.env".to_string()];

    assert_eq!(
        compute_archive_tree_stats(&manifest, &default_unchecked),
        ArchiveTreeStats {
            total_files: 3,
            checked_total: 2,
            secret_match_total: 5,
        }
    );

    // 2. Cache hit / miss / invalidation in ClipRelayReaderApp
    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = dir.path().join("relay.db");
    let db = RelayDb::open_path(&db_path).expect("open db");
    db.prepare_clean_close();
    drop(db);

    let mut app = ClipRelayReaderApp::new(ReaderConfig::default(), Some(db_path));
    app.bg_started = true;
    let item_id = "reader-archive-stats-test".to_string();
    let detail = Arc::new(ItemDetail {
        manifest,
        default_unchecked,
    });
    app.detail_cache.insert(item_id.clone(), Arc::clone(&detail));

    app.ensure_tree_cache_for(&item_id, &detail);
    assert_eq!(app.tree_cache_rebuilds, 1);
    assert_eq!(
        app.cached_tree_stats,
        ArchiveTreeStats {
            total_files: 3,
            checked_total: 2,
            secret_match_total: 5,
        }
    );

    // Repeated steady-state cache hit must not rebuild
    app.ensure_tree_cache_for(&item_id, &detail);
    app.ensure_tree_cache_for(&item_id, &detail);
    assert_eq!(
        app.tree_cache_rebuilds, 1,
        "steady-state cache hit in relay-reader must not rebuild tree rows or stats"
    );

    // Applying a temporary unchecked override invalidates tree_version and updates stats
    app.apply_temp_unchecked_override(&item_id, Vec::new());
    app.ensure_tree_cache_for(&item_id, &detail);
    assert_eq!(app.tree_cache_rebuilds, 2);
    assert_eq!(
        app.cached_tree_stats,
        ArchiveTreeStats {
            total_files: 3,
            checked_total: 3,
            secret_match_total: 5,
        }
    );

    // Changing tree_filter invalidates cache once
    app.tree_filter = "secret".to_string();
    app.ensure_tree_cache_for(&item_id, &detail);
    assert_eq!(app.tree_cache_rebuilds, 3);
    app.ensure_tree_cache_for(&item_id, &detail);
    assert_eq!(app.tree_cache_rebuilds, 3);
}

#[test]
fn direct_paste_enter_shift_enter_ctrl_c_and_multipart_behavior() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_path = tmp.path().join("reader_direct_paste.db");
    let mut db = RelayDb::open_path(&db_path).expect("open db");
    let mut ra = ArchiveReassembler::default();
    let settings = RelaySettings::default();
    let item = match ingest_text(&mut db, &mut ra, "reader direct paste text".to_string(), &settings)
        .expect("ingest")
    {
        relay_core::ingest::TextIngestOutcome::Stored(it) => it,
        _ => panic!("expected stored"),
    };
    let item2 = match ingest_text(&mut db, &mut ra, "reader second beta".to_string(), &settings)
        .expect("ingest")
    {
        relay_core::ingest::TextIngestOutcome::Stored(it) => it,
        _ => panic!("expected stored"),
    };
    db.prepare_clean_close();
    drop(db);

    let mut cfg = ReaderConfig::default();
    assert!(
        !cfg.direct_paste_on_enter,
        "ReaderConfig::direct_paste_on_enter must default to false (opt-in)"
    );
    cfg.direct_paste_on_enter = true;
    let sink = Arc::new(Mutex::new(Vec::<String>::new()));
    let mut app = ClipRelayReaderApp::new(cfg, Some(db_path));
    app.bg_started = true;
    app.nav = NavSection::AllItems;
    app.selected_id = Some(item.id.clone());
    app.test_clipboard_sink = Some(Arc::clone(&sink));
    app.test_direct_paste_log = Some(Vec::new());
    app.test_has_tray = Some(true);

    let mut target = Offscreen::new(1040.0, 680.0, 1.0).expect("offscreen");
    let mut ctx = Context::new(macos_light_for(FontScalePreset::Standard));
    ctx.frame(&mut target, &mut app);

    let fake_hwnd = TargetWindow::from_raw(0xCAFE).unwrap();

    // 1. Single-part ExportCopied with direct_paste=true + tray hides window and dispatches paste
    app.set_paste_target(Some(fake_hwnd));
    let _ = app.tx.send(ReaderEvent::ExportCopied {
        archive_name: "note.txt".to_string(),
        parts: vec!["reader direct paste text".to_string()],
        is_plain_text: true,
        file_count: 1,
        media_count: 0,
        direct_paste: true,
    });
    let out = ctx.frame(&mut target, &mut app);
    assert!(
        out.hide_window,
        "single-part ExportCopied with direct_paste=true and tray must hide Window::MAIN"
    );
    assert!(!out.minimize_window);
    assert!(app.paste_target_window.is_none());
    assert_eq!(app.test_direct_paste_log.as_ref().unwrap(), &[fake_hwnd]);

    // 1b. Without tray (tray.is_none()), direct paste MUST degrade to minimize_window
    app.test_has_tray = Some(false);
    app.set_paste_target(Some(fake_hwnd));
    let _ = app.tx.send(ReaderEvent::ExportCopied {
        archive_name: "note.txt".to_string(),
        parts: vec!["reader direct paste text".to_string()],
        is_plain_text: true,
        file_count: 1,
        media_count: 0,
        direct_paste: true,
    });
    let no_tray_out = ctx.frame(&mut target, &mut app);
    assert!(
        !no_tray_out.hide_window,
        "without tray, reader direct paste must NOT hide window into a black hole"
    );
    assert!(
        no_tray_out.minimize_window,
        "without tray, reader direct paste must degrade to minimize_window"
    );
    assert_eq!(app.test_direct_paste_log.as_ref().unwrap().len(), 2);
    app.test_has_tray = Some(true);

    // 2. Multi-part ExportCopied (parts.len() > 1) keeps window open and does NOT paste
    app.set_paste_target(Some(fake_hwnd));
    let _ = app.tx.send(ReaderEvent::ExportCopied {
        archive_name: "huge.zip".to_string(),
        parts: vec!["part1".to_string(), "part2".to_string()],
        is_plain_text: false,
        file_count: 10,
        media_count: 0,
        direct_paste: true,
    });
    let multi_out = ctx.frame(&mut target, &mut app);
    assert!(
        !multi_out.hide_window,
        "multi-part export must keep reader window open"
    );
    assert!(app.multipart.is_some());
    assert_eq!(app.test_direct_paste_log.as_ref().unwrap().len(), 2);

    // 3. Shift+Enter triggers native copy with direct_paste=true and NativeCopyDone hides + pastes
    app.set_paste_target(Some(fake_hwnd));
    ctx.input.push_shortcut(Shortcut::new(Key::Enter).shift());
    ctx.frame(&mut target, &mut app);
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut saw_hide = false;
    while Instant::now() < deadline {
        let f_out = ctx.frame(&mut target, &mut app);
        if f_out.hide_window {
            saw_hide = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    assert!(
        saw_hide,
        "Shift+Enter native copy completion must hide window and dispatch direct paste"
    );
    assert_eq!(app.test_direct_paste_log.as_ref().unwrap().len(), 3);
    assert_eq!(
        sink.lock().unwrap().last().map(String::as_str),
        Some("reader direct paste text")
    );

    // 4. Ctrl+C unfocused copies without hiding or pasting
    app.set_paste_target(Some(fake_hwnd));
    let sink_before = sink.lock().unwrap().len();
    ctx.input.push_shortcut(Shortcut::command('c'));
    ctx.frame(&mut target, &mut app);
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline && sink.lock().unwrap().len() == sink_before {
        let f_out = ctx.frame(&mut target, &mut app);
        assert!(!f_out.hide_window, "Ctrl+C must never hide reader window");
        std::thread::sleep(Duration::from_millis(15));
    }
    let post_out = ctx.frame(&mut target, &mut app);
    assert!(!post_out.hide_window);
    assert_eq!(sink.lock().unwrap().len(), sink_before + 1);
    assert_eq!(
        app.test_direct_paste_log.as_ref().unwrap().len(),
        3,
        "Ctrl+C must not dispatch direct paste"
    );

    // 5. Ctrl+C while search input is focused must NOT hijack copy
    ctx.input.push_shortcut(Shortcut::command('f'));
    ctx.frame(&mut target, &mut app);
    ctx.frame(&mut target, &mut app);
    let busy_before = app.busy_count;
    ctx.input.push_shortcut(Shortcut::command('c'));
    ctx.frame(&mut target, &mut app);
    assert_eq!(
        app.busy_count, busy_before,
        "Ctrl+C must not be hijacked while search input is focused"
    );

    // 6. Hidden-summon focus transition: first frame before Focused(true) preserves target,
    //    second frame with Focused(true) latches focus, subsequent blur invalidates target.
    ctx.set_window_focused(true);
    ctx.frame(&mut target, &mut app);
    app.prepare_hide_main_window();
    app.set_paste_target(Some(fake_hwnd));
    ctx.set_window_focused(false);
    ctx.frame(&mut target, &mut app);
    assert!(
        app.paste_target_window.is_some(),
        "first frame after hidden hotkey summon with window_focused=false must preserve reader paste_target_window"
    );
    assert!(
        !app.paste_target_saw_focus,
        "reader paste_target_saw_focus must remain false until Focused(true) arrives"
    );
    ctx.set_window_focused(true);
    ctx.frame(&mut target, &mut app);
    assert!(app.paste_target_window.is_some());
    assert!(
        app.paste_target_saw_focus,
        "second frame with window_focused=true must latch reader paste_target_saw_focus"
    );
    ctx.set_window_focused(false);
    ctx.frame(&mut target, &mut app);
    assert!(
        app.paste_target_window.is_none(),
        "losing window focus after gaining focus must immediately invalidate reader paste_target_window"
    );
    assert!(!app.paste_target_saw_focus);
    ctx.set_window_focused(true);
    ctx.frame(&mut target, &mut app);

    // 7. TTL expiry invalidates paste_target_window
    app.paste_target_window = Some(CapturedPasteTarget::with_captured_at(
        fake_hwnd,
        Instant::now() - DEFAULT_PASTE_TARGET_TTL - Duration::from_secs(2),
    ));
    let _ = app.tx.send(ReaderEvent::NativeCopyDone {
        status: "copied".to_string(),
        direct_paste: true,
    });
    let expired_out = ctx.frame(&mut target, &mut app);
    assert!(!expired_out.hide_window);
    assert!(!expired_out.minimize_window);
    assert!(app.paste_target_window.is_none());
    assert_eq!(app.test_direct_paste_log.as_ref().unwrap().len(), 3);

    // 8. Search debounce pending: Enter with direct_paste_on_enter=true must NOT paste stale selection
    let busy_before_search = app.busy_count;
    app.search_query = "beta".to_string();
    app.search_match_ids = None;
    ctx.input.push_key(Key::Enter);
    ctx.frame(&mut target, &mut app);
    assert_eq!(
        app.busy_count, busy_before_search,
        "Enter while search debounce is pending must not direct-paste stale results"
    );
    // Settled search allows Enter to proceed and direct-paste the matched item
    app.search_match_ids = Some([item2.id.clone()].into_iter().collect());
    app.set_paste_target(Some(fake_hwnd));
    let sink_before_settled = sink.lock().unwrap().len();
    ctx.input.push_key(Key::Enter);
    ctx.frame(&mut target, &mut app);
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut saw_settled_hide = false;
    while Instant::now() < deadline {
        let f_out = ctx.frame(&mut target, &mut app);
        if f_out.hide_window {
            saw_settled_hide = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    assert!(
        saw_settled_hide,
        "Enter after search results settle must proceed with export and direct-paste hide"
    );
    assert_eq!(sink.lock().unwrap().len(), sink_before_settled + 1);
    assert_eq!(app.test_direct_paste_log.as_ref().unwrap().len(), 4);
    app.search_query.clear();
    app.search_match_ids = None;

    // 8b. SnapshotLoaded syncs custom excluded_apps to UI thread and hide clears pending_direct_paste_dismiss
    let custom_excluded = vec!["my-vault.exe".to_string(), "keepassxc.exe".to_string()];
    let _ = app.tx.send(ReaderEvent::SnapshotLoaded {
        db_path: app.db_path.clone(),
        items: app.items.clone(),
        stats: app.stats.clone(),
        excluded_apps: custom_excluded.clone(),
        fingerprint: app.last_fingerprint.clone(),
        broadcast_to_browser: false,
        silent: true,
    });
    ctx.frame(&mut target, &mut app);
    assert_eq!(
        app.excluded_apps, custom_excluded,
        "SnapshotLoaded must sync custom excluded_apps to the UI thread"
    );
    app.pending_direct_paste_dismiss = true;
    app.prepare_hide_main_window();
    assert!(
        !app.pending_direct_paste_dismiss,
        "hiding main window must clear pending_direct_paste_dismiss"
    );

    // 9. Disabling direct_paste_on_enter stops direct paste on Enter
    app.config.direct_paste_on_enter = false;
    app.set_paste_target(Some(fake_hwnd));
    let _ = app.tx.send(ReaderEvent::NativeCopyDone {
        status: "copied".to_string(),
        direct_paste: true,
    });
    let disabled_out = ctx.frame(&mut target, &mut app);
    assert!(!disabled_out.hide_window);
    assert_eq!(app.test_direct_paste_log.as_ref().unwrap().len(), 4);

    // 10. Preferences view renders cleanly with direct_paste_on_enter toggle
    app.nav = NavSection::Preferences;
    ctx.frame(&mut target, &mut app);
}

#[test]
fn read_only_tags_filtering_watcher_reload_and_legacy_db_compat() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_path = tmp.path().join("reader_tags_test.db");

    // 1. Seed DB with tagged items
    let (id1, id2) = {
        let mut db = RelayDb::open_path(&db_path).expect("open db");
        let mut ra = ArchiveReassembler::default();
        let settings = RelaySettings::default();
        let item1 = match ingest_text(&mut db, &mut ra, "Deploy script v1".to_string(), &settings)
            .expect("ingest 1")
        {
            relay_core::ingest::TextIngestOutcome::Stored(it) => it,
            _ => panic!("expected stored"),
        };
        std::thread::sleep(Duration::from_millis(5));
        let item2 = match ingest_text(
            &mut db,
            &mut ra,
            "Prompt template alpha".to_string(),
            &settings,
        )
        .expect("ingest 2")
        {
            relay_core::ingest::TextIngestOutcome::Stored(it) => it,
            _ => panic!("expected stored"),
        };
        db.set_item_tags(&item1.id, &["devops".into(), "shared".into()])
            .expect("tags 1");
        db.set_item_tags(&item2.id, &["prompt".into(), "shared".into()])
            .expect("tags 2");
        db.prepare_clean_close();
        (item1.id, item2.id)
    };

    // 2. Open read-only in ClipRelayReaderApp
    let mut app = ClipRelayReaderApp::new(ReaderConfig::default(), Some(db_path.clone()));
    app.bg_started = true;
    app.nav = NavSection::AllItems;

    let counts = app.tag_counts().to_vec();
    assert_eq!(
        app.cached_tag_counts_rev, app.db_revision,
        "tag_counts must cache by db_revision"
    );
    assert!(counts.iter().any(|(t, c)| t == "shared" && *c == 2));
    assert!(counts.iter().any(|(t, c)| t == "devops" && *c == 1));
    assert!(counts.iter().any(|(t, c)| t == "prompt" && *c == 1));

    // 3. Filter by tag in both full mode and mini mode
    app.selected_tag = Some("devops".to_string());
    assert_eq!(app.filtered_items().len(), 1);
    assert_eq!(app.items[app.filtered_items()[0]].id, id1);
    assert_eq!(app.filtered_mini_items().len(), 1);
    assert_eq!(app.filtered_mini_items()[0].id, id1);

    // Render full mode and mini mode offscreen in light & dark themes
    let mut full_target = Offscreen::new(1120.0, 700.0, 1.0).expect("offscreen full");
    let mut ctx_light = Context::new(macos_light_for(FontScalePreset::Standard));
    let mut ctx_dark = Context::new(macos_dark_for(FontScalePreset::Standard));
    ctx_light.frame(&mut full_target, &mut app);
    ctx_dark.frame(&mut full_target, &mut app);

    app.mini_mode = true;
    let mut mini_target = Offscreen::new(420.0, 620.0, 1.0).expect("offscreen mini");
    ctx_light.frame(&mut mini_target, &mut app);
    ctx_dark.frame(&mut mini_target, &mut app);
    app.mini_mode = false;

    // 4. Verify #tag search works via strictly read-only connection
    let ro_db = RelayDb::open_read_only(&db_path).expect("open read only");
    let tag_hits = ro_db.search_item_ids("#prompt").expect("tag search");
    assert_eq!(tag_hits, vec![id2.clone()]);
    drop(ro_db);

    // 5. Mutate tags & text from main writer and reload snapshot in reader
    {
        let mut db = RelayDb::open_path(&db_path).expect("reopen writer");
        db.set_item_tags(&id2, &["prompt".into(), "release".into()])
            .expect("update tags");
        db.update_text_item_content(&id2, "Prompt template beta updated", true)
            .expect("update text");
        db.prepare_clean_close();
    }
    let snap = crate::watcher::read_db_snapshot(&db_path).expect("read updated snapshot");
    let _ = app.tx.send(ReaderEvent::SnapshotLoaded {
        db_path: db_path.clone(),
        items: snap.items,
        stats: snap.stats,
        excluded_apps: snap.excluded_apps,
        fingerprint: snap.fingerprint,
        broadcast_to_browser: false,
        silent: true,
    });
    app.drain_events();
    let reloaded = app.items.iter().find(|it| it.id == id2).expect("reloaded id2");
    assert_eq!(
        reloaded.tags,
        vec!["prompt".to_string(), "release".to_string()]
    );
    assert!(reloaded.preview_text.contains("beta updated"));

    // Verify cached tag_counts refreshes on db_revision bump
    let updated_counts = app.tag_counts().to_vec();
    assert_eq!(app.cached_tag_counts_rev, app.db_revision);
    assert!(updated_counts.iter().any(|(t, c)| t == "release" && *c == 1));
}
