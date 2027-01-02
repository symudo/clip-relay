use super::*;
use crate::actions::{
    run_pending_delete_ticker_loop, PENDING_DELETE_EXTEND_STEP, PENDING_DELETE_HARD_CAP,
    PENDING_DELETE_UNDO_WINDOW,
};
use crate::events::{compute_archive_tree_stats, ArchiveTreeStats};
use crate::filter::ListNavStep;
use crate::platform::restart_ingest_pipe_toast;
use crate::theme::{zinc_dark, zinc_light, zinc_light_for, SemanticPalette};
use crate::ui::hotkey_status_badge_style;
use crate::worker::{handle_ingest_pipe_request, SnapshotPayload};
use cpui::{Color, Context, Key, Offscreen, Shortcut};
use relay_core::direct_paste::{CapturedPasteTarget, TargetWindow, DEFAULT_PASTE_TARGET_TTL};
use relay_core::hotkey::{HotkeyParseError, DEFAULT_RELAY_HOTKEY};
use relay_core::ingest::ingest_text;
use relay_core::ingest_pipe::{EndpointPublishState, IngestPipeState};
use relay_core::protocol::{ArchiveEntryMeta, ArchiveReassembler};
use relay_core::storage::ItemKind;
use relay_ui_common::app_locale;

fn skip_non_code(bytes: &[u8], i: usize) -> Option<usize> {
    let len = bytes.len();
    if i >= len {
        return None;
    }
    // Line comment
    if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'/') {
        let mut j = i + 2;
        while j < len && bytes[j] != b'\n' {
            j += 1;
        }
        return Some(if j < len { j + 1 } else { len });
    }
    // Nested block comment
    if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
        let mut j = i + 2;
        let mut depth = 1usize;
        while j + 1 < len && depth > 0 {
            if bytes[j] == b'/' && bytes[j + 1] == b'*' {
                depth += 1;
                j += 2;
            } else if bytes[j] == b'*' && bytes[j + 1] == b'/' {
                depth -= 1;
                j += 2;
            } else {
                j += 1;
            }
        }
        return Some(j.min(len));
    }
    // Raw string literal: r"...", r#"..."#, br"...", br#"..."#
    let raw_r_pos = if bytes[i] == b'r' {
        Some(i)
    } else if bytes[i] == b'b' && bytes.get(i + 1) == Some(&b'r') {
        Some(i + 1)
    } else {
        None
    };
    if let Some(r_pos) = raw_r_pos {
        let preceded_by_ident = i > 0
            && (bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
        if !preceded_by_ident {
            let mut j = r_pos + 1;
            let mut hashes = 0usize;
            while j < len && bytes[j] == b'#' {
                hashes += 1;
                j += 1;
            }
            if j < len && bytes[j] == b'"' {
                j += 1;
                while j < len {
                    if bytes[j] == b'"' {
                        let mut k = j + 1;
                        let mut matched = 0usize;
                        while matched < hashes && k < len && bytes[k] == b'#' {
                            matched += 1;
                            k += 1;
                        }
                        if matched == hashes {
                            return Some(k);
                        }
                    }
                    j += 1;
                }
                return Some(len);
            }
        }
    }
    // Normal string literal
    if bytes[i] == b'"' {
        let mut j = i + 1;
        while j < len {
            if bytes[j] == b'\\' {
                j += 2;
            } else if bytes[j] == b'"' {
                return Some(j + 1);
            } else {
                j += 1;
            }
        }
        return Some(len);
    }
    // Char literal (avoid lifetimes like 'a or 'static)
    if bytes[i] == b'\'' {
        if bytes.get(i + 1) == Some(&b'\\') {
            let mut j = i + 2;
            while j < len && bytes[j] != b'\'' && bytes[j] != b'\n' {
                j += 1;
            }
            if j < len && bytes[j] == b'\'' {
                return Some(j + 1);
            }
        } else if i + 2 < len && bytes[i + 2] == b'\'' && bytes[i + 1] != b'\n' {
            return Some(i + 3);
        }
    }
    None
}

