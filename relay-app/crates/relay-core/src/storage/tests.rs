use super::*;
use crate::protocol::estimate_tokens;
use rusqlite::{params, Connection};
use std::collections::HashSet;

#[test]
fn legacy_settings_v1_json_upgrades_with_privacy_defaults() {
    let legacy_json = r#"{
        "dark_mode": false,
        "auto_capture": true,
        "always_on_top": false,
        "max_items": 150,
        "max_total_mb": 500,
        "max_archive_mb": 80,
        "chunk_size_mb": 6,
        "exclude_sensitive_by_default": true,
        "window_width": 1000.0,
        "window_height": 700.0,
        "filter_kind": "all",
        "selected_item_id": null
    }"#;

    let loaded: RelaySettings =
        serde_json::from_str(legacy_json).expect("legacy settings_v1 must deserialize");
    assert!(!loaded.dark_mode);
    assert!(loaded.auto_capture);
    assert_eq!(loaded.max_items, 150);
    assert!(loaded.respect_privacy_formats);
    assert_eq!(loaded.excluded_apps, default_excluded_apps());
    assert_eq!(
        loaded.global_hotkey.as_deref(),
        Some(crate::hotkey::DEFAULT_RELAY_HOTKEY)
    );

    // Verify loading from SQLite app_state with legacy settings_v1 row
    let tmp = tempfile::tempdir().expect("tempdir");
    let db = RelayDb::open_path(tmp.path().join("legacy_settings.db")).expect("open db");
    db.conn
        .execute(
            "INSERT INTO app_state(key, value) VALUES ('settings_v1', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![legacy_json],
        )
        .expect("seed legacy settings_v1");
    let from_db = db.load_settings();
    assert!(from_db.auto_capture);
    assert!(from_db.respect_privacy_formats);
    assert_eq!(from_db.excluded_apps, default_excluded_apps());
    assert_eq!(
        from_db.global_hotkey.as_deref(),
        Some(crate::hotkey::DEFAULT_RELAY_HOTKEY)
    );

    // Verify explicit overrides (false + custom/empty list + disabled/custom global_hotkey) persist cleanly
    let mut updated = from_db;
    updated.respect_privacy_formats = false;
    updated.excluded_apps = vec!["custom-vault.exe".to_string()];
    updated.global_hotkey = None;
    db.save_settings(&updated).expect("save updated settings");
    let reloaded = db.load_settings();
    assert!(!reloaded.respect_privacy_formats);
    assert_eq!(reloaded.excluded_apps, vec!["custom-vault.exe".to_string()]);
    assert_eq!(reloaded.global_hotkey, None);

    assert!(!reloaded.direct_paste_on_enter);

    updated.global_hotkey = Some("Ctrl+Shift+K".to_string());
    updated.direct_paste_on_enter = true;
    updated.excluded_apps.clear();
    db.save_settings(&updated)
        .expect("save empty excluded_apps");
    let reloaded_empty = db.load_settings();
    assert!(reloaded_empty.excluded_apps.is_empty());
    assert_eq!(
        reloaded_empty.global_hotkey.as_deref(),
        Some("Ctrl+Shift+K")
    );
    assert!(reloaded_empty.direct_paste_on_enter);
}

#[test]
fn enforce_retention_evicts_oldest_rowid_when_timestamps_tie() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let mut db = RelayDb::open_path(tmp.path().join("retention_tie.db")).expect("open db");

    let mut ids = Vec::new();
    for idx in 1..=3 {
        let raw = format!("payload-{idx}\n").into_bytes();
        let item = db
            .insert_item(NewItemInput {
                kind: ItemKind::Text,
                title: format!("note-{idx}.txt"),
                mime: "text/plain".to_string(),
                raw_bytes: raw,
                file_count: 1,
                media_count: 0,
                estimated_tokens: 4,
                preview_text: format!("payload-{idx}"),
                thumb_png: None,
                manifest: Vec::new(),
                unchecked_paths: Vec::new(),
            })
            .expect("insert item");
        ids.push(item.id);
    }

    // Force identical updated_at across all 3 rows to reproduce same-millisecond burst ingest
    db.conn
        .execute("UPDATE items SET updated_at = 1700000000000", [])
        .expect("tie updated_at");

    let evicted = db.enforce_retention(2, 500).expect("enforce retention");
    assert_eq!(evicted, 1);

    let remaining: HashSet<String> = db
        .list_item_summaries()
        .expect("list summaries")
        .into_iter()
        .map(|it| it.id)
        .collect();
    assert!(
        !remaining.contains(&ids[0]),
        "oldest row (id1) must be evicted on timestamp tie"
    );
    assert!(
        remaining.contains(&ids[1]),
        "newer row (id2) must be retained"
    );
    assert!(
        remaining.contains(&ids[2]),
        "newest row (id3) must be retained"
    );
}

