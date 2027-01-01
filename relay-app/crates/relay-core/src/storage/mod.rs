mod items;
mod models;
mod retention;
mod schema;
mod search;
mod settings;

pub use models::{
    ItemBlobRef, ItemKind, NewItemInput, RelayItemMeta, RelayItemSummary, StorageStats,
    DEFAULT_CHUNK_SIZE_MB, DEFAULT_MAX_ARCHIVE_MB, DEFAULT_MAX_ITEMS, DEFAULT_MAX_TOTAL_MB,
};
pub use settings::{default_excluded_apps, RelaySettings};

use directories::BaseDirs;
use rusqlite::Connection;
use std::path::PathBuf;

pub fn default_db_path() -> PathBuf {
    if let Some(base) = BaseDirs::new() {
        // On Windows BaseDirs::config_dir() resolves to %APPDATA% (Roaming), matching C:\Users\<user>\AppData\Roaming\clip-relay\relay.db
        return base.config_dir().join("clip-relay").join("relay.db");
    }
    PathBuf::from("clip-relay").join("relay.db")
}

pub struct RelayDb {
    conn: Connection,
    path: PathBuf,
    has_estimated_tokens_col: bool,
    has_unchecked_json_col: bool,
    has_blob_stored_size_col: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::params;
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

        updated.global_hotkey = Some("Ctrl+Shift+K".to_string());
        updated.excluded_apps.clear();
        db.save_settings(&updated).expect("save empty excluded_apps");
        let reloaded_empty = db.load_settings();
        assert!(reloaded_empty.excluded_apps.is_empty());
        assert_eq!(
            reloaded_empty.global_hotkey.as_deref(),
            Some("Ctrl+Shift+K")
        );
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
        assert!(!remaining.contains(&ids[0]), "oldest row (id1) must be evicted on timestamp tie");
        assert!(remaining.contains(&ids[1]), "newer row (id2) must be retained");
        assert!(remaining.contains(&ids[2]), "newest row (id3) must be retained");
    }
}