fn find_matching_brace(bytes: &[u8], open_brace: usize) -> Option<usize> {
    if bytes.get(open_brace) != Some(&b'{') {
        return None;
    }
    let mut i = open_brace;
    let mut depth = 0usize;
    while i < bytes.len() {
        if let Some(next) = skip_non_code(bytes, i) {
            i = next;
            continue;
        }
        if bytes[i] == b'{' {
            depth += 1;
        } else if bytes[i] == b'}' {
            depth -= 1;
            if depth == 0 {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

fn skip_ws_and_comments(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() {
        if bytes[i].is_ascii_whitespace() {
            i += 1;
        } else if bytes[i] == b'/' && matches!(bytes.get(i + 1), Some(b'/' | b'*')) {
            if let Some(next) = skip_non_code(bytes, i) {
                i = next;
            } else {
                break;
            }
        } else {
            break;
        }
    }
    i
}

fn match_cfg_test_attr(bytes: &[u8], i: usize) -> Option<usize> {
    if bytes.get(i) != Some(&b'#') || bytes.get(i + 1) != Some(&b'[') {
        return None;
    }
    let mut j = skip_ws_and_comments(bytes, i + 2);
    if !bytes[j..].starts_with(b"cfg") {
        return None;
    }
    j = skip_ws_and_comments(bytes, j + 3);
    if bytes.get(j) != Some(&b'(') {
        return None;
    }
    j = skip_ws_and_comments(bytes, j + 1);
    if !bytes[j..].starts_with(b"test") {
        return None;
    }
    let after_test = j + 4;
    if bytes
        .get(after_test)
        .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_')
    {
        return None;
    }
    j = skip_ws_and_comments(bytes, after_test);
    if bytes.get(j) != Some(&b')') {
        return None;
    }
    j = skip_ws_and_comments(bytes, j + 1);
    if bytes.get(j) != Some(&b']') {
        return None;
    }
    Some(j + 1)
}

fn skip_outer_attributes(bytes: &[u8], mut i: usize) -> usize {
    loop {
        i = skip_ws_and_comments(bytes, i);
        if bytes.get(i) != Some(&b'#') || bytes.get(i + 1) != Some(&b'[') {
            return i;
        }
        let mut j = i + 2;
        let mut depth = 1usize;
        while j < bytes.len() && depth > 0 {
            if let Some(next) = skip_non_code(bytes, j) {
                j = next;
                continue;
            }
            if bytes[j] == b'[' {
                depth += 1;
            } else if bytes[j] == b']' {
                depth -= 1;
            }
            j += 1;
        }
        i = j;
    }
}

fn starts_with_keyword(bytes: &[u8], i: usize, kw: &[u8]) -> bool {
    bytes[i..].starts_with(kw)
        && !bytes
            .get(i + kw.len())
            .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_')
}

fn skip_visibility(bytes: &[u8], i: usize) -> usize {
    if !starts_with_keyword(bytes, i, b"pub") {
        return i;
    }
    let mut j = skip_ws_and_comments(bytes, i + 3);
    if bytes.get(j) == Some(&b'(') {
        let mut depth = 1usize;
        j += 1;
        while j < bytes.len() && depth > 0 {
            if let Some(next) = skip_non_code(bytes, j) {
                j = next;
                continue;
            }
            if bytes[j] == b'(' {
                depth += 1;
            } else if bytes[j] == b')' {
                depth -= 1;
            }
            j += 1;
        }
        j = skip_ws_and_comments(bytes, j);
    }
    j
}

fn strip_inline_cfg_test(src: &str) -> String {
    let bytes = src.as_bytes();
    let mut out = String::with_capacity(src.len());
    let mut i = 0usize;
    let mut chunk_start = 0usize;

    while i < bytes.len() {
        if let Some(next) = skip_non_code(bytes, i) {
            i = next;
            continue;
        }
        if let Some(after_attr) = match_cfg_test_attr(bytes, i) {
            let mut j = skip_outer_attributes(bytes, after_attr);
            j = skip_visibility(bytes, j);
            for kw in [b"async".as_slice(), b"const", b"unsafe"] {
                if starts_with_keyword(bytes, j, kw) {
                    j = skip_ws_and_comments(bytes, j + kw.len());
                }
            }

            let stripped_end = if bytes.get(j) == Some(&b'{') {
                find_matching_brace(bytes, j).map(|end| end + 1)
            } else if starts_with_keyword(bytes, j, b"mod")
                || starts_with_keyword(bytes, j, b"fn")
                || starts_with_keyword(bytes, j, b"if")
            {
                // Scan forward to opening `{` (stopping at `;` for declarations like `mod tests;`)
                let mut k = j;
                let mut found_end = None;
                while k < bytes.len() {
                    if let Some(next) = skip_non_code(bytes, k) {
                        k = next;
                        continue;
                    }
                    if bytes[k] == b';' {
                        break;
                    }
                    if bytes[k] == b'{' {
                        found_end = find_matching_brace(bytes, k).map(|end| end + 1);
                        break;
                    }
                    k += 1;
                }
                found_end
            } else {
                None
            };

            if let Some(end) = stripped_end {
                out.push_str(&src[chunk_start..i]);
                i = end;
                chunk_start = end;
                continue;
            }
            i = after_attr;
            continue;
        }
        i += 1;
    }

    out.push_str(&src[chunk_start..]);
    out
}

fn collect_production_rust_sources() -> Vec<(String, String)> {
    fn visit(root: &std::path::Path, dir: &std::path::Path, out: &mut Vec<(String, String)>) {
        let mut entries: Vec<_> = std::fs::read_dir(dir)
            .unwrap_or_else(|err| panic!("read_dir {} failed: {err}", dir.display()))
            .map(|entry| entry.expect("dir entry"))
            .collect();
        entries.sort_by_key(|e| e.file_name());

        for entry in entries {
            let path = entry.path();
            let file_name = entry.file_name();
            if path.is_dir() {
                if file_name == "tests" {
                    continue;
                }
                visit(root, &path, out);
            } else if path.extension().and_then(|ext| ext.to_str()) == Some("rs") {
                if file_name == "tests.rs" {
                    continue;
                }
                let rel = path
                    .strip_prefix(root)
                    .expect("strip src prefix")
                    .to_string_lossy()
                    .replace('\\', "/");
                let raw = std::fs::read_to_string(&path)
                    .unwrap_or_else(|err| panic!("read {} failed: {err}", path.display()));
                out.push((rel, strip_inline_cfg_test(&raw)));
            }
        }
    }

    let src_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut sources = Vec::new();
    visit(&src_root, &src_root, &mut sources);
    assert!(
        !sources.is_empty(),
        "expected production Rust sources under {}",
        src_root.display()
    );
    sources
}

fn extract_fn_source<'a>(src: &'a str, fn_prefix: &str) -> Option<&'a str> {
    let start = src.find(fn_prefix)?;
    let bytes = src.as_bytes();
    let mut i = start + fn_prefix.len();
    while i < bytes.len() {
        if let Some(next) = skip_non_code(bytes, i) {
            i = next;
            continue;
        }
        if bytes[i] == b'{' {
            let end = find_matching_brace(bytes, i)?;
            return Some(&src[start..=end]);
        }
        i += 1;
    }
    None
}

#[test]
fn filters_all_six_categories_and_renders_centered_dialog_offscreen() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_path = tmp.path().join("cpui_test.db");
    let mut db = RelayDb::open_path(&db_path).expect("open db");
    let mut ra = ArchiveReassembler::default();
    let settings = RelaySettings::default();

    // Populate sample code archive + plain text, pin the text item
    let bc = "File: src/app.rs\n```rust\n#[derive(Debug)]\npub struct Demo { pub id: u32 }\n```\n\nFile: src/.env\n```dotenv\nSECRET=123\n```\n";
    let _ = ingest_text(&mut db, &mut ra, bc.to_string(), &settings).expect("ingest code");
    let text_item = match ingest_text(&mut db, &mut ra, "测试普通文本条目".to_string(), &settings)
        .expect("ingest text")
    {
        relay_core::ingest::TextIngestOutcome::Stored(it) => *it,
        _ => panic!("expected stored"),
    };
    db.set_pinned(&text_item.id, true).expect("pin");

    let core = SharedCore::new(db_path.clone(), db, false);
    let mut app = ClipRelayApp::new(core, settings);

    // Verify 6-category filter counts
    assert_eq!(app.count_for_filter(FilterKind::All), 2);
    assert_eq!(app.count_for_filter(FilterKind::Archive), 1);
    assert_eq!(app.count_for_filter(FilterKind::Text), 1);
    assert_eq!(app.count_for_filter(FilterKind::Pinned), 1);
    assert_eq!(app.count_for_filter(FilterKind::Image), 0);
    assert_eq!(app.count_for_filter(FilterKind::File), 0);

    // Render main window in dark & light themes
    let mut target = Offscreen::new(1060.0, 680.0, 1.0).expect("offscreen");
    let mut ctx_dark = Context::new(zinc_dark());
    ctx_dark.frame(&mut target, &mut app);
    assert_eq!((target.snapshot().width, target.snapshot().height), (1060, 680));

    // Open settings dialog and render frames in light theme
    app.open_settings_requested = true;
    let mut ctx_light = Context::new(zinc_light());
    ctx_light.frame(&mut target, &mut app);
    ctx_light.frame(&mut target, &mut app);

    // Multi-select combo render
    for item in &app.items {
        app.checked_ids.insert(item.id.clone());
    }
    ctx_dark.frame(&mut target, &mut app);

    // Simulate pasting a new item while on an unrelated filter & with stale multi-select
    app.filter_kind = FilterKind::Image;
    app.search_query = "unrelated".to_string();
    let new_id = app.items[1].id.clone();
    app.apply_snapshot(SnapshotPayload {
        items: app.items.clone(),
        stats: app.stats.clone(),
        select_id: Some(new_id.clone()),
        background_ingest: None,
        status: Some("已入库".to_string()),
        is_error: false,
        toast: true,
    });
    assert_eq!(app.selected_id.as_deref(), Some(new_id.as_str()));
    assert!(app.checked_ids.is_empty());
    assert_eq!(app.filter_kind, FilterKind::All);
    assert!(app.search_query.is_empty());

    // Verify built-in Chinese locale covers stepper tooltips & Windows-idiomatic copy label
    let loc = app_locale();
    assert_eq!(loc.decrease, "减少");
    assert_eq!(loc.increase, "增加");
    assert_eq!(loc.copy, "复制");

    // Clean shutdown must persist selected_item_id, pane ratios, font preset, and wrap mode
    app.latest_normal_size = Some((1060.0, 680.0));
    app.sidebar_width = 360.0;
    app.tree_pane_height = 310.0;
    app.preview_word_wrap = true;
    app.font_scale = FontScalePreset::Comfort;
    for preset in [
        FontScalePreset::Compact,
        FontScalePreset::Standard,
        FontScalePreset::Comfort,
    ] {
        let lt = zinc_light_for(preset);
        assert_eq!(lt.font_size.fract(), 0.0);
        assert_eq!(lt.font_size_sm.fract(), 0.0);
        assert_eq!(lt.font_size_heading.fract(), 0.0);
    }
    // SemanticPalette must crossfade smoothly with intermediate theme_fade frames (no midpoint snap)
    let lt_sem = SemanticPalette::for_theme(&zinc_light());
    let dk_sem = SemanticPalette::for_theme(&zinc_dark());
    let mid_theme = cpui::Theme {
        background: Color::hex(0x808080),
        surface: Color::hex(0x7a7a7a),
        ..zinc_light()
    };
    let mid_sem = SemanticPalette::for_theme(&mid_theme);
    assert!(mid_sem.red_bg.r < lt_sem.red_bg.r && mid_sem.red_bg.r > dk_sem.red_bg.r);
    assert_eq!(mid_sem.red_bg.a, 1.0);
    app.core.close_cleanly(app.current_persisted_settings());
    assert!(!tmp.path().join("cpui_test.db-wal").exists());
    assert!(!tmp.path().join("cpui_test.db-shm").exists());

    // Reopen DB & app -> previously selected item, font preset, and layout ratios must be restored!
    let db2 = RelayDb::open_path(&db_path).expect("reopen db");
    let s2 = db2.load_settings();
    assert_eq!(s2.selected_item_id.as_deref(), Some(new_id.as_str()));
    assert!((s2.sidebar_width - 360.0).abs() < 0.1);
    assert!((s2.tree_pane_height - 310.0).abs() < 0.1);
    assert!(s2.preview_word_wrap);
    assert_eq!(s2.font_scale_preset, "comfort");
    let core2 = SharedCore::new(db_path, db2, false);
    let app2 = ClipRelayApp::new(core2, s2);
    assert_eq!(app2.selected_id.as_deref(), Some(new_id.as_str()));
    assert!((app2.sidebar_width - 360.0).abs() < 0.1);
    assert!((app2.tree_pane_height - 310.0).abs() < 0.1);
    assert!(app2.preview_word_wrap);
    assert_eq!(app2.font_scale, FontScalePreset::Comfort);
}

#[test]
fn loads_detail_on_demand_searches_archive_paths_and_cancels_stale_responses() {
    use worker::{ItemDetailLoaded, SearchResultsLoaded};

    let tmp = tempfile::tempdir().expect("tempdir");
    let db_path = tmp.path().join("cpui_lazy_detail.db");
    let mut db = RelayDb::open_path(&db_path).expect("open db");
    let mut ra = ArchiveReassembler::default();
    let settings = RelaySettings::default();

    let bc1 = "File: crates/billing/src/invoice_calc.rs\n```rust\npub fn total() -> u32 { 42 }\n```\n\nFile: crates/billing/.env\n```dotenv\nKEY=secret\n```\n";
    let archive1 = match ingest_text(&mut db, &mut ra, bc1.to_string(), &settings).unwrap() {
        relay_core::ingest::TextIngestOutcome::Stored(it) => *it,
        _ => panic!("expected stored"),
    };

    std::thread::sleep(Duration::from_millis(5));
    let bc2 = "File: frontend/widgets/chart_view.ts\n```ts\nexport const chart = true\n```\n";
    let archive2 = match ingest_text(&mut db, &mut ra, bc2.to_string(), &settings).unwrap() {
        relay_core::ingest::TextIngestOutcome::Stored(it) => *it,
        _ => panic!("expected stored"),
    };

    let core = SharedCore::new(db_path, db, false);
    let mut app = ClipRelayApp::new(core, settings);

    // Startup uses summaries only; detail_cache starts empty until requested
    assert_eq!(app.items.len(), 2);
    assert!(app.detail_cache.is_empty());

    // Select archive1 and wait for on-demand detail + default preview from worker
    app.select_item(archive1.id.clone());
    assert_eq!(app.detail_loading_id.as_deref(), Some(archive1.id.as_str()));

    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while std::time::Instant::now() < deadline {
        app.drain_events();
        if app.detail_cache.contains_key(&archive1.id)
            && app
                .active_preview
                .as_ref()
                .map(|p| p.item_id == archive1.id)
                .unwrap_or(false)
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }

    let detail1 = app
        .detail_cache
        .get(&archive1.id)
        .expect("archive1 detail loaded");
    assert_eq!(detail1.manifest.len(), 2);
    assert!(detail1.unchecked_paths.contains(&"crates/billing/.env".to_string()));
    assert_eq!(
        app.active_preview.as_ref().map(|p| p.entry_path.as_str()),
        Some("crates/billing/src/invoice_calc.rs")
    );

    // Optimistic unchecked update stays in sync with detail_cache
    app.update_unchecked(&archive1.id, vec![]);
    assert!(app.detail_cache.get(&archive1.id).unwrap().unchecked_paths.is_empty());

    // Backend search matches path that only exists inside archive1's manifest
    app.search_query = "invoice_calc.rs".to_string();
    app.ensure_filtered_cache();
    let search_deadline = std::time::Instant::now() + Duration::from_secs(3);
    while std::time::Instant::now() < search_deadline {
        app.drain_events();
        if app.search_match_ids.is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    app.ensure_filtered_cache();
    assert_eq!(app.cached_filtered_indices.len(), 1);
    assert_eq!(app.items[app.cached_filtered_indices[0]].id, archive1.id);

    // Stale SearchResults with older seq must be ignored
    let stale_search_seq = app.search_debounce.seq().wrapping_sub(1);
    app.tx
        .send(AppEvent::SearchResults(SearchResultsLoaded {
            seq: stale_search_seq,
            query: "invoice_calc.rs".to_string(),
            matched_ids: vec![archive2.id.clone()],
        }))
        .unwrap();
    app.drain_events();
    app.ensure_filtered_cache();
    assert_eq!(app.cached_filtered_indices.len(), 1);
    assert_eq!(app.items[app.cached_filtered_indices[0]].id, archive1.id);

    // Stale ItemDetail with older seq must NOT overwrite newer selection's loading state or preview
    app.select_item(archive2.id.clone());
    let newer_detail_seq = app.detail_seq;
    let stale_detail_seq = newer_detail_seq.wrapping_sub(1);
    app.tx
        .send(AppEvent::ItemDetail(ItemDetailLoaded {
            seq: stale_detail_seq,
            item_id: archive1.id.clone(),
            detail: ItemDetail {
                manifest: vec![],
                unchecked_paths: vec![],
            },
        }))
        .unwrap();
    app.drain_events();
    assert_eq!(app.selected_id.as_deref(), Some(archive2.id.as_str()));
    assert!(app
        .active_preview
        .as_ref()
        .map(|p| p.item_id != archive1.id)
        .unwrap_or(true));
}

#[test]
fn guards_pinned_delete_supports_undo_and_renders_confirm_clear_dialog() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_path = tmp.path().join("cpui_delete_guard.db");
    let mut db = RelayDb::open_path(&db_path).expect("open db");
    let mut ra = ArchiveReassembler::default();
    let settings = RelaySettings::default();

    let pinned_item = match ingest_text(&mut db, &mut ra, "置顶保护内容".to_string(), &settings)
        .expect("ingest pinned")
    {
        relay_core::ingest::TextIngestOutcome::Stored(it) => *it,
        _ => panic!("expected stored"),
    };
    db.set_pinned(&pinned_item.id, true).expect("pin");

    let unpinned_item =
        match ingest_text(&mut db, &mut ra, "待删除普通内容".to_string(), &settings)
            .expect("ingest unpinned")
        {
            relay_core::ingest::TextIngestOutcome::Stored(it) => *it,
            _ => panic!("expected stored"),
        };

    let core = SharedCore::new(db_path.clone(), db, false);
    let mut app = ClipRelayApp::new(core, settings);
    assert_eq!(app.count_for_filter(FilterKind::All), 2);
    assert_eq!(app.visible_unpinned_count(), 1);

    // 1. Pinned item cannot be scheduled for delete
    app.schedule_delete(pinned_item.id.clone());
    assert!(app.pending_delete.is_none());
    assert!(app.status_is_error);
    assert_eq!(app.count_for_filter(FilterKind::All), 2);

    // 2. Unpinned item enters 5-second undo window and is hidden from visible list
    app.schedule_delete(unpinned_item.id.clone());
    assert!(app.pending_delete.is_some());
    assert!(!app.status_is_error);
    assert_eq!(app.count_for_filter(FilterKind::All), 1);
    assert_eq!(app.visible_unpinned_count(), 0);

    // Render offscreen with inline undo bar visible
    let mut target = Offscreen::new(1060.0, 680.0, 1.0).expect("offscreen");
    let mut ctx_light = Context::new(zinc_light());
    ctx_light.frame(&mut target, &mut app);

    // 3. Undo restores the item locally without touching DB
    app.undo_pending_delete();
    assert!(app.pending_delete.is_none());
    assert_eq!(app.count_for_filter(FilterKind::All), 2);
    assert_eq!(app.visible_unpinned_count(), 1);

    // 4. Open confirm-clear dialog and render offscreen
    app.open_confirm_clear_requested = true;
    ctx_light.frame(&mut target, &mut app);
    ctx_light.frame(&mut target, &mut app);

    // 5. Pending delete is flushed synchronously on clean shutdown
    app.schedule_delete(unpinned_item.id.clone());
    assert!(app.pending_delete.is_some());
    app.flush_pending_delete_sync();
    assert!(app.pending_delete.is_none());
    app.core.close_cleanly(app.current_persisted_settings());

    let db2 = RelayDb::open_path(&db_path).expect("reopen db");
    assert!(db2.get_item_meta(&pinned_item.id).expect("meta").is_some());
    assert!(db2.get_item_meta(&unpinned_item.id).expect("meta").is_none());
}

#[test]
fn reverts_pin_and_unchecked_state_when_sqlite_write_fails() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_path = tmp.path().join("rollback_test.db");
    let mut db = RelayDb::open_path(&db_path).expect("open db");
    let mut ra = ArchiveReassembler::default();
    let settings = RelaySettings::default();

    let bc = "File: src/app.rs\n```rust\npub fn hi() {}\n```\n\nFile: src/lib.rs\n```rust\npub fn lib() {}\n```\n";
    let archive_item = match ingest_text(&mut db, &mut ra, bc.to_string(), &settings)
        .expect("ingest code")
    {
        relay_core::ingest::TextIngestOutcome::Stored(it) => *it,
        _ => panic!("expected stored archive"),
    };
    std::thread::sleep(Duration::from_millis(5));
    let text_item = match ingest_text(&mut db, &mut ra, "第二条文本".to_string(), &settings)
        .expect("ingest text")
    {
        relay_core::ingest::TextIngestOutcome::Stored(it) => *it,
        _ => panic!("expected stored text"),
    };
    let archive_id = archive_item.id.clone();
    let text_id = text_item.id.clone();

    // Install a SQLite trigger via a separate connection so UPDATE on items always fails,
    // while SELECT still succeeds (exercising the refreshed rollback path).
    {
        let conn = rusqlite::Connection::open(&db_path).expect("raw sqlite");
        conn.execute_batch(
            "CREATE TRIGGER fail_items_update BEFORE UPDATE ON items
             BEGIN
               SELECT RAISE(ABORT, 'simulated sqlite write failure');
             END;",
        )
        .expect("create trigger");
    }

    let core = SharedCore::new(db_path.clone(), db, false);
    let mut app = ClipRelayApp::new(Arc::clone(&core), settings.clone());
    let initial_order: Vec<String> = app.items.iter().map(|i| i.id.clone()).collect();
    assert_eq!(app.stats.pinned_items, 0);

    // 1. Toggle pin on the second item -> optimistic update moves it to top & increments pinned_items
    let target_pin_id = initial_order[1].clone();
    app.toggle_pin(&target_pin_id);
    assert_eq!(app.stats.pinned_items, 1);
    assert_eq!(app.items[0].id, target_pin_id);
    assert!(app.items[0].pinned);

    // Wait for async worker failure event and drain
    let ev = app
        .rx
        .recv_timeout(Duration::from_secs(3))
        .expect("expected rollback snapshot event for pin failure");
    app.tx.send(ev).expect("requeue");
    app.drain_events();

    // Must revert pin status, pin count, sort order, and emit error toast + status
    assert_eq!(app.stats.pinned_items, 0);
    let reverted_order: Vec<String> = app.items.iter().map(|i| i.id.clone()).collect();
    assert_eq!(reverted_order, initial_order);
    assert!(!app.items.iter().any(|i| i.pinned));
    assert!(app.status_is_error);
    assert!(app.status_text.contains("simulated sqlite write failure"));
    assert!(app
        .pending_toasts
        .iter()
        .any(|t| t.is_error && t.text.contains("simulated sqlite write failure")));
    app.pending_toasts.clear();

    // Load archive detail + preview on demand before toggling unchecked paths
    app.select_item(archive_id.clone());
    let detail_deadline = std::time::Instant::now() + Duration::from_secs(3);
    while std::time::Instant::now() < detail_deadline {
        app.drain_events();
        if app.detail_cache.contains_key(&archive_id)
            && app
                .active_preview
                .as_ref()
                .map(|p| p.item_id == archive_id)
                .unwrap_or(false)
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(app.detail_cache.contains_key(&archive_id));
    app.pending_toasts.clear();

    // 2. Toggle unchecked paths on archive -> optimistic update adds path, then reverts on failure
    app.update_unchecked(&archive_id, vec!["src/app.rs".to_string()]);
    assert_eq!(
        app.detail_cache
            .get(&archive_id)
            .unwrap()
            .unchecked_paths,
        vec!["src/app.rs".to_string()]
    );

    let rb1_deadline = std::time::Instant::now() + Duration::from_secs(3);
    while std::time::Instant::now() < rb1_deadline {
        app.drain_events();
        if app
            .detail_cache
            .get(&archive_id)
            .unwrap()
            .unchecked_paths
            .is_empty()
            && !app.pending_toasts.is_empty()
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }

    assert!(app
        .detail_cache
        .get(&archive_id)
        .unwrap()
        .unchecked_paths
        .is_empty());
    assert!(app.status_is_error);
    assert!(app
        .pending_toasts
        .iter()
        .any(|t| t.is_error && t.text.contains("simulated sqlite write failure")));
    app.pending_toasts.clear();

    // 3. Fallback path when DB handle is unavailable (closed) -> AppEvent::Rollback* reverts state
    core.close_cleanly(settings);
    app.toggle_pin(&text_id);
    assert_eq!(app.stats.pinned_items, 1);
    let rb2_deadline = std::time::Instant::now() + Duration::from_secs(3);
    while std::time::Instant::now() < rb2_deadline {
        app.drain_events();
        if app.stats.pinned_items == 0 && !app.pending_toasts.is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(app.stats.pinned_items, 0);
    assert!(!app.items.iter().find(|i| i.id == text_id).unwrap().pinned);
    assert!(app.pending_toasts.iter().any(|t| t.is_error));
    app.pending_toasts.clear();

    app.update_unchecked(&archive_id, vec!["src/lib.rs".to_string()]);
    let rb3_deadline = std::time::Instant::now() + Duration::from_secs(3);
    while std::time::Instant::now() < rb3_deadline {
        app.drain_events();
        if app
            .detail_cache
            .get(&archive_id)
            .unwrap()
            .unchecked_paths
            .is_empty()
            && !app.pending_toasts.is_empty()
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(app
        .detail_cache
        .get(&archive_id)
        .unwrap()
        .unchecked_paths
        .is_empty());
    assert!(app.pending_toasts.iter().any(|t| t.is_error));
}

#[test]
fn persists_privacy_settings_and_updates_worker_filter_immediately() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_path = tmp.path().join("cpui_privacy_settings.db");
    let db = RelayDb::open_path(&db_path).expect("open db");
    let settings = db.load_settings();
    assert!(settings.respect_privacy_formats);
    assert!(settings.excluded_apps.contains(&"keepass.exe".to_string()));

    let core = SharedCore::new(db_path.clone(), db, false);
    let mut app = ClipRelayApp::new(Arc::clone(&core), settings);

    // Open settings dialog and edit excluded apps + privacy format toggle
    app.open_settings_requested = true;
    app.set_excluded_apps_input = "KeePass.exe, 1Password.exe, company-vault.exe".to_string();
    app.settings.respect_privacy_formats = false;

    let mut target = Offscreen::new(1060.0, 760.0, 1.0).expect("offscreen");
    let mut ctx_light = Context::new(zinc_light());
    let t0 = Instant::now();
    ctx_light.input.time = Some(t0);
    ctx_light.frame(&mut target, &mut app);
    ctx_light.input.time = Some(t0 + Duration::from_millis(500));
    ctx_light.frame(&mut target, &mut app);
    ctx_light.input.pointer = Some((530.0, 380.0));
    ctx_light.input.scroll = 500.0;
    ctx_light.input.time = Some(t0 + Duration::from_millis(600));
    ctx_light.frame(&mut target, &mut app);
    ctx_light.input.scroll = 0.0;
    ctx_light.input.time = Some(t0 + Duration::from_millis(1200));
    ctx_light.frame(&mut target, &mut app);

    // Editing excluded_apps without blur/Enter/dialog-close must NOT spawn per-keystroke saves
    assert_eq!(
        core.settings_save_seq.load(Ordering::SeqCst),
        0,
        "typing in excluded_apps must not spawn SQLite saves on every frame/keystroke"
    );

    // Closing the settings dialog via Esc commits the edited excluded_apps once and syncs worker filter immediately
    ctx_light.input.keys.push(Key::Escape);
    ctx_light.input.time = Some(t0 + Duration::from_millis(1300));
    ctx_light.frame(&mut target, &mut app);
    ctx_light.input.keys.clear();
    ctx_light.input.time = Some(t0 + Duration::from_millis(1400));
    ctx_light.frame(&mut target, &mut app);

    assert_eq!(
        core.settings_save_seq.load(Ordering::SeqCst),
        1,
        "closing the settings dialog should persist excluded_apps exactly once"
    );
    let live_filter = core.privacy_filter();
    assert!(!live_filter.respect_privacy_formats);
    assert_eq!(
        live_filter.excluded_apps,
        vec![
            "keepass.exe".to_string(),
            "1password.exe".to_string(),
            "company-vault.exe".to_string(),
        ]
    );

    // Close cleanly and reopen DB -> settings must persist across restart
    app.core.close_cleanly(app.current_persisted_settings());
    let db2 = RelayDb::open_path(&db_path).expect("reopen db");
    let s2 = db2.load_settings();
    assert!(!s2.respect_privacy_formats);
    assert_eq!(
        s2.excluded_apps,
        vec![
            "keepass.exe".to_string(),
            "1password.exe".to_string(),
            "company-vault.exe".to_string(),
        ]
    );
    let core2 = SharedCore::new(db_path, db2, false);
    let app2 = ClipRelayApp::new(core2, s2);
    assert_eq!(
        app2.set_excluded_apps_input,
        "keepass.exe, 1password.exe, company-vault.exe"
    );
}

#[test]
fn flushes_uncommitted_excluded_apps_before_hiding_to_tray() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_path = tmp.path().join("cpui_tray_hide_flush.db");
    let db = RelayDb::open_path(&db_path).expect("open db");
    let settings = db.load_settings();

    let core = SharedCore::new(db_path, db, false);
    let mut app = ClipRelayApp::new(Arc::clone(&core), settings);

    // No-op when input matches current settings
    app.flush_pending_excluded_apps_if_dirty();
    assert_eq!(core.settings_save_seq.load(Ordering::SeqCst), 0);

    // Simulate editing excluded_apps in the open settings dialog without blurring or closing it
    app.set_excluded_apps_input = "keepass.exe, SecretVault.exe".to_string();
    assert_eq!(core.settings_save_seq.load(Ordering::SeqCst), 0);

    // Hiding to tray flushes the pending edit immediately so background auto-capture sees it
    app.flush_pending_excluded_apps_if_dirty();
    assert_eq!(core.settings_save_seq.load(Ordering::SeqCst), 1);
    assert_eq!(
        app.settings.excluded_apps,
        vec!["keepass.exe".to_string(), "secretvault.exe".to_string()]
    );
    assert_eq!(
        core.privacy_filter().excluded_apps,
        vec!["keepass.exe".to_string(), "secretvault.exe".to_string()]
    );

    // Subsequent flush without further edits is a no-op
    app.flush_pending_excluded_apps_if_dirty();
    assert_eq!(core.settings_save_seq.load(Ordering::SeqCst), 1);
}

#[test]
fn debounces_rapid_search_input_and_clears_immediately_on_empty_query() {
    use relay_core::ingest::TextIngestOutcome;

    let tmp = tempfile::tempdir().expect("tempdir");
    let db_path = tmp.path().join("cpui_search_debounce.db");
    let mut db = RelayDb::open_path(&db_path).expect("open db");
    let mut ra = ArchiveReassembler::default();
    let settings = RelaySettings::default();

    let archive1 = match ingest_text(
        &mut db,
        &mut ra,
        "File: crates/billing/src/invoice_calc.rs\n```rust\npub fn total() -> i32 { 42 }\n```\n"
            .to_string(),
        &settings,
    )
    .unwrap()
    {
        TextIngestOutcome::Stored(it) => *it,
        _ => panic!("expected stored"),
    };
    let _text = match ingest_text(
        &mut db,
        &mut ra,
        "Unrelated plain note".to_string(),
        &settings,
    )
    .unwrap()
    {
        TextIngestOutcome::Stored(it) => *it,
        _ => panic!("expected stored"),
    };

    let core = SharedCore::new(db_path, db, false);
    let mut app = ClipRelayApp::new(core, settings);
    let t0 = Instant::now();

    // Rapid keystrokes within debounce window must coalesce without dispatching
    for (idx, partial) in ["i", "in", "inv", "invo", "invoice_calc.rs"]
        .into_iter()
        .enumerate()
    {
        app.search_query = partial.to_string();
        let dispatched = app.sync_search_query_at(t0 + Duration::from_millis((idx as u64) * 30));
        assert!(!dispatched, "should not dispatch during rapid typing at step {idx}");
        assert_eq!(app.search_debounce.seq(), 0);
    }

    // Still before debounce expiry (last edit was at t0 + 120ms, window is 175ms -> due at t0 + 295ms)
    assert!(!app.sync_search_query_at(t0 + Duration::from_millis(250)));
    assert_eq!(app.search_debounce.seq(), 0);

    // Once debounce window elapses, exactly one search is dispatched
    assert!(app.sync_search_query_at(t0 + Duration::from_millis(300)));
    assert_eq!(app.search_debounce.seq(), 1);
    assert_eq!(app.search_debounce.last_dispatched(), "invoice_calc.rs");

    // Wait for worker result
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
        .map(|ids| ids.contains(&archive1.id) && ids.len() == 1)
        .unwrap_or(false));

    // Edit and backspace back to the prior query within the debounce window:
    // Scheduled clears search_match_ids, so backspacing must re-schedule and re-dispatch.
    app.search_query = "invoice_calc.rsx".to_string();
    assert!(!app.sync_search_query_at(t0 + Duration::from_millis(310)));
    assert!(app.search_match_ids.is_none());
    assert_eq!(app.search_debounce.pending_query(), Some("invoice_calc.rsx"));

    app.search_query = "invoice_calc.rs".to_string();
    let backspace_at = t0 + Duration::from_millis(360);
    assert!(!app.sync_search_query_at(backspace_at));
    assert!(app.search_match_ids.is_none());
    assert_eq!(app.search_debounce.pending_query(), Some("invoice_calc.rs"));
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
    assert_eq!(app.search_debounce.last_dispatched(), "invoice_calc.rs");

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
        .map(|ids| ids.contains(&archive1.id) && ids.len() == 1)
        .unwrap_or(false));

    // Clearing search resets results immediately without waiting for debounce
    app.search_query.clear();
    assert!(!app.sync_search_query_at(
        backspace_at + relay_ui_common::SEARCH_DEBOUNCE_WINDOW + Duration::from_millis(10)
    ));
    assert!(app.search_match_ids.is_none());
    assert!(app.search_debounce.last_dispatched().is_empty());
    assert!(app.search_debounce.pending_query().is_none());
    assert!(app.search_debounce.pending_deadline().is_none());
}

