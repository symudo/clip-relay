mod editing;
mod items;
mod models;
mod retention;
mod schema;
mod search;
mod settings;
mod tags;

#[cfg(test)]
mod tests;

pub use models::{
    ItemBlobRef, ItemKind, NewItemInput, PaginatedItemSummaries, RelayItemMeta, RelayItemSummary,
    StorageStats, DEFAULT_CHUNK_SIZE_MB, DEFAULT_MAX_ARCHIVE_MB, DEFAULT_MAX_ITEMS,
    DEFAULT_MAX_TOTAL_MB,
};
pub use settings::{default_excluded_apps, RelaySettings};
pub use tags::{item_matches_query_fallback, normalize_tags, parse_search_query_tokens};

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
    has_tags_json_col: bool,
    has_blob_stored_size_col: bool,
}
