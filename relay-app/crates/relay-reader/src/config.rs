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

fn default_mini_window_width() -> f32 {
    390.0
}

fn default_mini_window_height() -> f32 {
    580.0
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

fn default_global_hotkey() -> Option<String> {
    Some(relay_core::hotkey::DEFAULT_READER_HOTKEY.to_string())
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
    #[serde(default)]
    pub always_on_top: bool,
    #[serde(default)]
    pub mini_mode: bool,
    #[serde(default = "default_mini_window_width")]
    pub mini_window_width: f32,
    #[serde(default = "default_mini_window_height")]
    pub mini_window_height: f32,
    #[serde(default = "default_true")]
    pub minimize_to_tray: bool,
    #[serde(default = "default_global_hotkey")]
    pub global_hotkey: Option<String>,
    #[serde(default = "default_true")]
    pub direct_paste_on_enter: bool,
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
            always_on_top: false,
            mini_mode: false,
            mini_window_width: default_mini_window_width(),
            mini_window_height: default_mini_window_height(),
            minimize_to_tray: true,
            global_hotkey: default_global_hotkey(),
            direct_paste_on_enter: true,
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

    /// 常规偏好保存：先从磁盘读取最新的 `chrome_extension_ids` 并保留，避免主软件
    /// `clip-relay.exe` 并发写入的扩展 ID 被只读伴侣旧内存快照静默覆写清空。
    pub fn save_preserving_extension_ids(&self) -> Result<(), String> {
        self.save_to_preserving_extension_ids(&Self::config_path())
    }

    pub fn save_to_preserving_extension_ids(&self, path: &Path) -> Result<(), String> {
        let mut merged = self.clone();
        if path.exists() {
            let disk = Self::load_from(path);
            merged.chrome_extension_ids = disk.chrome_extension_ids;
        }
        merged.save_to(path)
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

    pub fn validated_db_path(&self) -> Result<PathBuf, String> {
        let path = self.resolved_db_path();
        validate_local_db_path(&path)
    }
}

/// 校验数据库路径必须为本机绝对路径，拒绝 UNC 网络路径、Windows 设备/扩展路径、相对路径及 `..` 遍历段。
pub fn validate_local_db_path(path: &Path) -> Result<PathBuf, String> {
    let raw = path.to_string_lossy();
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("数据库路径不能为空".to_string());
    }
    if trimmed.contains('\0') {
        return Err("数据库路径包含非法空字符".to_string());
    }

    // Reject Windows UNC paths (\\server\share, //server/share), device paths (\\.\, //./),
    // and verbatim/extended paths (\\?\, //?/), including mixed slash forms, on all platforms.
    let bytes = trimmed.as_bytes();
    if bytes.len() >= 2
        && (bytes[0] == b'\\' || bytes[0] == b'/')
        && (bytes[1] == b'\\' || bytes[1] == b'/')
    {
        return Err(format!("拒绝访问 UNC 或设备路径: {trimmed}"));
    }

    // Reject any `..` traversal segment in both platform-native components and backslash/slash splits.
    for comp in path.components() {
        if matches!(comp, std::path::Component::ParentDir) {
            return Err(format!("数据库路径不允许包含上级目录跳转 (..): {trimmed}"));
        }
        #[cfg(windows)]
        if let std::path::Component::Prefix(prefix) = comp {
            if !matches!(prefix.kind(), std::path::Prefix::Disk(_)) {
                return Err(format!("拒绝访问非本地磁盘前缀路径: {trimmed}"));
            }
        }
    }
    if trimmed
        .split(|c| c == '/' || c == '\\')
        .any(|seg| seg == "..")
    {
        return Err(format!("数据库路径不允许包含上级目录跳转 (..): {trimmed}"));
    }

    if !path.is_absolute() {
        return Err(format!("数据库路径必须为本地绝对路径: {trimmed}"));
    }

    Ok(PathBuf::from(trimmed))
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
        assert_eq!(
            loaded.global_hotkey.as_deref(),
            Some(relay_core::hotkey::DEFAULT_READER_HOTKEY)
        );
    }

    #[test]
    fn legacy_reader_config_without_hotkey_defaults_and_preserves_explicit_none() {
        let legacy_json = r#"{
            "theme_mode": "light",
            "minimize_to_tray": true
        }"#;
        let legacy: ReaderConfig =
            serde_json::from_str(legacy_json).expect("legacy reader config must deserialize");
        assert_eq!(
            legacy.global_hotkey.as_deref(),
            Some(relay_core::hotkey::DEFAULT_READER_HOTKEY)
        );
        assert!(legacy.direct_paste_on_enter);

        let disabled_json = r#"{
            "theme_mode": "light",
            "global_hotkey": null,
            "direct_paste_on_enter": false
        }"#;
        let disabled: ReaderConfig =
            serde_json::from_str(disabled_json).expect("disabled hotkey must deserialize");
        assert_eq!(disabled.global_hotkey, None);
        assert!(!disabled.direct_paste_on_enter);

        let custom_json = r#"{
            "theme_mode": "dark",
            "global_hotkey": "Ctrl+Shift+R"
        }"#;
        let custom: ReaderConfig =
            serde_json::from_str(custom_json).expect("custom hotkey must deserialize");
        assert_eq!(custom.global_hotkey.as_deref(), Some("Ctrl+Shift+R"));
    }

    #[test]
    fn validates_local_db_paths_and_rejects_unc_device_relative_and_traversal() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let valid_path = tmp.path().join("relay.db");
        assert_eq!(
            validate_local_db_path(&valid_path).expect("valid local absolute path"),
            valid_path
        );

        let rejected = [
            "",
            "   ",
            "relay.db",
            "./relay.db",
            "../relay.db",
            r"\\server\share\relay.db",
            "//server/share/relay.db",
            r"\/server\share\relay.db",
            r"\\.\pipe\ClipRelay_Reader_v1",
            r"\\?\C:\Users\alice\relay.db",
            r"\\?\UNC\server\share\relay.db",
            "//./pipe/foo",
            "//?/C:/relay.db",
            "/tmp/clip-relay/../other/relay.db",
            r"C:\Users\alice\..\bob\relay.db",
        ];

        for bad in rejected {
            assert!(
                validate_local_db_path(Path::new(bad)).is_err(),
                "expected path to be rejected: {bad:?}"
            );
        }
    }

    #[test]
    fn save_to_preserving_extension_ids_does_not_clobber_external_updates() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let cfg_path = tmp.path().join("reader-config.json");

        // 1. Reader starts with stale empty chrome_extension_ids in memory
        let mut stale_reader_cfg = ReaderConfig::default();
        stale_reader_cfg.chrome_extension_ids = Vec::new();
        stale_reader_cfg.save_to(&cfg_path).expect("save initial");

        // 2. Main app saves Chrome extension IDs to the shared reader-config.json
        let mut main_written = ReaderConfig::load_from(&cfg_path);
        let ext_id = "abcdefghijklmnopqrstuvwxyzabcdef".to_string();
        main_written.chrome_extension_ids = vec![ext_id.clone()];
        main_written.save_to(&cfg_path).expect("main saves ext ids");

        // 3. Reader toggles mini_mode / exits and saves via save_to_preserving_extension_ids
        stale_reader_cfg.mini_mode = true;
        stale_reader_cfg.theme_mode = "dark".to_string();
        stale_reader_cfg
            .save_to_preserving_extension_ids(&cfg_path)
            .expect("reader saves prefs");

        let reloaded = ReaderConfig::load_from(&cfg_path);
        assert!(reloaded.mini_mode);
        assert_eq!(reloaded.theme_mode, "dark");
        assert_eq!(
            reloaded.chrome_extension_ids,
            vec![ext_id],
            "reader preference save must preserve externally updated chrome_extension_ids"
        );
    }
}