fn color_dist(a: Color, b: Color) -> f32 {
    let dr = a.r - b.r;
    let dg = a.g - b.g;
    let db = a.b - b.b;
    (dr * dr + dg * dg + db * db).sqrt()
}

#[test]
fn dark_and_light_hover_button_tokens_stay_distinct_from_card_and_muted_surfaces() {
    for (name, theme) in [("light", zinc_light()), ("dark", zinc_dark())] {
        let sem = SemanticPalette::for_theme(&theme);
        for (label, c) in [
            ("emerald_hover", sem.emerald_hover),
            ("emerald_hover_border", sem.emerald_hover_border),
            ("amber_hover", sem.amber_hover),
            ("amber_hover_border", sem.amber_hover_border),
            ("btn_hover_bg", sem.btn_hover_bg),
            ("btn_hover_border", sem.btn_hover_border),
            ("red_hover", sem.red_hover),
        ] {
            assert!(
                c.a >= 0.99,
                "{name} {label} must be opaque to prevent alpha hover flash"
            );
        }
        assert!(
            color_dist(sem.emerald_hover, sem.emerald_bg) >= 0.06,
            "{name} emerald banner button hover bg must not blend into emerald_bg"
        );
        assert!(
            color_dist(sem.emerald_hover_border, sem.emerald_bg) >= 0.15,
            "{name} emerald banner button hover border must stay clearly visible"
        );
        assert!(
            color_dist(sem.amber_hover, sem.amber_bg) >= 0.06,
            "{name} amber banner button hover bg must not blend into amber_bg"
        );
        assert!(
            color_dist(sem.amber_hover_border, sem.amber_bg) >= 0.15,
            "{name} amber banner button hover border must stay clearly visible"
        );
        assert!(
            color_dist(sem.amber_hover, theme.muted) >= 0.06,
            "{name} pinned star hover bg must not blend into hovered card (theme.muted)"
        );
        assert!(
            color_dist(sem.amber_hover_border, theme.muted) >= 0.15,
            "{name} pinned star hover border must stay clearly visible"
        );
        assert!(
            color_dist(sem.btn_hover_bg, theme.muted) >= 0.05,
            "{name} card action button hover bg must not blend into hovered card"
        );
        assert!(
            color_dist(sem.btn_hover_border, theme.muted) >= 0.15,
            "{name} card action button hover border must stay clearly visible"
        );
    }
}

#[test]
fn pending_hide_to_tray_is_consumed_in_ui_frame_and_flushes_state() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_path = tmp.path().join("cpui_close_regression.db");
    let mut db = RelayDb::open_path(&db_path).expect("open db");
    let mut ra = ArchiveReassembler::default();
    let settings = db.load_settings();
    let item = match ingest_text(
        &mut db,
        &mut ra,
        "File: src/app.rs\n```rust\nfn main() {}\n```\n".to_string(),
        &settings,
    )
    .expect("ingest")
    {
        relay_core::ingest::TextIngestOutcome::Stored(it) => *it,
        _ => panic!("expected stored"),
    };
    let blob_ref = db.get_item_blob_ref(&item.id).unwrap().unwrap();
    let raw_bytes = db.get_blob_by_sha256(&blob_ref.blob_sha256).unwrap();

    let core = SharedCore::new(db_path, db, false);
    let mut app = ClipRelayApp::new(Arc::clone(&core), settings);
    // Render one normal frame first (window is open and settled), then seed cache & trigger hide
    let mut target = Offscreen::new(980.0, 640.0, 1.0).expect("offscreen");
    let mut ctx = Context::new(zinc_dark());
    let open_out = ctx.frame(&mut target, &mut app);
    assert!(!open_out.hide_window);
    // Drain any initial async preview spawned during first frame before seeding cache
    let drain_deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < drain_deadline {
        app.drain_events();
        if app.detail_cache.contains_key(&item.id) {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }

    let _ = core
        .archive_cache
        .get_or_load(&blob_ref.blob_sha256, || {
            relay_core::protocol::IndexedZipArchive::new(raw_bytes.clone())
        })
        .expect("seed cache");
    assert_eq!(
        core.archive_cache.cached_sha256().as_deref(),
        Some(blob_ref.blob_sha256.as_str())
    );

    app.set_excluded_apps_input = "keepass.exe, bitwarden.exe".to_string();
    app.pending_hide_to_tray = true;

    // Next ui() frame must immediately emit FrameOutput::hide_window, consume pending_hide_to_tray,
    // flush excluded_apps, and evict active archive cache (never waiting on App::update()).
    let hide_out = ctx.frame(&mut target, &mut app);
    assert!(
        hide_out.hide_window,
        "ui() must emit hide_window=true immediately on pending_hide_to_tray"
    );
    assert!(
        !app.pending_hide_to_tray,
        "ui() must consume pending_hide_to_tray on the very next frame"
    );
    assert!(
        core.archive_cache.cached_sha256().is_none(),
        "hiding to tray must evict active archive cache"
    );
    assert_eq!(
        core.settings_save_seq.load(Ordering::SeqCst),
        1,
        "hiding to tray must flush pending excluded_apps edits"
    );

    // Without tray initialized, close_requested() allows closing and marks shutdown
    assert!(app.close_requested(Window::MAIN));
    assert!(core.shutting_down.load(Ordering::SeqCst));
}

#[test]
fn settings_dialog_uses_fixed_header_footer_with_single_inner_scroll() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_path = tmp.path().join("cpui_settings_single_scroll.db");
    let db = RelayDb::open_path(&db_path).expect("open db");
    let settings = db.load_settings();
    let core = SharedCore::new(db_path, db, false);
    let mut app = ClipRelayApp::new(core, settings);
    app.open_settings_requested = true;
    app.settings_show_advanced = true;

    // Exercise short, standard, and tall viewports across both themes so the fixed-height
    // dialog panel + single inner scroll body never panics or regresses layout.
    for (w, h) in [(820.0, 480.0), (980.0, 620.0), (1200.0, 900.0)] {
        for theme in [zinc_dark(), zinc_light()] {
            app.open_settings_requested = true;
            let mut target = Offscreen::new(w, h, 1.0).expect("offscreen");
            let mut ctx = Context::new(theme);
            ctx.frame(&mut target, &mut app);
            ctx.frame(&mut target, &mut app);
        }
    }

    // Static guard: settings dialog must pin height on `.panel(...)`, lay out a 3-part
    // `ui.column().w_fill().h_fill().gap(0)`, and keep exactly one `ui.scroll().fill()`
    // strictly between the fixed Header and Footer (preventing double scrollbars).
    let body = include_str!("ui/settings_dialog.rs");
    assert!(
        body.contains("fn render_settings_dialog("),
        "render_settings_dialog present"
    );

    assert!(
        body.contains(".panel(|s| s.h(Sizing::Percent(0.84)).max_h(680).p(0).gap(0))"),
        "settings dialog must size its panel explicitly to prevent outer dialog scrollbar"
    );
    assert!(
        body.contains("ui.column().w_fill().h_fill().gap(0)"),
        "settings dialog must use a 3-part w_fill/h_fill column to pin header and footer"
    );
    assert_eq!(
        body.matches("ui.scroll()").count(),
        1,
        "settings dialog must contain exactly one inner ui.scroll() region"
    );
    let scroll_pos = body
        .find("ui.scroll().fill()")
        .expect("settings dialog body must use ui.scroll().fill()");
    let header_pos = body
        .find("ui.heading(\"设置\")")
        .expect("settings dialog header present");
    let footer_pos = body
        .find("ui.button(\"完成\")")
        .expect("settings dialog footer present");
    assert!(
        header_pos < scroll_pos && scroll_pos < footer_pos,
        "Header must stay above ui.scroll().fill() and Footer must stay below it"
    );
}

#[test]
fn main_window_multipart_bar_and_all_icon_only_buttons_render_safely_without_popups_outside() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_path = tmp.path().join("cpui_icon_only_and_popups.db");
    let mut db = RelayDb::open_path(&db_path).expect("open db");
    let mut ra = ArchiveReassembler::default();
    let settings = db.load_settings();
    let item = match ingest_text(
        &mut db,
        &mut ra,
        "File: src/main.rs\n```rust\nfn main() {}\n```\n".to_string(),
        &settings,
    )
    .expect("ingest")
    {
        relay_core::ingest::TextIngestOutcome::Stored(it) => *it,
        _ => panic!("expected stored"),
    };
    let core = SharedCore::new(db_path, db, false);
    let mut app = ClipRelayApp::new(core, settings);
    app.selected_id = Some(item.id.clone());
    app.multipart = Some(MultipartState {
        archive_name: "demo.zip".to_string(),
        parts: vec!["part-1".to_string(), "part-2".to_string()],
        copied_parts: HashSet::from([0]),
        last_copied_idx: 0,
    });
    app.pending_delete = Some((item.id, Instant::now()));

    // Rendering with multipart bar, pending delete bar, and selected item exercises every
    // icon_only button in debug mode (cpui panics if any icon_only button lacks .tooltip()).
    let mut target = Offscreen::new(1060.0, 680.0, 1.0).expect("offscreen");
    for theme in [zinc_light(), zinc_dark()] {
        let mut ctx = Context::new(theme);
        ctx.frame(&mut target, &mut app);
    }

    for (name, src) in collect_production_rust_sources() {
        assert!(
            !src.contains(".popups_outside(true)"),
            "relay-cpui ({name}) must keep popups_outside disabled so tooltips stay anchored inside window"
        );
    }
}

#[test]
fn workspace_ui_crates_pin_matching_cpui_versions() {
    fn extract_dep_version(toml: &str, dep: &str) -> String {
        for line in toml.lines() {
            let trimmed = line.trim();
            if let Some(rest) = trimmed.strip_prefix(&format!("{dep} =")) {
                let rest = rest.trim();
                if let Some(q) = rest.strip_prefix('"') {
                    return q.split('"').next().unwrap_or("").to_string();
                }
                if let Some(idx) = rest.find("version = \"") {
                    let after = &rest[idx + "version = \"".len()..];
                    return after.split('"').next().unwrap_or("").to_string();
                }
            }
        }
        panic!("dependency {dep} not found");
    }

    let manifest_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let common_toml =
        std::fs::read_to_string(manifest_dir.join("../relay-ui-common/Cargo.toml"))
            .expect("read relay-ui-common Cargo.toml");
    let cpui_toml = std::fs::read_to_string(manifest_dir.join("Cargo.toml"))
        .expect("read relay-cpui Cargo.toml");
    let reader_toml = std::fs::read_to_string(manifest_dir.join("../relay-reader/Cargo.toml"))
        .expect("read relay-reader Cargo.toml");

    let v_common = extract_dep_version(&common_toml, "cpui");
    let v_cpui = extract_dep_version(&cpui_toml, "cpui");
    let v_reader = extract_dep_version(&reader_toml, "cpui");
    assert_eq!(
        v_common, v_cpui,
        "relay-ui-common cpui version must match relay-cpui"
    );
    assert_eq!(
        v_reader, v_cpui,
        "relay-reader cpui version must match relay-cpui"
    );

    let d_cpui = extract_dep_version(&cpui_toml, "cpui-desktop");
    let d_reader = extract_dep_version(&reader_toml, "cpui-desktop");
    assert_eq!(
        d_cpui, d_reader,
        "relay-cpui and relay-reader must pin the same cpui-desktop version"
    );
}