#[test]
fn legacy_db_without_tags_json_works_in_read_only_and_migrates_cleanly() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_path = tmp.path().join("legacy_no_tags.db");
    {
        let conn = Connection::open(&db_path).expect("open raw sqlite");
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
            INSERT INTO blobs(sha256, compression, raw_size, data)
            VALUES ('abc123', 'none', 11, X'68656C6C6F20776F726C64');
            INSERT INTO items(
                id, kind, title, mime, raw_size, file_count, media_count,
                pinned, created_at, updated_at, preview_text, thumb_png,
                blob_sha256, manifest_json
            ) VALUES (
                'legacy-1', 'text', 'Legacy Prompt', 'text/plain', 11, 1, 0,
                0, 1000, 1000, 'hello world', NULL, 'abc123', '[]'
            );
            ",
        )
        .expect("seed legacy schema");
    }

    // Strictly read-only open before migration must succeed and return empty tags
    {
        let ro = RelayDb::open_read_only(&db_path).expect("open_read_only on legacy db");
        let summaries = ro.list_item_summaries().expect("list summaries");
        assert_eq!(summaries.len(), 1);
        assert_eq!(summaries[0].id, "legacy-1");
        assert!(summaries[0].tags.is_empty());
        let meta = ro.get_item_meta("legacy-1").expect("meta").expect("exists");
        assert!(meta.tags.is_empty());
        assert!(ro.search_item_ids("#work").expect("tag search").is_empty());
        assert_eq!(
            ro.search_item_ids("Legacy").expect("title search"),
            vec!["legacy-1"]
        );
    }

    // Normal open_path must auto-migrate tags_json without data loss
    {
        let mut rw = RelayDb::open_path(&db_path).expect("open_path migrates legacy db");
        let updated = rw
            .set_item_tags(
                "legacy-1",
                &[
                    "  Alpha  ".to_string(),
                    "".to_string(),
                    "alpha".to_string(),
                    "Project-X".to_string(),
                ],
            )
            .expect("set tags");
        assert_eq!(updated.tags, vec!["alpha", "project-x"]);
    }

    // Read-only open after migration sees migrated tags and supports #tag search
    {
        let ro = RelayDb::open_read_only(&db_path).expect("open_read_only after migration");
        let summaries = ro.list_item_summaries().expect("list summaries");
        assert_eq!(summaries[0].tags, vec!["alpha", "project-x"]);
        assert_eq!(
            ro.search_item_ids("#project-x").expect("#tag search"),
            vec!["legacy-1"]
        );
        assert_eq!(
            ro.search_item_ids("project-x").expect("tag name search"),
            vec!["legacy-1"]
        );
    }
}

