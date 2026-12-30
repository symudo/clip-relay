use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub use relay_core::register::parse_chrome_extension_ids;

fn default_theme_mode() -> String {
    "system".to_string()
}

fn default_font_scale_preset() -> String {
    "standard".to_string()
}

fn default_true() -> bool {
    true
}

fn default_window_width() -> f32 {
    1080.0
}

fn default_window_height() -> f32 {
    720.0
}

fn default_sidebar_width() -> f32 {
    216.0
}

fn default_chunk_size_mb() -> usize {
    6
}

fn default_max_archive_mb() -> usize {
    500
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReaderConfig {
    #[serde(default)]
    pub db_path: Option<String>,
    #[serde(default = "default_theme_mode")]
    pub theme_mode: String,
    #[serde(default = "default_font_scale_preset")]
    pub font_scale_preset: String,
    #[serde(default = "default_true")]
    pub auto_refresh: bool,
    #[serde(default = "default_window_width")]
    pub window_width: f32,
    #[serde(default = "default_window_height")]
    pub window_height: f32,
    #[serde(default = "default_sidebar_width")]
    pub sidebar_width: f32,
    #[serde(default)]
    pub chrome_extension_ids: Vec<String>,
    #[serde(default = "default_chunk_size_mb")]
    pub chunk_size_mb: usize,
    #[serde(default = "default_max_archive_mb")]
    pub max_archive_mb: usize,
    #[serde(default)]
    pub preview_word_wrap: bool,
}

impl Default for ReaderConfig {
    fn default() -> Self {
        Self {
            db_path: None,
            theme_mode: default_theme_mode(),
            font_scale_preset: default_font_scale_preset(),
            auto_refresh: true,
            window_width: default_window_width(),
            window_height: default_window_height(),
            sidebar_width: default_sidebar_width(),
            chrome_extension_ids: Vec::new(),
            chunk_size_mb: default_chunk_size_mb(),
            max_archive_mb: default_max_archive_mb(),
            preview_word_wrap: false,
        }
    }
}

impl ReaderConfig {
    pub fn config_dir() -> PathBuf {
        relay_core::register::config_dir()
    }

    pub fn config_path() -> PathBuf {
        Self::config_dir().join("reader-config.json")
    }

    pub fn load() -> Self {
        Self::load_from(&Self::config_path())
    }

    pub fn load_from(path: &Path) -> Self {
        let Ok(raw) = std::fs::read_to_string(path) else {
            return Self::default();
        };
        serde_json::from_str(&raw).unwrap_or_default()
    }

    pub fn save(&self) -> Result<(), String> {
        self.save_to(&Self::config_path())
    }

    pub fn save_to(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("创建配置目录失败 {}: {e}", parent.display()))?;
        }
        let json =
            serde_json::to_string_pretty(self).map_err(|e| format!("序列化配置失败: {e}"))?;
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, &json).map_err(|e| format!("写入临时配置失败: {e}"))?;
        if std::fs::rename(&tmp, path).is_err() {
            let _ = std::fs::remove_file(&tmp);
            std::fs::write(path, &json).map_err(|e| format!("写入配置失败: {e}"))?;
        }
        Ok(())
    }

    pub fn resolved_db_path(&self) -> PathBuf {
        if let Some(custom) = &self.db_path {
            let trimmed = custom.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed);
            }
        }
        relay_core::storage::default_db_path()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrips_config_and_parses_extension_ids() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let path = tmp.path().join("reader-config.json");
        let mut cfg = ReaderConfig::default();
        cfg.theme_mode = "dark".to_string();
        cfg.chrome_extension_ids = parse_chrome_extension_ids(
            "chrome-extension://aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/, bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb invalid_id",
        );
        assert_eq!(cfg.chrome_extension_ids.len(), 2);
        cfg.save_to(&path).expect("save");
        let loaded = ReaderConfig::load_from(&path);
        assert_eq!(loaded.theme_mode, "dark");
        assert_eq!(loaded.chrome_extension_ids, cfg.chrome_extension_ids);
    }
}