#[test]
fn global_hotkey_settings_ui_rebinds_disables_handles_conflicts_and_renders_offscreen() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_path = tmp.path().join("cpui_hotkey_test.db");
    let db = RelayDb::open_path(&db_path).expect("open db");
    let settings = db.load_settings();
    assert_eq!(
        settings.global_hotkey.as_deref(),
        Some(DEFAULT_RELAY_HOTKEY)
    );
    let core = SharedCore::new(db_path, db, false);
    let mut app = ClipRelayApp::new(core, settings);
    assert!(app.hotkey_enabled);
    assert_eq!(app.hotkey_input, DEFAULT_RELAY_HOTKEY);

    // Invalid bare key sets inline error and preserves previous setting
    app.hotkey_input = "V".to_string();
    app.apply_hotkey_input_text();
    assert!(app.hotkey_error.is_some());
    assert_eq!(
        app.settings.global_hotkey.as_deref(),
        Some(DEFAULT_RELAY_HOTKEY)
    );

    // Valid rebind canonicalizes, clears error, updates persisted settings, and marks tray dirty
    app.hotkey_input = "alt + shift + k".to_string();
    app.apply_hotkey_input_text();
    assert!(app.hotkey_error.is_none());
    assert_eq!(app.hotkey_input, "Alt+Shift+K");
    assert_eq!(app.settings.global_hotkey.as_deref(), Some("Alt+Shift+K"));
    assert!(app.tray_menu_dirty);

    // Disable hotkey clears persisted value and sets Disabled status
    app.apply_global_hotkey(None);
    assert!(!app.hotkey_enabled);
    assert_eq!(app.settings.global_hotkey, None);
    assert_eq!(app.hotkey_status, HotkeyStatus::Disabled);

    // Re-enabling switch with leftover invalid text must stay enabled (no snap-back)
    app.hotkey_input = "V".to_string();
    app.toggle_hotkey_enabled(true);
    assert!(
        app.hotkey_enabled,
        "enabling switch with invalid input must keep switch ON so user can edit"
    );
    assert!(app.hotkey_error.is_some());
    app.apply_global_hotkey(None);

    // Open settings dialog and test shortcut recording + Escape cancellation
    app.open_settings_requested = true;
    let mut target = Offscreen::new(1060.0, 740.0, 1.0).expect("offscreen");
    let mut ctx_dark = Context::new(zinc_dark());
    ctx_dark.frame(&mut target, &mut app);
    ctx_dark.frame(&mut target, &mut app);

    app.hotkey_enabled = true;
    app.hotkey_recording = true;
    ctx_dark.input.push_key(Key::Escape);
    ctx_dark.frame(&mut target, &mut app);
    assert!(!app.hotkey_recording, "Escape must cancel hotkey recording");
    assert!(
        app.settings_dialog_open,
        "Escape during recording must not close settings dialog"
    );

    // Recording a valid modifier+key combination applies it immediately
    app.set_hotkey_recording(true);
    ctx_dark.input.push_shortcut(Shortcut {
        mods: cpui::Mods {
            ctrl: true,
            alt: false,
            shift: true,
            cmd: false,
        },
        key: cpui::KeyCode::Char('j'),
    });
    ctx_dark.frame(&mut target, &mut app);
    assert!(!app.hotkey_recording);
    assert_eq!(app.hotkey_input, "Ctrl+Shift+J");
    assert_eq!(app.settings.global_hotkey.as_deref(), Some("Ctrl+Shift+J"));

    // Recording a Shift-produced character ('!' for Ctrl+Shift+1) maps to Ctrl+Shift+1
    app.set_hotkey_recording(true);
    ctx_dark.input.push_shortcut(Shortcut {
        mods: cpui::Mods {
            ctrl: true,
            alt: false,
            shift: true,
            cmd: false,
        },
        key: cpui::KeyCode::Char('!'),
    });
    ctx_dark.frame(&mut target, &mut app);
    assert!(!app.hotkey_recording);
    assert_eq!(app.hotkey_input, "Ctrl+Shift+1");

    // Bare Space/Enter while recording must NOT exit recording; shows missing-modifier error
    app.set_hotkey_recording(true);
    ctx_dark.input.push_key(Key::Space);
    ctx_dark.frame(&mut target, &mut app);
    assert!(
        app.hotkey_recording,
        "bare Space must not deactivate recording"
    );
    assert!(app.hotkey_error.is_some());

    // Windows system-reserved combo (Alt+F4) during recording is rejected with specific error
    ctx_dark.input.push_shortcut(Shortcut {
        mods: cpui::Mods {
            ctrl: false,
            alt: true,
            shift: false,
            cmd: false,
        },
        key: cpui::KeyCode::Named(Key::F4),
    });
    ctx_dark.frame(&mut target, &mut app);
    assert!(app.hotkey_recording);
    assert!(
        app.hotkey_error
            .as_deref()
            .unwrap_or("")
            .contains("系统保留"),
        "Alt+F4 must report system-reserved error"
    );

    // Pressing bare Space when a prior hotkey_error is already present must refresh the error
    // to MissingModifier instead of leaving the stale system-reserved message.
    ctx_dark.input.push_key(Key::Space);
    ctx_dark.frame(&mut target, &mut app);
    assert!(app.hotkey_recording);
    assert_eq!(
        app.hotkey_error.as_deref(),
        Some(HotkeyParseError::MissingModifier.to_string().as_str()),
        "bare Space after prior error must refresh to MissingModifier"
    );

    // Exiting recording via Escape after a validation error must clear the error and
    // unconditionally resync hotkey_status from GlobalHotkeyManager::set_suspended(false).
    app.ensure_hotkey_manager();
    app.set_hotkey_recording(false);
    app.set_hotkey_recording(true);
    app.hotkey_error = Some("stale error".to_string());
    app.hotkey_status = HotkeyStatus::Disabled;
    ctx_dark.input.push_key(Key::Escape);
    ctx_dark.frame(&mut target, &mut app);
    assert!(!app.hotkey_recording);
    assert!(app.hotkey_error.is_none());
    assert!(!app.hotkey_manager.as_ref().unwrap().is_suspended());
    assert_eq!(
        &app.hotkey_status,
        app.hotkey_manager.as_ref().unwrap().status(),
        "Escape cancel must resync hotkey_status from manager"
    );

    // Exiting recording while hotkey_error is still Some (e.g. closing dialog / switching away)
    // must still unconditionally resync hotkey_status from manager.
    app.set_hotkey_recording(true);
    app.hotkey_error = Some("validation error".to_string());
    app.hotkey_status = HotkeyStatus::Disabled;
    app.set_hotkey_recording(false);
    assert!(!app.hotkey_recording);
    assert!(!app.hotkey_manager.as_ref().unwrap().is_suspended());
    assert_eq!(
        &app.hotkey_status,
        app.hotkey_manager.as_ref().unwrap().status(),
        "set_hotkey_recording(false) must resync hotkey_status even when hotkey_error is Some"
    );

    // apply_hotkey_input_text failure while recording must exit recording and unsuspend manager
    app.set_hotkey_recording(true);
    app.hotkey_input = "V".to_string();
    app.apply_hotkey_input_text();
    assert!(!app.hotkey_recording);
    assert!(!app.hotkey_manager.as_ref().unwrap().is_suspended());
    assert!(app.hotkey_error.is_some());

    // Titlebar Minimize and Close (hide-to-tray) while recording must exit recording and restore hotkey
    struct WindowActionHarness {
        app: ClipRelayApp,
        action: fn(&mut ClipRelayApp, &mut Ui<'_>),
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
    let min_out = ctx_dark.frame(&mut target, &mut harness);
    assert!(min_out.minimize_window);
    assert!(!harness.app.hotkey_recording);
    assert!(!harness.app.hotkey_manager.as_ref().unwrap().is_suspended());

    harness.app.set_hotkey_recording(true);
    assert!(harness.app.hotkey_manager.as_ref().unwrap().is_suspended());
    harness.action = |a, ui| a.close_or_hide_main_window_with(true, ui);
    let hide_out = ctx_dark.frame(&mut target, &mut harness);
    app = harness.app;
    assert!(hide_out.hide_window);
    assert!(!app.hotkey_recording);
    assert!(!app.hotkey_manager.as_ref().unwrap().is_suspended());

    // Recording suspends GlobalHotkeyManager and restores it on pending_hide_to_tray
    app.set_hotkey_recording(true);
    assert!(app.hotkey_manager.as_ref().unwrap().is_suspended());
    app.pending_hide_to_tray = true;
    ctx_dark.frame(&mut target, &mut app);
    assert!(!app.hotkey_recording);
    assert!(!app.hotkey_manager.as_ref().unwrap().is_suspended());

    // Re-open settings dialog and verify dark/light badge border contrast against card bg
    for (name, theme) in [("light", zinc_light()), ("dark", zinc_dark())] {
        let sem = SemanticPalette::for_theme(&theme);
        for status in [
            HotkeyStatus::Disabled,
            HotkeyStatus::UnsupportedPlatform {
                configured: Some("Ctrl+Alt+V".to_string()),
            },
        ] {
            let (bg, border, _, _) = hotkey_status_badge_style(&status, &theme, &sem);
            assert_ne!(
                border, theme.muted,
                "{name} theme hotkey badge border must contrast against t.muted card bg"
            );
            assert_ne!(
                border, bg,
                "{name} theme hotkey badge border must contrast against badge bg"
            );
        }
    }

    // Render both Active and Conflict visual states in dark & light themes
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
        let png = relay_core::ingest::encode_rgba_to_png(
            snap.width as usize,
            snap.height as usize,
            rgba,
        )
        .expect("encode png");
        std::fs::write(dump_dir.join(filename), png).expect("write png");
    };

    app.hotkey_status = HotkeyStatus::Active("Ctrl+Alt+V".to_string());
    app.hotkey_input = "Ctrl+Alt+V".to_string();
    if dump {
        std::thread::sleep(Duration::from_millis(260));
        ctx_dark.frame(&mut target, &mut app);
        save_png(&target, "clip_relay_settings_hotkey_dark_active.png");
    } else {
        ctx_dark.frame(&mut target, &mut app);
    }

    let mut ctx_light = Context::new(zinc_light());
    app.open_settings_requested = true;
    app.hotkey_status = HotkeyStatus::Conflict {
        shortcut: "Ctrl+Alt+V".to_string(),
        reason: "快捷键 Ctrl+Alt+V 已被其他程序占用，请更换其他组合".to_string(),
    };
    ctx_light.frame(&mut target, &mut app);
    if dump {
        for _ in 0..20 {
            std::thread::sleep(Duration::from_millis(16));
            ctx_light.frame(&mut target, &mut app);
        }
        save_png(&target, "clip_relay_settings_hotkey_light_conflict.png");
    } else {
        ctx_light.frame(&mut target, &mut app);
    }
}

#[test]
fn background_ide_push_preserves_curation_state_and_supports_one_click_jump() {
    use relay_core::ingest::TextIngestOutcome;
    use relay_core::ingest_pipe::IngestPipeRequest;

    let tmp = tempfile::tempdir().expect("tempdir");
    let db_path = tmp.path().join("cpui_ide_non_intrusive.db");
    let mut db = RelayDb::open_path(&db_path).expect("open db");
    let mut ra = ArchiveReassembler::default();
    let settings = db.load_settings();

    let existing_archive = match ingest_text(
        &mut db,
        &mut ra,
        "File: src/app.rs\n```rust\npub fn curating() {}\n```\n".to_string(),
        &settings,
    )
    .expect("ingest archive")
    {
        TextIngestOutcome::Stored(it) => *it,
        _ => panic!("expected stored archive"),
    };
    let existing_note = match ingest_text(
        &mut db,
        &mut ra,
        "Existing text note for multi-select".to_string(),
        &settings,
    )
    .expect("ingest note")
    {
        TextIngestOutcome::Stored(it) => *it,
        _ => panic!("expected stored note"),
    };

    let core = SharedCore::new(db_path, db, false);
    let mut app = ClipRelayApp::new(Arc::clone(&core), settings);

    // User is actively curating: selected archive, multi-selected checkboxes, filtered by Archive,
    // searching, with collapsed directory and tree filter active.
    app.selected_id = Some(existing_archive.id.clone());
    app.checked_ids.insert(existing_archive.id.clone());
    app.checked_ids.insert(existing_note.id.clone());
    app.filter_kind = FilterKind::Archive;
    app.search_query = "curating".to_string();
    app.collapsed_dirs.insert("src".to_string());
    app.tree_filter = "app".to_string();

    // Background IDE push arrives via handle_ingest_pipe_request
    let resp = handle_ingest_pipe_request(
        &core,
        IngestPipeRequest::IngestText {
            text: "fn from_vscode() -> i32 { 7 }".to_string(),
            title: Some("vscode_snippet.rs".to_string()),
            source: Some("VS Code".to_string()),
        },
        &app.tx,
        &app.shared_waker,
    );
    assert!(resp.ok);
    let pushed_id = resp.item_id.expect("pushed item_id");

    app.drain_events();

    // Background IDE push must preserve all active curation state and populate inline banner
    assert_eq!(app.selected_id.as_deref(), Some(existing_archive.id.as_str()));
    assert_eq!(app.checked_ids.len(), 2);
    assert!(app.checked_ids.contains(&existing_archive.id));
    assert!(app.checked_ids.contains(&existing_note.id));
    assert_eq!(app.filter_kind, FilterKind::Archive);
    assert_eq!(app.search_query, "curating");
    assert!(app.collapsed_dirs.contains("src"));
    assert_eq!(app.tree_filter, "app");
    let banner = app
        .ide_ingest_banner
        .as_ref()
        .expect("expected inline IDE ingest banner");
    assert_eq!(banner.item_id, pushed_id);
    assert_eq!(banner.title, "vscode_snippet.rs");
    assert_eq!(banner.source, "VS Code");

    // Clicking Jump to item selects the pushed item, resets incompatible filter/search,
    // requests scroll, and dismisses the banner.
    app.scroll_to_selected = false;
    app.jump_to_ide_ingest_item();
    assert_eq!(app.selected_id.as_deref(), Some(pushed_id.as_str()));
    assert_eq!(app.filter_kind, FilterKind::All);
    assert!(app.search_query.is_empty());
    assert!(app.scroll_to_selected);
    assert!(app.ide_ingest_banner.is_none());

    // Foreground paste snapshot still selects the new item, clears checked_ids, and resets filters
    app.checked_ids.insert(existing_note.id.clone());
    app.filter_kind = FilterKind::Image;
    app.search_query = "other".to_string();
    app.apply_snapshot(SnapshotPayload {
        items: app.items.clone(),
        stats: app.stats.clone(),
        select_id: Some(existing_note.id.clone()),
        background_ingest: None,
        status: Some("已从剪贴板入库".to_string()),
        is_error: false,
        toast: true,
    });
    assert_eq!(app.selected_id.as_deref(), Some(existing_note.id.as_str()));
    assert!(app.checked_ids.is_empty());
    assert_eq!(app.filter_kind, FilterKind::All);
    assert!(app.search_query.is_empty());
}

#[test]
fn background_ide_push_on_empty_list_selects_new_item() {
    use relay_core::ingest_pipe::IngestPipeRequest;

    let tmp = tempfile::tempdir().expect("tempdir");
    let db_path = tmp.path().join("cpui_ide_empty_list.db");
    let db = RelayDb::open_path(&db_path).expect("open db");
    let settings = db.load_settings();
    let core = SharedCore::new(db_path, db, false);
    let mut app = ClipRelayApp::new(Arc::clone(&core), settings);
    assert!(app.items.is_empty());
    assert!(app.selected_id.is_none());

    let resp = handle_ingest_pipe_request(
        &core,
        IngestPipeRequest::IngestText {
            text: "first ide item".to_string(),
            title: Some("first.rs".to_string()),
            source: Some("JetBrains".to_string()),
        },
        &app.tx,
        &app.shared_waker,
    );
    assert!(resp.ok);
    let pushed_id = resp.item_id.expect("pushed id");

    app.drain_events();
    assert_eq!(app.selected_id.as_deref(), Some(pushed_id.as_str()));
    assert!(app.ide_ingest_banner.is_some());
}

#[test]
fn offscreen_renders_ide_ingest_banner_and_settings_pipe_diagnostics_in_light_and_dark() {
    use relay_core::ingest::TextIngestOutcome;

    let tmp = tempfile::tempdir().expect("tempdir");
    let db_path = tmp.path().join("cpui_ide_ui_render.db");
    let mut db = RelayDb::open_path(&db_path).expect("open db");
    let mut ra = ArchiveReassembler::default();
    let settings = db.load_settings();

    let item = match ingest_text(
        &mut db,
        &mut ra,
        "File: src/lib.rs\n```rust\npub fn demo() {}\n```\n".to_string(),
        &settings,
    )
    .expect("ingest")
    {
        TextIngestOutcome::Stored(it) => *it,
        _ => panic!("expected stored"),
    };

    let core = SharedCore::new(db_path, db, false);
    let mut app = ClipRelayApp::new(core, settings);
    app.ide_ingest_banner = Some(BackgroundIngestNotice {
        item_id: item.id.clone(),
        title: item.title.clone(),
        source: "VS Code".to_string(),
        summary: "已接收 VS Code 直推".to_string(),
    });

    let states = [
        IngestPipeStatus {
            state: IngestPipeState::Listening,
            pipe_name: r"\\.\pipe\ClipRelay_Ingest_v1_S-1-5-21-1-2-3-1001".to_string(),
            endpoint_path: tmp.path().join("ingest-endpoint.json"),
            endpoint_state: EndpointPublishState::Published,
            last_error: None,
        },
        IngestPipeStatus {
            state: IngestPipeState::Degraded,
            pipe_name: r"\\.\pipe\ClipRelay_Ingest_v1_S-1-5-21-1-2-3-1001".to_string(),
            endpoint_path: tmp.path().join("ingest-endpoint.json"),
            endpoint_state: EndpointPublishState::Failed,
            last_error: Some("管道已监听，但写入发现文件失败".to_string()),
        },
        IngestPipeStatus {
            state: IngestPipeState::Failed,
            pipe_name: r"\\.\pipe\ClipRelay_Ingest_v1_S-1-5-21-1-2-3-1001".to_string(),
            endpoint_path: tmp.path().join("ingest-endpoint.json"),
            endpoint_state: EndpointPublishState::NotPublished,
            last_error: Some("命名管道创建被拒绝，请关闭重复实例后点击「重启管道」".to_string()),
        },
        IngestPipeStatus::unsupported(
            r"\\.\pipe\ClipRelay_Ingest_v1".to_string(),
            tmp.path().join("ingest-endpoint.json"),
        ),
    ];

    let dump_dir = std::env::var("CLIP_RELAY_DUMP_SCREENSHOTS").ok();
    let save_snap = |target: &Offscreen, name: &str| {
        if let Some(dir) = &dump_dir {
            let snap = target.snapshot();
            let mut rgba = Vec::with_capacity(snap.pixels.len() * 4);
            for &p in &snap.pixels {
                rgba.push(((p >> 16) & 0xff) as u8);
                rgba.push(((p >> 8) & 0xff) as u8);
                rgba.push((p & 0xff) as u8);
                rgba.push(255);
            }
            let png = relay_core::ingest::encode_rgba_to_png(
                snap.width as usize,
                snap.height as usize,
                rgba,
            )
            .expect("encode png");
            let out = std::path::Path::new(dir).join(name);
            std::fs::write(out, png).expect("write screenshot");
        }
    };

    let mut target = Offscreen::new(1060.0, 740.0, 1.0).expect("offscreen");
    for (theme_name, theme) in [("light", zinc_light()), ("dark", zinc_dark())] {
        let mut ctx = Context::new(theme);
        let mut now = Instant::now();
        ctx.input.time = Some(now);
        // Render main window with inline IDE ingest banner visible
        app.open_settings_requested = false;
        ctx.frame(&mut target, &mut app);
        save_snap(&target, &format!("ide_banner_{theme_name}.png"));

        // Render Settings dialog with IDE diagnostics card + expanded Advanced details
        app.open_settings_requested = true;
        app.settings_show_advanced = true;
        for (idx, st) in states.iter().enumerate() {
            app.ingest_pipe_status_override = Some(st.clone());
            now += Duration::from_millis(500);
            ctx.input.time = Some(now);
            ctx.frame(&mut target, &mut app);
            now += Duration::from_millis(500);
            ctx.input.time = Some(now);
            ctx.frame(&mut target, &mut app);
            if idx == 0 || idx == 2 {
                let state_name = if idx == 0 { "listening" } else { "failed" };
                save_snap(
                    &target,
                    &format!("settings_ide_pipe_{state_name}_{theme_name}.png"),
                );
            }
        }
        // Also verify rendering while async restart is in progress
        app.ingest_pipe_status_override = None;
        app.ingest_pipe_restarting = true;
        now += Duration::from_millis(500);
        ctx.input.time = Some(now);
        ctx.frame(&mut target, &mut app);
        app.ingest_pipe_restarting = false;

        // Verify opaque hover contrast for both .bg(t.muted) card secondary buttons and
        // .bg(sem.emerald_bg) banner dismiss button in both light and dark themes.
        let sem = SemanticPalette::for_theme(&theme);
        assert!(sem.btn_hover_bg.a >= 0.99 && sem.btn_hover_border.a >= 0.99);
        assert!(sem.emerald_hover.a >= 0.99 && sem.emerald_hover_border.a >= 0.99);
        assert!(
            color_dist(sem.btn_hover_bg, theme.muted) >= 0.05
                && color_dist(sem.btn_hover_border, theme.muted) >= 0.15,
            "{theme_name} IDE diagnostics card secondary button hover must stay distinct from t.muted"
        );
        assert!(
            color_dist(sem.emerald_hover, sem.emerald_bg) >= 0.06
                && color_dist(sem.emerald_hover_border, sem.emerald_bg) >= 0.15,
            "{theme_name} IDE banner dismiss button hover must stay distinct from emerald_bg"
        );
    }

    // Static guard: IDE banner & diagnostics card secondary buttons must use explicit opaque
    // hover helpers instead of default `.ghost().small()` / `.outline().small()`.
    let settings_src = include_str!("ui/settings_dialog.rs");
    let ide_card_src = extract_fn_source(settings_src, "fn render_settings_ide_pipe_section(")
        .expect("render_settings_ide_pipe_section present");
    assert!(
        !ide_card_src.contains(".outline().small()"),
        "IDE diagnostics card inside .bg(t.muted) must not use default .outline().small()"
    );
    let overlays_src = include_str!("ui/overlays.rs");
    let banner_start = overlays_src
        .find("fn render_ide_ingest_banner(")
        .expect("render_ide_ingest_banner present");
    let banner_end = overlays_src[banner_start..]
        .find("fn render_pending_delete_bar(")
        .expect("render_pending_delete_bar present");
    let banner_src = &overlays_src[banner_start..banner_start + banner_end];
    assert!(
        !banner_src.contains(".ghost().small()"),
        "render_ide_ingest_banner inside .bg(sem.emerald_bg) must not use default .ghost().small()"
    );
}