#[test]
fn normalize_tags_and_rename_and_tag_search() {
    assert_eq!(
        normalize_tags(["  Work ", "WORK", "", "   ", "Rust-API", "work"]),
        vec!["work", "rust-api"]
    );

    let tmp = tempfile::tempdir().expect("tempdir");
    let mut db = RelayDb::open_path(tmp.path().join("tags_search.db")).expect("open db");

    let item1 = db
        .insert_item(NewItemInput {
            kind: ItemKind::Text,
            title: "SQL Helper".to_string(),
            mime: "text/plain".to_string(),
            raw_bytes: b"SELECT * FROM users".to_vec(),
            file_count: 1,
            media_count: 0,
            estimated_tokens: 6,
            preview_text: "SELECT * FROM users".to_string(),
            thumb_png: None,
            manifest: Vec::new(),
            unchecked_paths: Vec::new(),
        })
        .expect("insert item1");

    let item2 = db
        .insert_item(NewItemInput {
            kind: ItemKind::Text,
            title: "Deploy Checklist".to_string(),
            mime: "text/plain".to_string(),
            raw_bytes: b"kubectl apply -f prod.yaml".to_vec(),
            file_count: 1,
            media_count: 0,
            estimated_tokens: 8,
            preview_text: "kubectl apply -f prod.yaml".to_string(),
            thumb_png: None,
            manifest: Vec::new(),
            unchecked_paths: Vec::new(),
        })
        .expect("insert item2");

    db.set_item_tags(&item1.id, &["Backend".to_string(), "sql".to_string()])
        .expect("tag item1");
    db.set_item_tags(&item2.id, &["backend".to_string(), "ops".to_string()])
        .expect("tag item2");

    let renamed = db.rename_item(&item1.id, "  Users Query  ").expect("rename");
    assert_eq!(renamed.title, "Users Query");
    assert!(db.rename_item(&item1.id, "   ").is_err());

    // Single #tag filter
    let backend_hits = db.search_item_ids("#backend").expect("#backend");
    assert_eq!(backend_hits.len(), 2);

    // Multi #tag filter
    let multi_hits = db.search_item_ids("#backend #ops").expect("#backend #ops");
    assert_eq!(multi_hits, vec![item2.id.clone()]);

    // Combined #tag + free-text filter
    let combo_hits = db
        .search_item_ids("#backend users")
        .expect("#backend users");
    assert_eq!(combo_hits, vec![item1.id.clone()]);

    // Plain tag name search without '#'
    let plain_tag_hits = db.search_item_ids("ops").expect("plain tag search");
    assert_eq!(plain_tag_hits, vec![item2.id.clone()]);
}

#[test]
fn update_text_item_content_updates_blob_fts_secrets_and_gcs_orphan_blobs() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let mut db = RelayDb::open_path(tmp.path().join("edit_text.db")).expect("open db");

    let original_text = "Original prompt body with alpha_token_123";
    let item = db
        .insert_item(NewItemInput {
            kind: ItemKind::Text,
            title: "Prompt A".to_string(),
            mime: "text/plain".to_string(),
            raw_bytes: original_text.as_bytes().to_vec(),
            file_count: 1,
            media_count: 0,
            estimated_tokens: estimate_tokens(original_text),
            preview_text: original_text.to_string(),
            thumb_png: None,
            manifest: Vec::new(),
            unchecked_paths: Vec::new(),
        })
        .expect("insert text item");
    let old_sha = item.blob_sha256.clone();

    // 1. Edit text to introduce a secret and new FTS phrase
    let secret_text = "Updated prompt beta_unique_phrase with token ghp_Q7mK9vR2xP4nL8wZ3cF6yT5bH1jD0sA9uE4v";
    let edited = db
        .update_text_item_content(&item.id, secret_text, true)
        .expect("update with secret");
    assert_ne!(edited.blob_sha256, old_sha);
    assert_eq!(edited.raw_size, secret_text.len());
    assert_eq!(edited.estimated_tokens, estimate_tokens(secret_text));
    assert!(edited.updated_at >= item.updated_at);
    assert!(
        !edited.manifest.is_empty() && edited.manifest[0].secret_match_count > 0,
        "secret scanner must detect newly added secret"
    );
    assert!(
        !edited.unchecked_paths.is_empty(),
        "secret text must be excluded by default"
    );
    assert!(
        !edited
            .preview_text
            .contains("ghp_Q7mK9vR2xP4nL8wZ3cF6yT5bH1jD0sA9uE4v"),
        "preview_text must redact detected secrets"
    );

    // Old blob must have been garbage-collected
    assert!(
        db.get_blob_by_sha256(&old_sha).is_err(),
        "old unreferenced blob must be deleted by GC"
    );
    let stored_bytes = db.get_item_bytes(&item.id).expect("load updated bytes");
    assert_eq!(String::from_utf8(stored_bytes).unwrap(), secret_text);

    // FTS must match new text and NOT old text
    assert_eq!(
        db.search_item_ids("beta_unique_phrase")
            .expect("search new"),
        vec![item.id.clone()]
    );
    assert!(
        db.search_item_ids("alpha_token_123")
            .expect("search old")
            .is_empty(),
        "old FTS text must be removed"
    );

    // 2. Edit text again to remove the secret
    let clean_text = "Clean prompt gamma_clean_phrase without any credentials";
    let secret_sha = edited.blob_sha256.clone();
    let cleaned = db
        .update_text_item_content(&item.id, clean_text, true)
        .expect("update clean");
    assert!(
        cleaned.manifest.is_empty(),
        "manifest secret flags must clear"
    );
    assert!(
        cleaned.unchecked_paths.is_empty(),
        "unchecked_paths must clear"
    );
    assert_eq!(cleaned.preview_text, clean_text);
    assert!(
        db.get_blob_by_sha256(&secret_sha).is_err(),
        "previous secret blob must be GC'd"
    );
    assert_eq!(
        db.search_item_ids("gamma_clean_phrase")
            .expect("search clean"),
        vec![item.id.clone()]
    );

    // Non-text items must reject content update
    let img = db
        .insert_item(NewItemInput {
            kind: ItemKind::Image,
            title: "shot.png".to_string(),
            mime: "image/png".to_string(),
            raw_bytes: vec![0x89, 0x50, 0x4E, 0x47],
            file_count: 1,
            media_count: 1,
            estimated_tokens: 0,
            preview_text: String::new(),
            thumb_png: None,
            manifest: Vec::new(),
            unchecked_paths: Vec::new(),
        })
        .expect("insert image");
    assert!(db.update_text_item_content(&img.id, "nope", true).is_err());
}

