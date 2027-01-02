use super::models::{
    DEFAULT_CHUNK_SIZE_MB, DEFAULT_MAX_ARCHIVE_MB, DEFAULT_MAX_ITEMS, DEFAULT_MAX_TOTAL_MB,
};
use super::RelayDb;
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};

fn default_sidebar_width() -> f32 {
    318.0
}

fn default_tree_pane_height() -> f32 {
    248.0
}

fn default_font_scale_preset() -> String {
    "standard".to_string()
}

fn default_respect_privacy_formats() -> bool {
    true
}

pub fn default_excluded_apps() -> Vec<String> {
    vec![
        "1password.exe".to_string(),
        "bitwarden.exe".to_string(),
        "keepass.exe".to_string(),
        "keepassxc.exe".to_string(),
        "lastpass.exe".to_string(),
        "dashlane.exe".to_string(),
        "enpass.exe".to_string(),
    ]
}

fn default_minimize_to_tray() -> bool {
    true
}

fn default_global_hotkey() -> Option<String> {
    Some(crate::hotkey::DEFAULT_RELAY_HOTKEY.to_string())
}

fn default_direct_paste_on_enter() -> bool {
    false
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RelaySettings {
    pub dark_mode: bool,
    #[serde(default)]
    pub theme_mode: Option<String>,
    pub auto_capture: bool,
    pub always_on_top: bool,
    #[serde(default = "default_minimize_to_tray")]
    pub minimize_to_tray: bool,
    #[serde(default = "default_global_hotkey")]
    pub global_hotkey: Option<String>,
    #[serde(default = "default_direct_paste_on_enter")]
    pub direct_paste_on_enter: bool,
    pub max_items: usize,
    pub max_total_mb: usize,
    pub max_archive_mb: usize,
    pub chunk_size_mb: usize,
    pub exclude_sensitive_by_default: bool,
    #[serde(default = "default_respect_privacy_formats")]
    pub respect_privacy_formats: bool,
    #[serde(default = "default_excluded_apps")]
    pub excluded_apps: Vec<String>,
    pub window_width: f32,
    pub window_height: f32,
    #[serde(default = "default_sidebar_width")]
    pub sidebar_width: f32,
    #[serde(default = "default_tree_pane_height")]
    pub tree_pane_height: f32,
    #[serde(default)]
    pub preview_word_wrap: bool,
    #[serde(default = "default_font_scale_preset")]
    pub font_scale_preset: String,
    pub filter_kind: String,
    pub selected_item_id: Option<String>,
}

impl Default for RelaySettings {
    fn default() -> Self {
        Self {
            dark_mode: true,
            theme_mode: None,
            auto_capture: false,
            always_on_top: false,
            minimize_to_tray: default_minimize_to_tray(),
            global_hotkey: default_global_hotkey(),
            direct_paste_on_enter: default_direct_paste_on_enter(),
            max_items: DEFAULT_MAX_ITEMS,
            max_total_mb: DEFAULT_MAX_TOTAL_MB,
            max_archive_mb: DEFAULT_MAX_ARCHIVE_MB,
            chunk_size_mb: DEFAULT_CHUNK_SIZE_MB,
            exclude_sensitive_by_default: true,
            respect_privacy_formats: default_respect_privacy_formats(),
            excluded_apps: default_excluded_apps(),
            window_width: 960.0,
            window_height: 660.0,
            sidebar_width: default_sidebar_width(),
            tree_pane_height: default_tree_pane_height(),
            preview_word_wrap: false,
            font_scale_preset: default_font_scale_preset(),
            filter_kind: "all".to_string(),
            selected_item_id: None,
        }
    }
}

impl RelayDb {
    pub fn load_settings(&self) -> RelaySettings {
        let raw: Option<String> = self
            .conn
            .query_row(
                "SELECT value FROM app_state WHERE key = 'settings_v1'",
                [],
                |row| row.get(0),
            )
            .optional()
            .unwrap_or(None);
        raw.and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save_settings(&self, settings: &RelaySettings) -> Result<(), String> {
        let json = serde_json::to_string(settings).map_err(|e| format!("Serialize settings: {e}"))?;
        self.conn
            .execute(
                "INSERT INTO app_state(key, value) VALUES ('settings_v1', ?1)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![json],
            )
            .map_err(|e| format!("Save settings failed: {e}"))?;
        Ok(())
    }
}