#[test]
fn async_restart_ingest_pipe_guards_duplicate_clicks_and_emits_settled_toasts() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_path = tmp.path().join("cpui_async_restart_pipe.db");
    let db = RelayDb::open_path(&db_path).expect("open db");
    let settings = db.load_settings();
    let core = SharedCore::new(db_path, db, false);
    let mut app = ClipRelayApp::new(core, settings);

    // 1. Verify restart_ingest_pipe_toast never emits false success for Degraded/Failed/Unsupported
    let pipe_name = r"\\.\pipe\ClipRelay_Ingest_v1_S-1-5-21-1-2-3-1001".to_string();
    let ep = tmp.path().join("ingest-endpoint.json");

    let (msg, is_err) = restart_ingest_pipe_toast(&IngestPipeStatus {
        state: IngestPipeState::Listening,
        pipe_name: pipe_name.clone(),
        endpoint_path: ep.clone(),
        endpoint_state: EndpointPublishState::Published,
        last_error: None,
    });
    assert!(!is_err);
    assert!(msg.contains("已重启"));

    let (msg, is_err) = restart_ingest_pipe_toast(&IngestPipeStatus {
        state: IngestPipeState::Degraded,
        pipe_name: pipe_name.clone(),
        endpoint_path: ep.clone(),
        endpoint_state: EndpointPublishState::Failed,
        last_error: Some("写入发现文件失败".to_string()),
    });
    assert!(is_err, "Degraded restart must emit error/warning toast, never false green success");
    assert!(msg.contains("写入发现文件失败"));

    let (msg, is_err) = restart_ingest_pipe_toast(&IngestPipeStatus {
        state: IngestPipeState::Failed,
        pipe_name: pipe_name.clone(),
        endpoint_path: ep.clone(),
        endpoint_state: EndpointPublishState::NotPublished,
        last_error: Some("命名管道创建被拒绝".to_string()),
    });
    assert!(is_err);
    assert!(msg.contains("命名管道创建被拒绝"));

    let (_, is_err) = restart_ingest_pipe_toast(&IngestPipeStatus::unsupported(pipe_name, ep));
    assert!(is_err);

    // 2. Verify async restart runs off UI thread with isolated test pipe config (never touching
    // host production pipe or %APPDATA% endpoint file), guards duplicate calls, and settles cleanly
    let expected_test_pipe = app
        .ingest_pipe_test_name_override
        .clone()
        .expect("tests must default to an isolated random pipe name");
    assert!(
        expected_test_pipe.contains("ClipRelay_Test_Cpui_"),
        "test pipe name must be isolated from production pipe"
    );
    assert!(
        !app.ingest_pipe_test_publish_endpoint,
        "tests must disable publishing to %APPDATA% ingest-endpoint.json"
    );
    app.start_ingest_pipe();
    assert_eq!(app.current_ingest_pipe_status().pipe_name, expected_test_pipe);
    assert_ne!(
        app.current_ingest_pipe_status().endpoint_state,
        EndpointPublishState::Published
    );
    app.restart_ingest_pipe();
    assert!(app.ingest_pipe_restarting);
    assert!(app.ingest_pipe_restart_thread.is_some());
    assert_eq!(app.current_ingest_pipe_status().state, IngestPipeState::Starting);
    assert_eq!(app.current_ingest_pipe_status().pipe_name, expected_test_pipe);
    assert!(
        app.pending_toasts.is_empty(),
        "restart_ingest_pipe must not emit a premature toast before background thread settles"
    );

    // Duplicate click while restarting is ignored
    app.restart_ingest_pipe();
    assert!(app.ingest_pipe_restarting);

    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline && app.ingest_pipe_restarting {
        app.drain_events();
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(!app.ingest_pipe_restarting, "async restart must complete and clear flag");
    assert!(
        app.ingest_pipe_restart_thread.is_none(),
        "completed restart thread handle must be joined and cleared"
    );
    assert!(app.ingest_pipe.is_some());
    assert_eq!(app.current_ingest_pipe_status().pipe_name, expected_test_pipe);
    assert_ne!(
        app.current_ingest_pipe_status().endpoint_state,
        EndpointPublishState::Published
    );
    assert_eq!(app.pending_toasts.len(), 1);
    #[cfg(not(windows))]
    assert!(
        app.pending_toasts[0].is_error,
        "non-Windows settled restart must report Unsupported error toast"
    );
    #[cfg(windows)]
    assert!(
        !app.pending_toasts[0].is_error
            || app.current_ingest_pipe_status().state != IngestPipeState::Listening
    );
}

#[test]
fn clean_shutdown_marks_shutting_down_joins_restart_thread_and_drops_residual_events() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_path = tmp.path().join("cpui_shutdown_pipe_race.db");
    let db = RelayDb::open_path(&db_path).expect("open db");
    let settings = db.load_settings();
    let core = SharedCore::new(db_path, db, false);
    let mut app = ClipRelayApp::new(Arc::clone(&core), settings);

    // 1. Trigger an async restart and immediately invoke the shutdown cleanup path
    app.start_ingest_pipe();
    app.restart_ingest_pipe();
    assert!(app.ingest_pipe_restarting);
    assert!(app.ingest_pipe_restart_thread.is_some());

    app.stop_ingest_pipe_for_shutdown();

    assert!(
        core.shutting_down.load(Ordering::SeqCst),
        "shutdown must mark core.shutting_down immediately"
    );
    assert!(
        app.ingest_pipe.is_none(),
        "shutdown must drop active ingest pipe"
    );
    assert!(
        app.ingest_pipe_restart_thread.is_none(),
        "shutdown must join and clear the async restart thread before releasing single_instance"
    );
    assert!(!app.ingest_pipe_restarting);
    assert!(
        app.rx.try_recv().is_err(),
        "shutdown must drain residual IngestPipeRestarted events so no server lingers in channel"
    );

    // 2. Subsequent start/restart calls after shutting_down must be no-ops
    app.start_ingest_pipe();
    app.restart_ingest_pipe();
    assert!(app.ingest_pipe.is_none());
    assert!(app.ingest_pipe_restart_thread.is_none());
    assert!(!app.ingest_pipe_restarting);
}

#[test]
fn renders_plain_text_override_banner_and_combo_batch_redaction_offscreen() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_path = tmp.path().join("cpui_override_combo_ui.db");
    let mut db = RelayDb::open_path(&db_path).expect("open db");
    let mut ra = ArchiveReassembler::default();
    let settings = db.load_settings();

    let aws_key_1 = ["AKIA", "9X8Y7Z6W5V4U3T2S"].concat();
    let aws_key_2 = ["AKIA", "1A2B3C4D5E6F7G8H"].concat();
    let secret_1 = match relay_core::ingest::ingest_text(
        &mut db,
        &mut ra,
        format!("export AWS_ACCESS_KEY_ID={aws_key_1}\n# sample doc token\n"),
        &settings,
    )
    .expect("ingest secret 1")
    {
        relay_core::ingest::TextIngestOutcome::Stored(it) => *it,
        _ => panic!("expected stored"),
    };
    let secret_2 = match relay_core::ingest::ingest_text(
        &mut db,
        &mut ra,
        format!("BACKUP_KEY={aws_key_2}\n"),
        &settings,
    )
    .expect("ingest secret 2")
    {
        relay_core::ingest::TextIngestOutcome::Stored(it) => *it,
        _ => panic!("expected stored"),
    };
    let clean = match relay_core::ingest::ingest_text(
        &mut db,
        &mut ra,
        "Regular architecture notes\n".to_string(),
        &settings,
    )
    .expect("ingest clean")
    {
        relay_core::ingest::TextIngestOutcome::Stored(it) => *it,
        _ => panic!("expected stored"),
    };

    let core = SharedCore::new(db_path, db, false);
    let mut app = ClipRelayApp::new(Arc::clone(&core), settings);
    app.selected_id = Some(secret_1.id.clone());
    app.detail_cache.insert(
        secret_1.id.clone(),
        Arc::new(ItemDetail {
            manifest: secret_1.manifest.clone(),
            unchecked_paths: secret_1.unchecked_paths.clone(),
        }),
    );
    app.active_preview = Some(PreviewLoaded {
        seq: app.preview_seq,
        item_id: secret_1.id.clone(),
        entry_path: "text".to_string(),
        is_image: false,
        text: format!("export AWS_ACCESS_KEY_ID={aws_key_1}\n# sample doc token\n"),
        line_count: 2,
        bitmap: None,
        image_dims: None,
        lang: "txt".to_string(),
        truncated: false,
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

    let mut target = Offscreen::new(1060.0, 680.0, 1.0).expect("offscreen");
    let mut ctx = Context::new(zinc_light());

    // 1. Single plain-text blocked state (shows 一键脱敏 + 允许原样导出)
    ctx.frame(&mut target, &mut app);
    if dump {
        save_png(&target, "cpui_single_blocked_light.png");
    }

    // 2. Single plain-text active override state (shows amber banner + 一键脱敏 + 恢复拦截)
    core.set_plain_text_overridden(&secret_1.id, true);
    ctx.frame(&mut target, &mut app);
    if dump {
        save_png(&target, "cpui_single_overridden_light.png");
    }

    // 3. Combo view with 2 blocked plain-text items + 1 clean note
    core.set_plain_text_overridden(&secret_1.id, false);
    app.checked_ids.insert(secret_1.id.clone());
    app.checked_ids.insert(secret_2.id.clone());
    app.checked_ids.insert(clean.id.clone());
    ctx.frame(&mut target, &mut app);
    if dump {
        save_png(&target, "cpui_combo_blocked_light.png");
    }
    let mut ctx_dark = Context::new(zinc_dark());
    ctx_dark.frame(&mut target, &mut app);
    if dump {
        save_png(&target, "cpui_combo_blocked_dark.png");
    }
}

#[test]
fn keyboard_list_navigation_multiselect_delete_and_search_non_interference() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_path = tmp.path().join("cpui_keyboard.db");
    let mut db = RelayDb::open_path(&db_path).expect("open db");
    let mut ra = ArchiveReassembler::default();
    let settings = RelaySettings::default();

    let item_a = match ingest_text(&mut db, &mut ra, "alpha text note".to_string(), &settings)
        .expect("ingest a")
    {
        relay_core::ingest::TextIngestOutcome::Stored(it) => *it,
        _ => panic!("expected stored"),
    };
    std::thread::sleep(Duration::from_millis(5));
    let item_b = match ingest_text(&mut db, &mut ra, "beta text note".to_string(), &settings)
        .expect("ingest b")
    {
        relay_core::ingest::TextIngestOutcome::Stored(it) => *it,
        _ => panic!("expected stored"),
    };
    std::thread::sleep(Duration::from_millis(5));
    let item_c = match ingest_text(&mut db, &mut ra, "gamma text note".to_string(), &settings)
        .expect("ingest c")
    {
        relay_core::ingest::TextIngestOutcome::Stored(it) => *it,
        _ => panic!("expected stored"),
    };
    // Pin item_a so it sorts first and lets us test pinned Delete protection
    db.set_pinned(&item_a.id, true).expect("pin a");

    let core = SharedCore::new(db_path.clone(), db, false);
    let mut app = ClipRelayApp::new(core, settings);
    app.test_export_log = Some(Vec::new());
    assert_eq!(app.items.len(), 3);
    let id0 = app.items[0].id.clone(); // pinned item_a
    let id1 = app.items[1].id.clone(); // item_c (newest unpinned)
    let id2 = app.items[2].id.clone(); // item_b (oldest unpinned)
    assert_eq!(id0, item_a.id);
    assert_eq!(id1, item_c.id);
    assert_eq!(id2, item_b.id);

    let mut target = Offscreen::new(1060.0, 680.0, 1.0).expect("offscreen");
    let mut ctx = Context::new(zinc_light());
    ctx.frame(&mut target, &mut app);
    assert_eq!(app.selected_id.as_deref(), Some(id0.as_str()));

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

    // Delete on pinned item_a preserves pinned protection
    ctx.input.push_key(Key::Home);
    ctx.frame(&mut target, &mut app);
    assert_eq!(app.selected_id.as_deref(), Some(id0.as_str()));
    ctx.input.push_key(Key::Delete);
    ctx.frame(&mut target, &mut app);
    assert!(app.pending_delete.is_none());
    assert!(app.status_is_error);
    assert!(app.status_text.contains("已置顶条目受保护"));

    // Delete on unpinned item schedules soft delete
    ctx.input.push_key(Key::Down);
    ctx.frame(&mut target, &mut app);
    assert_eq!(app.selected_id.as_deref(), Some(id1.as_str()));
    ctx.input.push_key(Key::Delete);
    ctx.frame(&mut target, &mut app);
    assert_eq!(
        app.pending_delete.as_ref().map(|(id, _)| id.as_str()),
        Some(id1.as_str())
    );
    app.undo_pending_delete();
    app.select_item(id1.clone());

    // Enter triggers export when unfocused (verified via side-effect-free test export log)
    app.drain_events();
    app.status_text.clear();
    ctx.input.push_key(Key::Enter);
    ctx.frame(&mut target, &mut app);
    assert_eq!(
        app.test_export_log.as_deref(),
        Some([vec![id1.clone()]].as_slice()),
        "Enter unfocused must export selected item without touching OS clipboard"
    );

    // Focus search input via Ctrl+F: Up/Down and Enter work; Home/End/Space/Delete do not interfere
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

    ctx.input.push_key(Key::Delete);
    ctx.frame(&mut target, &mut app);
    assert!(app.pending_delete.is_none(), "Delete in search input must not delete list item");

    // Enter while search input is focused with a newly edited query before debounce completes:
    // stale search_match_ids from an earlier query must be cleared so Enter never exports stale results.
    app.drain_events();
    app.search_match_ids = Some([id0.clone()].into_iter().collect());
    app.search_query = "beta".to_string();
    app.status_text.clear();
    ctx.input.push_key(Key::Enter);
    ctx.frame(&mut target, &mut app);
    assert_eq!(app.selected_id.as_deref(), Some(id2.as_str()));
    assert_eq!(
        app.test_export_log.as_deref(),
        Some([vec![id1.clone()], vec![id2.clone()]].as_slice()),
        "Enter in search input must export newly matched item, not stale debounced match"
    );

    // Empty filtered list safely no-ops on navigation, Space, Delete, Enter (even with stale search_match_ids)
    app.search_match_ids = Some([id0.clone()].into_iter().collect());
    app.search_query = "___no_matching_item___".to_string();
    let mut ctx_empty = Context::new(zinc_light());
    ctx_empty.frame(&mut target, &mut app);
    app.drain_events();
    app.status_text.clear();
    for key in [Key::Down, Key::Up, Key::Home, Key::End, Key::Space, Key::Delete, Key::Enter] {
        ctx_empty.input.push_key(key);
        ctx_empty.frame(&mut target, &mut app);
    }
    assert!(app.checked_ids.is_empty());
    assert!(app.pending_delete.is_none());
    assert_eq!(
        app.test_export_log.as_ref().map(Vec::len),
        Some(2),
        "Empty filtered list must not trigger export"
    );

    // Open settings dialog blocks list shortcuts
    app.search_query.clear();
    app.selected_id = Some(id0.clone());
    app.open_settings_requested = true;
    let mut ctx_modal = Context::new(zinc_light());
    ctx_modal.frame(&mut target, &mut app);
    ctx_modal.input.push_key(Key::Down);
    ctx_modal.frame(&mut target, &mut app);
    assert_eq!(app.selected_id.as_deref(), Some(id0.as_str()));
}