#[test]
fn edit_item_inline_is_atomic_and_syncs_sensitive_text_manifest_on_title_only_rename() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_path = tmp.path().join("inline_atomic.db");
    let mut db = RelayDb::open_path(&db_path).expect("open db");

    // 1. Non-text item with Some(new_text) must fail atomically without partially renaming title
    let img = db
        .insert_item(NewItemInput {
            kind: ItemKind::Image,
            title: "original.png".to_string(),
            mime: "image/png".to_string(),
            raw_bytes: vec![0x89, 0x50, 0x4E, 0x47],
            file_count: 1,
            media_count: 1,
            estimated_tokens: 0,
            preview_text: String::new(),
            thumb_png: None,
            manifest: Vec::new(),
            unchecked_paths: Vec::new(),
        })
        .expect("insert image");
    assert!(
        db.edit_item_inline(&img.id, "renamed.png", Some("invalid body"), true)
            .is_err(),
        "non-text item must reject body update"
    );
    let after_fail = db.get_item_meta(&img.id).expect("get").expect("exists");
    assert_eq!(
        after_fail.title, "original.png",
        "failed edit_item_inline must not partially commit title rename"
    );

    // 2. Sensitive plain-text item renamed without body change must keep blob and sync manifest/unchecked paths
    let token = ["ghp_", "Q7mK9vR2xP4nL8wZ3cF6yT5bH1jD0sA9uE4v"].concat();
    let secret_body = format!("GITHUB_TOKEN={token}");
    let item = db
        .insert_item(NewItemInput {
            kind: ItemKind::Text,
            title: "Old Secret Title".to_string(),
            mime: "text/plain; charset=utf-8".to_string(),
            raw_bytes: secret_body.as_bytes().to_vec(),
            file_count: 1,
            media_count: 0,
            estimated_tokens: 10,
            preview_text: "old preview".to_string(),
            thumb_png: None,
            manifest: Vec::new(),
            unchecked_paths: Vec::new(),
        })
        .expect("insert text");
    let sensitive = db
        .edit_item_inline(&item.id, "Secret Note V1", Some(&secret_body), true)
        .expect("save sensitive text");
    assert_eq!(sensitive.manifest.len(), 1);
    assert_eq!(sensitive.manifest[0].path, "Secret Note V1");
    assert_eq!(
        sensitive.unchecked_paths,
        vec!["Secret Note V1".to_string()]
    );
    let original_sha = sensitive.blob_sha256.clone();

    let renamed_only = db
        .edit_item_inline(&item.id, "Secret Note V2", None, true)
        .expect("title-only rename");
    assert_eq!(renamed_only.title, "Secret Note V2");
    assert_eq!(
        renamed_only.blob_sha256, original_sha,
        "title-only rename must not rewrite blob"
    );
    assert_eq!(renamed_only.manifest.len(), 1);
    assert_eq!(
        renamed_only.manifest[0].path, "Secret Note V2",
        "manifest entry path must track renamed title"
    );
    assert_eq!(
        renamed_only.unchecked_paths,
        vec!["Secret Note V2".to_string()],
        "unchecked_paths must track renamed title"
    );
}