#[test]
fn hotkey_recording_and_exit_frame_block_list_navigation_delete_export_and_shortcuts() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_path = tmp.path().join("cpui_hotkey_nav_guard.db");
    let mut db = RelayDb::open_path(&db_path).expect("open db");
    let mut ra = ArchiveReassembler::default();
    let settings = RelaySettings::default();

    let _ = ingest_text(&mut db, &mut ra, "first relay note".to_string(), &settings)
        .expect("ingest 1");
    std::thread::sleep(Duration::from_millis(5));
    let _ = ingest_text(&mut db, &mut ra, "second relay note".to_string(), &settings)
        .expect("ingest 2");

    let core = SharedCore::new(db_path, db, false);
    let mut app = ClipRelayApp::new(core, settings);
    app.test_export_log = Some(Vec::new());
    assert_eq!(app.items.len(), 2);
    let id0 = app.items[0].id.clone();
    let id1 = app.items[1].id.clone();
    app.selected_id = Some(id0.clone());

    let mut target = Offscreen::new(1060.0, 680.0, 1.0).expect("offscreen");
    let mut ctx = Context::new(zinc_light());
    ctx.frame(&mut target, &mut app);

    // 1. Same-frame exit from hotkey recording (dialog closed while hotkey_recording was true)
    // must still block Up/Down/Space/Enter/Delete/Ctrl+F on that frame via hotkey_recording_this_frame.
    for key in [Key::Down, Key::Up, Key::Space, Key::Enter, Key::Delete] {
        app.set_hotkey_recording(true);
        ctx.input.push_key(key);
        ctx.frame(&mut target, &mut app);
        assert!(!app.hotkey_recording, "closed settings dialog must reset hotkey_recording");
        assert_eq!(app.selected_id.as_deref(), Some(id0.as_str()));
        assert!(app.checked_ids.is_empty());
        assert!(app.pending_delete.is_none());
        assert!(app.test_export_log.as_ref().unwrap().is_empty());
        assert!(!app.focus_search_requested);
    }
    for shortcut in [
        Shortcut::command('f'),
        Shortcut::command(Key::Enter),
        Shortcut::command('m').shift(),
    ] {
        app.set_hotkey_recording(true);
        ctx.input.push_shortcut(shortcut);
        ctx.frame(&mut target, &mut app);
        assert!(!app.hotkey_recording);
        assert_eq!(app.selected_id.as_deref(), Some(id0.as_str()));
        assert!(app.checked_ids.is_empty());
        assert!(app.pending_delete.is_none());
        assert!(app.test_export_log.as_ref().unwrap().is_empty());
        assert!(!app.focus_search_requested);
    }

    // 2. While Settings dialog is open and recording, keys & shortcuts also never bleed through.
    app.open_settings_requested = true;
    ctx.frame(&mut target, &mut app);
    app.set_hotkey_recording(true);
    for key in [Key::Down, Key::Up, Key::Space, Key::Enter, Key::Delete] {
        ctx.input.push_key(key);
        ctx.frame(&mut target, &mut app);
        assert!(app.hotkey_recording);
        assert_eq!(app.selected_id.as_deref(), Some(id0.as_str()));
        assert!(app.checked_ids.is_empty());
        assert!(app.pending_delete.is_none());
        assert!(app.test_export_log.as_ref().unwrap().is_empty());
        assert!(!app.focus_search_requested);
    }

    // 3. After closing dialog on a normal frame, list navigation works normally.
    let mut ctx_normal = Context::new(zinc_light());
    ctx_normal.frame(&mut target, &mut app);
    assert!(!app.hotkey_recording);
    ctx_normal.input.push_key(Key::Down);
    ctx_normal.frame(&mut target, &mut app);
    assert_eq!(app.selected_id.as_deref(), Some(id1.as_str()));
}

#[test]
fn detail_load_failure_clears_loading_id_and_escape_respects_focused_input() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_path = tmp.path().join("cpui_detail_fail_and_esc.db");
    let mut db = RelayDb::open_path(&db_path).expect("open db");
    let mut ra = ArchiveReassembler::default();
    let settings = db.load_settings();
    let item = match ingest_text(&mut db, &mut ra, "sample text".to_string(), &settings)
        .expect("ingest")
    {
        relay_core::ingest::TextIngestOutcome::Stored(it) => *it,
        _ => panic!("expected stored"),
    };
    let core = SharedCore::new(db_path, db, false);
    let mut app = ClipRelayApp::new(core, settings);

    // 1. ItemDetailFailed clears detail_loading_id so inspector never gets stuck
    app.detail_seq = 7;
    app.detail_loading_id = Some(item.id.clone());
    let _ = app.tx.send(AppEvent::ItemDetailFailed {
        seq: 7,
        item_id: item.id.clone(),
        error: "mock busy".to_string(),
    });
    app.drain_events();
    assert!(app.detail_loading_id.is_none());
    assert!(app.status_is_error);

    // 2. Escape while search input is focused must NOT clear multi-select checked_ids
    app.checked_ids.insert(item.id.clone());
    let mut target = Offscreen::new(1060.0, 680.0, 1.0).expect("offscreen");
    let mut ctx = Context::new(zinc_light());
    ctx.frame(&mut target, &mut app);
    ctx.input.push_shortcut(Shortcut::command('f'));
    ctx.frame(&mut target, &mut app);
    ctx.frame(&mut target, &mut app);
    ctx.input.push_key(Key::Escape);
    ctx.frame(&mut target, &mut app);
    assert!(
        app.checked_ids.contains(&item.id),
        "Escape inside focused search input must not clear checked_ids on blur frame"
    );
    // Pressing Escape again once focus has left the input clears checked_ids
    ctx.input.push_key(Key::Escape);
    ctx.frame(&mut target, &mut app);
    assert!(
        app.checked_ids.is_empty(),
        "Escape after search input blurs must clear checked_ids"
    );

    // 3. No translucent hover backgrounds remain in production UI code
    for (name, src) in collect_production_rust_sources() {
        assert!(
            !src.contains("t.accent_foreground.alpha(0.16)"),
            "{name} must not use translucent accent_foreground hover background"
        );
        assert!(
            !src.contains("t.border.alpha(0.35)"),
            "{name} must not use translucent border hover background"
        );
    }
}

#[test]
fn static_guard_scanner_covers_all_production_modules_and_strips_cfg_test() {
    let sources = collect_production_rust_sources();
    let names: HashSet<&str> = sources.iter().map(|(name, _)| name.as_str()).collect();
    for expected in [
        "main.rs",
        "actions.rs",
        "events.rs",
        "filter.rs",
        "platform.rs",
        "ui/mod.rs",
        "ui/title_bar.rs",
        "ui/sidebar.rs",
        "ui/inspector.rs",
        "ui/settings_dialog.rs",
        "ui/overlays.rs",
    ] {
        assert!(
            names.contains(expected),
            "production source scanner must include {expected}"
        );
    }
    assert!(
        !names.contains("tests.rs"),
        "production source scanner must skip tests.rs"
    );

    // Ensure main.rs production body after earlier #[cfg(test)] fields/imports is preserved
    let main_src = sources
        .iter()
        .find(|(name, _)| name == "main.rs")
        .map(|(_, src)| src.as_str())
        .expect("main.rs present");
    assert!(
        main_src.contains("fn main()"),
        "stripping inline #[cfg(test)] must preserve production code in main.rs"
    );

    // Ensure inline #[cfg(test)] mod tests { ... } blocks are stripped while production code remains
    let sample = r#"
#[cfg(test)]
mod tests;

fn prod_before() { let _ = "keep_before"; }

#[cfg(test)]
mod tests {
    fn test_only() {
        let _ = ".popups_outside(true)";
        let _ = "brace } inside string";
    }
}

fn prod_after() { let _ = "keep_after"; }
"#;
    let stripped = strip_inline_cfg_test(sample);
    assert!(stripped.contains("keep_before"));
    assert!(stripped.contains("keep_after"));
    assert!(!stripped.contains(".popups_outside(true)"));
}

#[test]
fn archive_tree_stats_matches_multipass_reference_and_caches_across_hits() {
    let make_entry = |path: &str,
                      tokens: usize,
                      is_sensitive: bool,
                      secret_match_count: usize| {
        ArchiveEntryMeta {
            path: path.to_string(),
            size: 128,
            estimated_tokens: tokens,
            mime: "text/plain".to_string(),
            language: "rs".to_string(),
            is_binary: false,
            is_media: false,
            is_sensitive,
            secret_match_count,
            secret_rules: if secret_match_count > 0 {
                vec!["AWS_ACCESS_KEY".to_string()]
            } else {
                Vec::new()
            },
        }
    };

    // 1. Empty manifest parity
    assert_eq!(
        compute_archive_tree_stats(&[], &[]),
        ArchiveTreeStats::default()
    );

    // 2. Non-empty manifest parity with sensitive files, secret matches, unchecked paths, and saturating_add
    let manifest = vec![
        make_entry("src/main.rs", 120, false, 0),
        make_entry("src/secrets.env", 45, true, 3),
        make_entry("src/config.toml", usize::MAX - 10, true, 2),
        make_entry("README.md", 80, false, 0),
    ];
    let unchecked = vec!["src/secrets.env".to_string(), "README.md".to_string()];

    let unchecked_set: HashSet<&str> = unchecked.iter().map(String::as_str).collect();
    let expected = ArchiveTreeStats {
        total_files: manifest.len(),
        selected_files: manifest
            .iter()
            .filter(|m| !unchecked_set.contains(m.path.as_str()))
            .count(),
        total_tokens: manifest
            .iter()
            .fold(0usize, |acc, m| acc.saturating_add(m.estimated_tokens)),
        selected_tokens: manifest
            .iter()
            .filter(|m| !unchecked_set.contains(m.path.as_str()))
            .fold(0usize, |acc, m| acc.saturating_add(m.estimated_tokens)),
        sensitive_count: manifest.iter().filter(|m| m.is_sensitive).count(),
        secret_match_total: manifest.iter().map(|m| m.secret_match_count).sum(),
    };
    assert_eq!(compute_archive_tree_stats(&manifest, &unchecked), expected);

    // 3. Cache hit / miss / invalidation / rollback / clear in ClipRelayApp::ensure_tree_cache
    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = dir.path().join("relay.db");
    let db = RelayDb::open_path(&db_path).expect("open db");
    let settings = db.load_settings();
    let core = SharedCore::new(db_path, db, false);
    let mut app = ClipRelayApp::new(Arc::clone(&core), settings);

    let item_id = "archive-stats-test".to_string();
    app.selected_id = Some(item_id.clone());
    app.detail_cache.insert(
        item_id.clone(),
        Arc::new(ItemDetail {
            manifest: manifest.clone(),
            unchecked_paths: unchecked.clone(),
        }),
    );

    app.ensure_tree_cache();
    assert_eq!(app.tree_cache_rebuilds, 1);
    assert_eq!(app.cached_tree_stats, expected);

    // Repeated cache hit must not recompute stats or tree rows
    app.ensure_tree_cache();
    app.ensure_tree_cache();
    assert_eq!(
        app.tree_cache_rebuilds, 1,
        "steady-state cache hit must not rebuild tree cache or stats"
    );
    assert_eq!(app.cached_tree_stats, expected);

    // Mutating unchecked paths via update_unchecked increments tree_version and stays copy-free
    assert_eq!(
        Arc::strong_count(app.detail_cache.get(&item_id).unwrap()),
        1
    );
    let ptr_before = Arc::as_ptr(app.detail_cache.get(&item_id).unwrap());
    app.update_unchecked(&item_id, Vec::new());
    let ptr_after = Arc::as_ptr(app.detail_cache.get(&item_id).unwrap());
    assert_eq!(
        ptr_before, ptr_after,
        "Arc::make_mut in update_unchecked must mutate in place when strong_count == 1"
    );

    app.ensure_tree_cache();
    assert_eq!(app.tree_cache_rebuilds, 2);
    assert_eq!(app.cached_tree_stats.selected_files, 4);
    assert_eq!(app.cached_tree_stats.selected_tokens, usize::MAX);

    // RollbackUnchecked restores unchecked_paths and invalidates cached stats
    let rollback_seq = *app.unchecked_mutation_seq.get(&item_id).unwrap();
    let _ = app.tx.send(AppEvent::RollbackUnchecked {
        item_id: item_id.clone(),
        unchecked: unchecked.clone(),
        seq: rollback_seq,
        error: "simulated persist error".to_string(),
    });
    app.drain_events();
    app.ensure_tree_cache();
    assert_eq!(app.tree_cache_rebuilds, 3);
    assert_eq!(app.cached_tree_stats, expected);

    // Manual tree_version increment triggers a single recompute
    app.tree_version = app.tree_version.wrapping_add(1);
    app.ensure_tree_cache();
    assert_eq!(app.tree_cache_rebuilds, 4);
    app.ensure_tree_cache();
    assert_eq!(app.tree_cache_rebuilds, 4);

    // Clearing selection resets cached_tree_stats and cached_tree_rows
    app.selected_id = None;
    app.ensure_tree_cache();
    assert_eq!(app.cached_tree_stats, ArchiveTreeStats::default());
    assert!(app.cached_tree_rows.is_empty());

    // Re-selecting the same item recomputes cleanly (no stale tree_cache_sig)
    app.selected_id = Some(item_id);
    app.ensure_tree_cache();
    assert_eq!(app.tree_cache_rebuilds, 5);
    assert_eq!(app.cached_tree_stats, expected);
}

#[test]
fn tags_and_f2_inline_edit_workflow_and_input_focus_guards() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_path = tmp.path().join("cpui_tags_and_f2.db");
    let mut db = RelayDb::open_path(&db_path).expect("open db");
    let mut ra = ArchiveReassembler::default();
    let settings = db.load_settings();

    let item1 = match ingest_text(
        &mut db,
        &mut ra,
        "SELECT * FROM deployments WHERE env = 'prod';".to_string(),
        &settings,
    )
    .expect("ingest 1")
    {
        relay_core::ingest::TextIngestOutcome::Stored(it) => *it,
        _ => panic!("expected stored"),
    };
    std::thread::sleep(Duration::from_millis(5));
    let item2 = match ingest_text(
        &mut db,
        &mut ra,
        "Summarize release notes for sprint 42".to_string(),
        &settings,
    )
    .expect("ingest 2")
    {
        relay_core::ingest::TextIngestOutcome::Stored(it) => *it,
        _ => panic!("expected stored"),
    };

    db.rename_item(&item1.id, "Prod SQL Query").expect("rename 1");
    db.rename_item(&item2.id, "Release Notes Prompt").expect("rename 2");
    db.set_item_tags(&item1.id, &["SQL".into(), "backend".into()])
        .expect("tags 1");
    db.set_item_tags(&item2.id, &["prompt".into(), "backend".into()])
        .expect("tags 2");

    let core = SharedCore::new(db_path, db, false);
    let mut app = ClipRelayApp::new(core, settings);
    app.test_export_log = Some(Vec::new());
    app.test_native_copy_log = Some(Vec::new());

    // 1. Tag counts & sidebar tag filter
    app.ensure_filtered_cache();
    assert!(app.cached_tag_counts.iter().any(|(t, c)| t == "backend" && *c == 2));
    assert!(app.cached_tag_counts.iter().any(|(t, c)| t == "sql" && *c == 1));
    assert!(app.cached_tag_counts.iter().any(|(t, c)| t == "prompt" && *c == 1));

    app.selected_tag = Some("sql".to_string());
    app.ensure_filtered_cache();
    assert_eq!(app.cached_filtered_indices.len(), 1);
    assert_eq!(app.items[app.cached_filtered_indices[0]].id, item1.id);

    app.selected_tag = None;
    app.ensure_filtered_cache();
    assert_eq!(app.cached_filtered_indices.len(), 2);

    // 2. Select item2 and press F2 to enter inline edit mode
    app.selected_id = Some(item2.id.clone());
    let mut target = Offscreen::new(1120.0, 720.0, 1.0).expect("offscreen");
    let mut ctx = Context::new(zinc_light());
    ctx.frame(&mut target, &mut app);

    ctx.input.push_key(Key::F2);
    ctx.frame(&mut target, &mut app);
    assert!(app.inline_edit.is_some(), "F2 must open inline editor");
    assert_eq!(app.inline_edit.as_ref().unwrap().item_id, item2.id);

    // Wait for worker to load full untruncated text
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        app.drain_events();
        if app.inline_edit.as_ref().is_some_and(|e| !e.body_loading) {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        app.inline_edit.as_ref().is_some_and(|e| !e.body_loading),
        "full text must load for inline editing"
    );

    // Render inline edit mode in both light and dark themes
    ctx.frame(&mut target, &mut app);
    let mut ctx_dark = Context::new(zinc_dark());
    ctx_dark.frame(&mut target, &mut app);

    // 3. Global shortcuts (Delete, Space, Enter, F2, Ctrl+C, Shift+Enter) must stay disabled while inline_edit is active
    for key in [Key::Delete, Key::Space, Key::Enter, Key::F2] {
        ctx.input.push_key(key);
        ctx.frame(&mut target, &mut app);
        assert!(app.inline_edit.is_some());
        assert!(app.pending_delete.is_none());
        assert!(app.checked_ids.is_empty());
        assert!(app.test_export_log.as_ref().unwrap().is_empty());
        assert!(app.test_native_copy_log.as_ref().unwrap().is_empty());
    }
    for shortcut in [Shortcut::command('c'), Shortcut::new(Key::Enter).shift()] {
        ctx.input.push_shortcut(shortcut);
        ctx.frame(&mut target, &mut app);
        assert!(app.inline_edit.is_some());
        assert!(app.test_export_log.as_ref().unwrap().is_empty());
        assert!(app.test_native_copy_log.as_ref().unwrap().is_empty());
    }

    // 4. Modify draft and press Escape -> discards unsaved changes
    if let Some(edit) = app.inline_edit.as_mut() {
        edit.title = "Discarded Title".to_string();
        edit.body = "Discarded body".to_string();
    }
    ctx.input.push_key(Key::Escape);
    ctx.frame(&mut target, &mut app);
    assert!(app.inline_edit.is_none(), "Escape must cancel inline edit");
    assert_eq!(
        app.items.iter().find(|it| it.id == item2.id).unwrap().title,
        "Release Notes Prompt"
    );

    // 5. Re-enter inline edit with F2, edit title + body, save with Ctrl+S
    ctx.input.push_key(Key::F2);
    ctx.frame(&mut target, &mut app);
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        app.drain_events();
        if app.inline_edit.as_ref().is_some_and(|e| !e.body_loading) {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    if let Some(edit) = app.inline_edit.as_mut() {
        edit.title = "Sprint 43 Release Prompt".to_string();
        edit.body = "Summarize release notes for sprint 43 with unicorn_token".to_string();
    }
    ctx.input.push_shortcut(Shortcut::command('s'));
    ctx.frame(&mut target, &mut app);
    // `cpui::Context::frame` may run a settle pass inside the same frame after `Ctrl+S`
    // triggers `save_inline_edit()`, allowing a fast background save's `AppEvent::ItemEdited`
    // to be drained before `frame()` returns. Either the draft is still retained with
    // `saving == true`, or `ItemEdited` has already committed and closed the draft.
    assert!(
        app.inline_edit.as_ref().is_some_and(|e| e.saving)
            || (app.inline_edit.is_none()
                && app
                    .items
                    .iter()
                    .any(|it| it.id == item2.id && it.title == "Sprint 43 Release Prompt")),
        "Ctrl+S must retain draft with saving=true until ItemEdited commits"
    );

    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        app.drain_events();
        if app.inline_edit.is_none()
            && app
                .items
                .iter()
                .any(|it| it.id == item2.id && it.title == "Sprint 43 Release Prompt")
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        app.inline_edit.is_none(),
        "inline edit draft must close after ItemEdited succeeds"
    );
    let saved = app.items.iter().find(|it| it.id == item2.id).unwrap();
    assert_eq!(saved.title, "Sprint 43 Release Prompt");
    assert!(saved.preview_text.contains("unicorn_token"));

    // Verify FTS search finds the updated content and #tag filter works
    let fts_hits = app
        .core
        .with_db(|db| db.search_item_ids("#prompt unicorn_token"))
        .expect("fts search");
    assert_eq!(fts_hits, vec![item2.id.clone()]);

    // 6. While tag input is open & focused, F2 and Delete must not fire
    app.tag_input_open = true;
    app.tag_input_focus_requested = true;
    ctx.frame(&mut target, &mut app);
    ctx.frame(&mut target, &mut app);
    ctx.input.push_key(Key::F2);
    ctx.frame(&mut target, &mut app);
    assert!(
        app.inline_edit.is_none(),
        "F2 must stay disabled while inline tag input has focus"
    );
    ctx.input.push_key(Key::Delete);
    ctx.frame(&mut target, &mut app);
    assert!(
        app.pending_delete.is_none(),
        "Delete must stay disabled while inline tag input has focus"
    );
}

#[test]
fn inline_edit_preserves_draft_on_failure_and_keeps_title_only_mode_for_unavailable_body() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_path = tmp.path().join("cpui_inline_edit_draft_guard.db");
    let mut db = RelayDb::open_path(&db_path).expect("open db");
    let settings = RelaySettings::default();
    let item = db
        .insert_item(relay_core::storage::NewItemInput {
            kind: ItemKind::Text,
            title: "Redacted Note".to_string(),
            mime: "text/plain; charset=utf-8".to_string(),
            raw_bytes: b"Original secret body".to_vec(),
            file_count: 1,
            media_count: 0,
            estimated_tokens: 4,
            preview_text: "Original secret body".to_string(),
            thumb_png: None,
            manifest: Vec::new(),
            unchecked_paths: Vec::new(),
        })
        .expect("insert");
    let core = SharedCore::new(db_path, db, false);
    core.set_item_redacted(&item.id, true);
    let mut app = ClipRelayApp::new(core, settings);
    app.selected_id = Some(item.id.clone());

    // 1. Opening F2 on a redacted item sets was_redacted_on_open = true
    app.start_inline_edit_for_selected();
    let seq = app.inline_edit.as_ref().expect("inline_edit").body_load_seq;
    assert!(app.inline_edit.as_ref().unwrap().was_redacted_on_open);

    // Wait for body to load
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        app.drain_events();
        if app.inline_edit.as_ref().is_some_and(|e| !e.body_loading) {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(app.inline_edit.as_ref().unwrap().body_editable);

    // Render redacted-item warning banner in light & dark themes
    let mut target = Offscreen::new(1120.0, 720.0, 1.0).expect("offscreen");
    let mut ctx_light = Context::new(zinc_light());
    let mut ctx_dark = Context::new(zinc_dark());
    ctx_light.frame(&mut target, &mut app);
    ctx_dark.frame(&mut target, &mut app);

    // 2. Title-only edit (body == original_body) must NOT clear redaction state
    if let Some(edit) = app.inline_edit.as_mut() {
        edit.title = "Renamed Redacted Note".to_string();
    }
    app.save_inline_edit();
    assert!(app.inline_edit.as_ref().is_some_and(|e| e.saving));
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        app.drain_events();
        if app.inline_edit.is_none() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        app.core.is_item_redacted(&item.id),
        "title-only save must preserve session redaction state"
    );
    assert_eq!(
        app.items.iter().find(|it| it.id == item.id).unwrap().title,
        "Renamed Redacted Note"
    );

    // 3. ItemEditFailed must preserve user draft and reset saving=false
    app.start_inline_edit_for_selected();
    let fail_seq = app.inline_edit.as_ref().unwrap().body_load_seq;
    if let Some(edit) = app.inline_edit.as_mut() {
        edit.body_loading = false;
        edit.body_editable = true;
        edit.title = "Unsaved Draft Title".to_string();
        edit.body = "Unsaved Draft Body".to_string();
        edit.saving = true;
    }
    app.busy_count += 1;
    let _ = app.tx.send(AppEvent::ItemEditFailed {
        seq: fail_seq,
        item_id: item.id.clone(),
        error: "simulated write error".to_string(),
    });
    app.drain_events();
    let preserved = app
        .inline_edit
        .as_ref()
        .expect("draft must be preserved on save failure");
    assert!(!preserved.saving, "saving flag must reset on failure");
    assert_eq!(preserved.title, "Unsaved Draft Title");
    assert_eq!(preserved.body, "Unsaved Draft Body");

    // 4. FullTextForEditUnavailable keeps inline editor open in title-only mode
    let _ = app.tx.send(AppEvent::FullTextForEditUnavailable {
        seq: fail_seq,
        item_id: item.id.clone(),
        reason: "正文超过上限，仅支持编辑标题".to_string(),
    });
    app.drain_events();
    let title_only = app
        .inline_edit
        .as_ref()
        .expect("inline edit must remain open in title-only mode");
    assert!(!title_only.body_editable);
    assert!(!title_only.body_loading);
    assert!(title_only.body_unavailable_reason.is_some());
    ctx_light.frame(&mut target, &mut app);
    ctx_dark.frame(&mut target, &mut app);
    let _ = seq;
}

#[test]
fn apply_snapshot_resets_mismatched_selected_tag_for_newly_selected_item() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_path = tmp.path().join("cpui_apply_snapshot_tag_reset.db");
    let mut db = RelayDb::open_path(&db_path).expect("open db");
    let settings = RelaySettings::default();
    let it1 = db
        .insert_item(relay_core::storage::NewItemInput {
            kind: ItemKind::Text,
            title: "Tagged Clip".to_string(),
            mime: "text/plain; charset=utf-8".to_string(),
            raw_bytes: b"tagged".to_vec(),
            file_count: 1,
            media_count: 0,
            estimated_tokens: 1,
            preview_text: "tagged".to_string(),
            thumb_png: None,
            manifest: Vec::new(),
            unchecked_paths: Vec::new(),
        })
        .expect("insert 1");
    db.set_item_tags(&it1.id, &["backend".into()])
        .expect("tag 1");
    let it2 = db
        .insert_item(relay_core::storage::NewItemInput {
            kind: ItemKind::Text,
            title: "Fresh Paste".to_string(),
            mime: "text/plain; charset=utf-8".to_string(),
            raw_bytes: b"fresh".to_vec(),
            file_count: 1,
            media_count: 0,
            estimated_tokens: 1,
            preview_text: "fresh".to_string(),
            thumb_png: None,
            manifest: Vec::new(),
            unchecked_paths: Vec::new(),
        })
        .expect("insert 2");
    let id1 = it1.id;
    let id2 = it2.id;
    let core = SharedCore::new(db_path, db, false);
    let mut app = ClipRelayApp::new(core, settings);

    app.selected_tag = Some("backend".to_string());
    // Selecting id1 (which HAS #backend) preserves selected_tag
    let (items1, stats1) = app
        .core
        .with_db(|db| Ok((db.list_item_summaries()?, db.stats()?)))
        .expect("snap1");
    app.apply_snapshot(SnapshotPayload {
        items: items1,
        stats: stats1,
        select_id: Some(id1.clone()),
        status: None,
        is_error: false,
        toast: false,
        background_ingest: None,
    });
    assert_eq!(app.selected_tag.as_deref(), Some("backend"));

    // Selecting newly pasted id2 (which does NOT have #backend) resets selected_tag so it's visible
    let (items2, stats2) = app
        .core
        .with_db(|db| Ok((db.list_item_summaries()?, db.stats()?)))
        .expect("snap2");
    app.apply_snapshot(SnapshotPayload {
        items: items2,
        stats: stats2,
        select_id: Some(id2.clone()),
        status: None,
        is_error: false,
        toast: false,
        background_ingest: None,
    });
    assert_eq!(
        app.selected_tag, None,
        "mismatched selected_tag must reset when newly pasted item is selected"
    );
    app.ensure_filtered_cache();
    assert!(
        app.cached_filtered_indices
            .iter()
            .any(|&idx| app.items[idx].id == id2),
        "newly pasted item must be visible in filtered list"
    );
}

#[test]
fn pending_delete_has_bounded_expiry_hover_pause_extension_tray_flush_and_cmd_z_undo() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_path = tmp.path().join("cpui_bounded_delete_undo.db");
    let mut db = RelayDb::open_path(&db_path).expect("open db");
    let mut ra = ArchiveReassembler::default();
    let settings = db.load_settings();

    let item1 = match ingest_text(&mut db, &mut ra, "first item to delete".to_string(), &settings)
        .expect("ingest item1")
    {
        relay_core::ingest::TextIngestOutcome::Stored(it) => *it,
        _ => panic!("expected stored"),
    };
    let item2 = match ingest_text(&mut db, &mut ra, "second item to delete".to_string(), &settings)
        .expect("ingest item2")
    {
        relay_core::ingest::TextIngestOutcome::Stored(it) => *it,
        _ => panic!("expected stored"),
    };
    let item3 = match ingest_text(&mut db, &mut ra, "third item to delete".to_string(), &settings)
        .expect("ingest item3")
    {
        relay_core::ingest::TextIngestOutcome::Stored(it) => *it,
        _ => panic!("expected stored"),
    };

    let core = SharedCore::new(db_path.clone(), db, false);
    let mut app = ClipRelayApp::new(Arc::clone(&core), settings);
    let mut target = Offscreen::new(1060.0, 680.0, 1.0).expect("offscreen");
    let mut ctx = Context::new(zinc_light());
    ctx.frame(&mut target, &mut app);

    // 1. Schedule delete: Cmd/Ctrl+Z is ignored in focused search input, inline edit, and open modal dialog
    app.schedule_delete(item1.id.clone());
    assert_eq!(
        app.pending_delete.as_ref().map(|(id, _)| id.as_str()),
        Some(item1.id.as_str())
    );

    ctx.input.push_shortcut(Shortcut::command('f'));
    ctx.frame(&mut target, &mut app);
    ctx.frame(&mut target, &mut app);
    ctx.input.push_shortcut(Shortcut::command('z'));
    ctx.frame(&mut target, &mut app);
    assert_eq!(
        app.pending_delete.as_ref().map(|(id, _)| id.as_str()),
        Some(item1.id.as_str()),
        "Cmd/Ctrl+Z in focused search input must not hijack text undo"
    );

    ctx.input.push_key(Key::Escape);
    ctx.frame(&mut target, &mut app);
    ctx.frame(&mut target, &mut app);

    // Inline edit must take priority over Cmd/Ctrl+Z delete undo
    app.selected_id = Some(item2.id.clone());
    app.start_inline_edit_for_selected();
    assert!(app.inline_edit.is_some());
    ctx.frame(&mut target, &mut app);
    ctx.input.push_shortcut(Shortcut::command('z'));
    ctx.frame(&mut target, &mut app);
    assert_eq!(
        app.pending_delete.as_ref().map(|(id, _)| id.as_str()),
        Some(item1.id.as_str()),
        "Cmd/Ctrl+Z while inline_edit is active must not undo pending_delete"
    );
    app.cancel_inline_edit();
    ctx.frame(&mut target, &mut app);

    app.open_settings_requested = true;
    ctx.frame(&mut target, &mut app);
    ctx.frame(&mut target, &mut app);
    ctx.input.push_shortcut(Shortcut::command('z'));
    ctx.frame(&mut target, &mut app);
    assert_eq!(
        app.pending_delete.as_ref().map(|(id, _)| id.as_str()),
        Some(item1.id.as_str()),
        "Cmd/Ctrl+Z while settings modal is open must not undo pending_delete"
    );

    ctx.input.push_key(Key::Escape);
    ctx.frame(&mut target, &mut app);
    ctx.frame(&mut target, &mut app);

    // 2. Cmd/Ctrl+Z when unfocused and no modal is open undoes pending_delete
    ctx.input.push_shortcut(Shortcut::command('z'));
    ctx.frame(&mut target, &mut app);
    assert!(
        app.pending_delete.is_none(),
        "Cmd/Ctrl+Z when unfocused must undo pending_delete"
    );
    assert_eq!(app.count_for_filter(FilterKind::All), 3);

    // 3. Hover pause prevents expiry past initial 10s window, extend adds bounded time,
    //    and unhovering after window expiry commits SQLite DELETE
    app.schedule_delete(item1.id.clone());
    app.pending_delete_hovered = true;
    if let Some(old_ts) = Instant::now().checked_sub(Duration::from_secs(15)) {
        app.pending_delete = Some((item1.id.clone(), old_ts));
    }
    app.check_pending_delete_expiry();
    assert_eq!(
        app.pending_delete.as_ref().map(|(id, _)| id.as_str()),
        Some(item1.id.as_str()),
        "Hovering the pending-delete bar must pause auto-expiry below hard cap"
    );

    // Hard cap (120s) still flushes even if hovered so deletion cannot hang indefinitely
    if let Some(old_ts) = Instant::now().checked_sub(PENDING_DELETE_HARD_CAP + Duration::from_secs(1)) {
        app.pending_delete = Some((item1.id.clone(), old_ts));
    }
    app.check_pending_delete_expiry();
    assert!(
        app.pending_delete.is_none(),
        "Hard cap must flush pending_delete even while hovered"
    );

    // Wait for async SQLite delete of item1 to complete
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        app.drain_events();
        let exists = core
            .with_db(|db| Ok(db.get_item_blob_ref(&item1.id)?.is_some()))
            .unwrap_or(true);
        if !exists {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        !core
            .with_db(|db| Ok(db.get_item_blob_ref(&item1.id)?.is_some()))
            .unwrap(),
        "Expired pending_delete must be committed to SQLite"
    );

    // 4. Extend increases window up to bounded max, and normal expiry without hover flushes
    app.schedule_delete(item2.id.clone());
    app.extend_pending_delete();
    assert_eq!(app.pending_delete_extensions, 1);
    assert_eq!(
        app.pending_delete_window,
        PENDING_DELETE_UNDO_WINDOW + PENDING_DELETE_EXTEND_STEP
    );
    if let Some(old_ts) = Instant::now().checked_sub(Duration::from_secs(12)) {
        app.pending_delete = Some((item2.id.clone(), old_ts));
    }
    app.check_pending_delete_expiry();
    assert_eq!(
        app.pending_delete.as_ref().map(|(id, _)| id.as_str()),
        Some(item2.id.as_str()),
        "Extended window (20s) must keep pending_delete active at 12s"
    );
    if let Some(old_ts) = Instant::now().checked_sub(Duration::from_secs(25)) {
        app.pending_delete = Some((item2.id.clone(), old_ts));
    }
    app.check_pending_delete_expiry();
    assert!(
        app.pending_delete.is_none(),
        "Pending delete must flush once extended window expires"
    );

    // 5. Hiding to tray immediately flushes pending_delete to SQLite so companion/extension stay consistent
    app.schedule_delete(item3.id.clone());
    assert!(app.pending_delete.is_some());
    app.pending_hide_to_tray = true;
    let hide_out = ctx.frame(&mut target, &mut app);
    assert!(hide_out.hide_window);
    assert!(
        app.pending_delete.is_none(),
        "Hiding to tray must immediately flush pending_delete"
    );
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        app.drain_events();
        let exists = core
            .with_db(|db| Ok(db.get_item_blob_ref(&item3.id)?.is_some()))
            .unwrap_or(true);
        if !exists {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        !core
            .with_db(|db| Ok(db.get_item_blob_ref(&item3.id)?.is_some()))
            .unwrap(),
        "Hiding to tray must commit SQLite DELETE for pending_delete item"
    );
}

#[test]
fn pending_delete_ticker_resets_budget_on_generation_switch_and_handles_toctou_race() {
    // 1. Consecutive delete A -> B while worker is alive resets the per-delete tick budget
    {
        let active = Arc::new(AtomicBool::new(true));
        let running = Arc::new(AtomicBool::new(true));
        let generation = Arc::new(AtomicU64::new(1));
        let ticks = Arc::new(AtomicU64::new(0));

        let gen_cb = Arc::clone(&generation);
        let ticks_cb = Arc::clone(&ticks);
        run_pending_delete_ticker_loop(
            Arc::clone(&active),
            Arc::clone(&running),
            Arc::clone(&generation),
            Duration::from_millis(2),
            3,
            move || {
                let n = ticks_cb.fetch_add(1, Ordering::SeqCst) + 1;
                if n == 2 {
                    // Simulate consecutive delete B right before delete A's 3-tick budget expires
                    gen_cb.fetch_add(1, Ordering::SeqCst);
                }
            },
        );

        assert_eq!(
            ticks.load(Ordering::SeqCst),
            5,
            "Delete B must receive a full 3-tick budget after delete A's 2 ticks"
        );
        assert!(
            !running.load(Ordering::SeqCst),
            "Ticker must release running flag once the latest generation exhausts its budget"
        );
    }

    // 2. Generation bump on the final tick (right before running.store(false)) must re-enter via CAS
    {
        let active = Arc::new(AtomicBool::new(true));
        let running = Arc::new(AtomicBool::new(true));
        let generation = Arc::new(AtomicU64::new(1));
        let ticks = Arc::new(AtomicU64::new(0));

        let gen_cb = Arc::clone(&generation);
        let ticks_cb = Arc::clone(&ticks);
        run_pending_delete_ticker_loop(
            Arc::clone(&active),
            Arc::clone(&running),
            Arc::clone(&generation),
            Duration::from_millis(2),
            3,
            move || {
                let n = ticks_cb.fetch_add(1, Ordering::SeqCst) + 1;
                if n == 3 {
                    // Arrives after inner loop reaches max_ticks_per_gen, before running.store(false)
                    gen_cb.fetch_add(1, Ordering::SeqCst);
                }
            },
        );

        assert_eq!(
            ticks.load(Ordering::SeqCst),
            6,
            "Post-exhaustion generation bump must re-acquire running and deliver a full 3-tick budget"
        );
        assert!(!running.load(Ordering::SeqCst));
    }

    // 3. Consecutive schedule_delete calls on ClipRelayApp increment generation monotonically
    //    and reset window/extensions for the new pending item
    {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("cpui_delete_gen.db");
        let mut db = RelayDb::open_path(&db_path).expect("open db");
        let mut ra = ArchiveReassembler::default();
        let settings = db.load_settings();
        let item_a = match ingest_text(
            &mut db,
            &mut ra,
            "File: src/gen_a.rs\n```rust\nfn a() {}\n```\n".to_string(),
            &settings,
        )
        .expect("ingest a")
        {
            relay_core::ingest::TextIngestOutcome::Stored(it) => *it,
            _ => panic!("expected Stored"),
        };
        let item_b = match ingest_text(
            &mut db,
            &mut ra,
            "File: src/gen_b.rs\n```rust\nfn b() {}\n```\n".to_string(),
            &settings,
        )
        .expect("ingest b")
        {
            relay_core::ingest::TextIngestOutcome::Stored(it) => *it,
            _ => panic!("expected Stored"),
        };

        let core = SharedCore::new(db_path, db, false);
        let mut app = ClipRelayApp::new(Arc::clone(&core), settings);

        assert_eq!(app.pending_delete_generation.load(Ordering::SeqCst), 0);
        app.schedule_delete(item_a.id.clone());
        assert_eq!(app.pending_delete_generation.load(Ordering::SeqCst), 1);
        app.extend_pending_delete();
        assert_eq!(app.pending_delete_extensions, 1);

        app.schedule_delete(item_b.id.clone());
        assert_eq!(
            app.pending_delete_generation.load(Ordering::SeqCst),
            2,
            "Consecutive schedule_delete must bump pending_delete_generation"
        );
        assert_eq!(app.pending_delete_extensions, 0);
        assert_eq!(app.pending_delete_window, PENDING_DELETE_UNDO_WINDOW);
        assert!(app.pending_delete_active.load(Ordering::SeqCst));
    }
}

#[test]
fn direct_paste_enter_shift_enter_ctrl_c_and_multipart_behavior() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_path = tmp.path().join("cpui_direct_paste.db");
    let mut db = RelayDb::open_path(&db_path).expect("open db");
    let mut ra = ArchiveReassembler::default();
    let mut settings = db.load_settings();
    assert!(
        !settings.direct_paste_on_enter,
        "direct_paste_on_enter must default to false (opt-in)"
    );
    let item = match ingest_text(&mut db, &mut ra, "hello direct paste".to_string(), &settings)
        .expect("ingest")
    {
        relay_core::ingest::TextIngestOutcome::Stored(it) => *it,
        _ => panic!("expected stored"),
    };
    let item2 = match ingest_text(&mut db, &mut ra, "second clip beta".to_string(), &settings)
        .expect("ingest")
    {
        relay_core::ingest::TextIngestOutcome::Stored(it) => *it,
        _ => panic!("expected stored"),
    };

    // Opt-in to direct_paste_on_enter for direct-paste workflow tests
    settings.direct_paste_on_enter = true;
    let core = SharedCore::new(db_path, db, false);
    let mut app = ClipRelayApp::new(core, settings);
    app.test_export_log = Some(Vec::new());
    app.test_export_direct_paste_log = Some(Vec::new());
    app.test_native_copy_log = Some(Vec::new());
    app.test_direct_paste_log = Some(Vec::new());
    app.test_has_tray = Some(true);
    app.selected_id = Some(item.id.clone());

    let mut target = Offscreen::new(1060.0, 680.0, 1.0).expect("offscreen");
    let mut ctx = Context::new(zinc_light());
    ctx.frame(&mut target, &mut app);

    // 1. Enter triggers export with direct_paste = true when opted in
    ctx.input.push_key(Key::Enter);
    ctx.frame(&mut target, &mut app);
    assert_eq!(app.test_export_log.as_ref().unwrap().len(), 1);
    assert_eq!(app.test_export_direct_paste_log.as_ref().unwrap(), &[true]);

    // Single-part ExportDone with saved external TargetWindow + tray hides window and dispatches paste
    let fake_hwnd = TargetWindow::from_raw(0xBEEF).unwrap();
    app.set_paste_target(Some(fake_hwnd));
    let _ = app.tx.send(AppEvent::ExportDone(worker::ExportOutcome {
        archive_name: "note.txt".to_string(),
        parts: Vec::new(),
        status: "copied".to_string(),
        direct_paste: true,
    }));
    let out = ctx.frame(&mut target, &mut app);
    assert!(
        out.hide_window,
        "single-part direct paste completion with tray must hide Window::MAIN"
    );
    assert!(!out.minimize_window);
    assert!(
        app.paste_target_window.is_none(),
        "saved target window handle must be cleared after hiding"
    );
    assert_eq!(
        app.test_direct_paste_log.as_ref().unwrap(),
        &[fake_hwnd],
        "direct paste must dispatch with the captured TargetWindow"
    );

    // 1b. Without tray (tray.is_none()), direct paste MUST degrade to minimize_window instead of hide_window
    app.test_has_tray = Some(false);
    app.set_paste_target(Some(fake_hwnd));
    let _ = app.tx.send(AppEvent::ExportDone(worker::ExportOutcome {
        archive_name: "note.txt".to_string(),
        parts: Vec::new(),
        status: "copied".to_string(),
        direct_paste: true,
    }));
    let no_tray_out = ctx.frame(&mut target, &mut app);
    assert!(
        !no_tray_out.hide_window,
        "without tray, direct paste must NOT hide window into a black hole"
    );
    assert!(
        no_tray_out.minimize_window,
        "without tray, direct paste must degrade to minimize_window"
    );
    assert_eq!(app.test_direct_paste_log.as_ref().unwrap().len(), 2);
    app.test_has_tray = Some(true);

    // 2. Multi-part ExportDone (parts.len() > 1) must NOT hide or paste
    app.set_paste_target(Some(fake_hwnd));
    let _ = app.tx.send(AppEvent::ExportDone(worker::ExportOutcome {
        archive_name: "big.zip".to_string(),
        parts: vec!["p1".to_string(), "p2".to_string()],
        status: "multipart".to_string(),
        direct_paste: true,
    }));
    let multi_out = ctx.frame(&mut target, &mut app);
    assert!(
        !multi_out.hide_window,
        "multi-part export must keep window open"
    );
    assert!(app.multipart.is_some());
    assert_eq!(app.test_direct_paste_log.as_ref().unwrap().len(), 2);

    // 3. Shift+Enter (both unfocused and with search input focused) triggers native copy + direct paste
    ctx.input.push_shortcut(Shortcut::new(Key::Enter).shift());
    ctx.frame(&mut target, &mut app);
    assert_eq!(
        app.test_native_copy_log.as_ref().unwrap(),
        &[(item.id.clone(), true)]
    );
    // Also when search input is focused (with empty/settled search)
    ctx.input.push_shortcut(Shortcut::command('f'));
    ctx.frame(&mut target, &mut app);
    ctx.frame(&mut target, &mut app);
    ctx.input.push_shortcut(Shortcut::new(Key::Enter).shift());
    ctx.frame(&mut target, &mut app);
    assert_eq!(
        app.test_native_copy_log.as_ref().unwrap().len(),
        2,
        "Shift+Enter must also trigger native direct paste while search input is focused"
    );
    // NativeCopyDone with saved TargetWindow hides and pastes
    app.set_paste_target(Some(fake_hwnd));
    let _ = app.tx.send(AppEvent::NativeCopyDone {
        status: "native copied".to_string(),
        direct_paste: true,
    });
    let native_out = ctx.frame(&mut target, &mut app);
    assert!(native_out.hide_window);
    assert_eq!(app.test_direct_paste_log.as_ref().unwrap().len(), 3);

    // 4. Ctrl+C while search input is focused must NOT hijack text selection copy
    let exports_before = app.test_export_log.as_ref().unwrap().len();
    ctx.input.push_shortcut(Shortcut::command('c'));
    ctx.frame(&mut target, &mut app);
    assert_eq!(
        app.test_export_log.as_ref().unwrap().len(),
        exports_before,
        "Ctrl+C must not be hijacked while search input is focused"
    );

    // Blur search input, then Ctrl+C triggers copy-only (direct_paste = false) without hiding
    ctx.input.push_key(Key::Escape);
    ctx.frame(&mut target, &mut app);
    app.set_paste_target(Some(fake_hwnd));
    ctx.input.push_shortcut(Shortcut::command('c'));
    let ctrl_c_out = ctx.frame(&mut target, &mut app);
    assert!(!ctrl_c_out.hide_window);
    assert_eq!(
        app.test_export_direct_paste_log
            .as_ref()
            .unwrap()
            .last()
            .copied(),
        Some(false),
        "Ctrl+C must trigger copy-only with direct_paste = false"
    );
    assert_eq!(app.test_direct_paste_log.as_ref().unwrap().len(), 3);

    // 5. Hidden-summon focus transition: first frame before Focused(true) preserves target,
    //    second frame with Focused(true) latches focus, subsequent blur invalidates target.
    ctx.set_window_focused(true);
    ctx.frame(&mut target, &mut app);
    app.prepare_hide_main_window();
    app.set_paste_target(Some(fake_hwnd));
    ctx.set_window_focused(false);
    ctx.frame(&mut target, &mut app);
    assert!(
        app.paste_target_window.is_some(),
        "first frame after hidden hotkey summon with window_focused=false must preserve paste_target_window"
    );
    assert!(
        !app.paste_target_saw_focus,
        "paste_target_saw_focus must remain false until Focused(true) arrives"
    );
    ctx.set_window_focused(true);
    ctx.frame(&mut target, &mut app);
    assert!(app.paste_target_window.is_some());
    assert!(
        app.paste_target_saw_focus,
        "second frame with window_focused=true must latch paste_target_saw_focus"
    );
    ctx.set_window_focused(false);
    ctx.frame(&mut target, &mut app);
    assert!(
        app.paste_target_window.is_none(),
        "losing window focus after gaining focus must immediately invalidate paste_target_window"
    );
    assert!(!app.paste_target_saw_focus);
    ctx.set_window_focused(true);
    ctx.frame(&mut target, &mut app);

    // 6. TTL expiry invalidates paste_target_window
    app.paste_target_window = Some(CapturedPasteTarget::with_captured_at(
        fake_hwnd,
        Instant::now() - DEFAULT_PASTE_TARGET_TTL - Duration::from_secs(2),
    ));
    let _ = app.tx.send(AppEvent::ExportDone(worker::ExportOutcome {
        archive_name: "note.txt".to_string(),
        parts: Vec::new(),
        status: "copied".to_string(),
        direct_paste: true,
    }));
    let expired_out = ctx.frame(&mut target, &mut app);
    assert!(!expired_out.hide_window);
    assert!(!expired_out.minimize_window);
    assert!(app.paste_target_window.is_none());
    assert_eq!(app.test_direct_paste_log.as_ref().unwrap().len(), 3);

    // 7. Search debounce pending: pressing Enter with direct_paste_on_enter=true must NOT paste stale selection
    let exports_before_search = app.test_export_log.as_ref().unwrap().len();
    app.search_query = "beta".to_string();
    app.search_match_ids = None;
    ctx.input.push_key(Key::Enter);
    ctx.frame(&mut target, &mut app);
    assert_eq!(
        app.test_export_log.as_ref().unwrap().len(),
        exports_before_search,
        "Enter while search debounce is pending must not direct-paste stale results"
    );
    // Once search results settle, Enter exports the settled match
    app.search_match_ids = Some([item2.id.clone()].into_iter().collect());
    ctx.input.push_key(Key::Enter);
    ctx.frame(&mut target, &mut app);
    assert_eq!(
        app.test_export_log.as_ref().unwrap().len(),
        exports_before_search + 1
    );
    app.search_query.clear();
    app.search_match_ids = None;

    // 8. Disabling direct_paste_on_enter stops direct paste on Enter
    app.settings.direct_paste_on_enter = false;
    ctx.input.push_key(Key::Enter);
    ctx.frame(&mut target, &mut app);
    assert_eq!(
        app.test_export_direct_paste_log
            .as_ref()
            .unwrap()
            .last()
            .copied(),
        Some(false),
        "Enter with direct_paste_on_enter=false must not request direct paste"
    );
    let _ = app.tx.send(AppEvent::ExportDone(worker::ExportOutcome {
        archive_name: "note.txt".to_string(),
        parts: Vec::new(),
        status: "copied".to_string(),
        direct_paste: true,
    }));
    let disabled_out = ctx.frame(&mut target, &mut app);
    assert!(!disabled_out.hide_window);
    assert_eq!(app.test_direct_paste_log.as_ref().unwrap().len(), 3);

    // 9. No saved TargetWindow (e.g. tray summon) keeps window open and skips paste
    app.settings.direct_paste_on_enter = true;
    app.clear_paste_target();
    let _ = app.tx.send(AppEvent::ExportDone(worker::ExportOutcome {
        archive_name: "note.txt".to_string(),
        parts: Vec::new(),
        status: "copied".to_string(),
        direct_paste: true,
    }));
    let no_target_out = ctx.frame(&mut target, &mut app);
    assert!(!no_target_out.hide_window);
    assert_eq!(app.test_direct_paste_log.as_ref().unwrap().len(), 3);
}
