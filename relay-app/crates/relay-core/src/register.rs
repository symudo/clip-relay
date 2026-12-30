use directories::BaseDirs;
use serde::Serialize;
use std::path::{Path, PathBuf};

pub const NATIVE_HOST_NAME: &str = "io.cliprelay.reader";
pub const FIREFOX_EXTENSION_ID: &str = "clip-relay@symudo.github.io";

#[cfg(windows)]
pub const READER_EXE_NAME: &str = "clip-relay-reader.exe";
#[cfg(not(windows))]
pub const READER_EXE_NAME: &str = "clip-relay-reader";

#[derive(Debug, Clone, Serialize)]
struct ChromeHostManifest {
    name: &'static str,
    description: &'static str,
    path: String,
    #[serde(rename = "type")]
    host_type: &'static str,
    allowed_origins: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
struct FirefoxHostManifest {
    name: &'static str,
    description: &'static str,
    path: String,
    #[serde(rename = "type")]
    host_type: &'static str,
    allowed_extensions: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct RegistrationStatus {
    pub chrome_registered: bool,
    pub edge_registered: bool,
    pub firefox_registered: bool,
    pub chrome_manifest_path: PathBuf,
    pub firefox_manifest_path: PathBuf,
    pub registered_exe_path: Option<PathBuf>,
    pub chrome_origins_count: usize,
    pub exe_matches: bool,
}

impl RegistrationStatus {
    pub fn any_registered(&self) -> bool {
        self.chrome_registered || self.edge_registered || self.firefox_registered
    }
}

pub fn config_dir() -> PathBuf {
    if let Some(base) = BaseDirs::new() {
        return base.config_dir().join("clip-relay");
    }
    PathBuf::from("clip-relay")
}

pub fn reader_config_path() -> PathBuf {
    config_dir().join("reader-config.json")
}

pub fn chrome_manifest_path() -> PathBuf {
    chrome_manifest_path_in(&config_dir())
}

pub fn firefox_manifest_path() -> PathBuf {
    firefox_manifest_path_in(&config_dir())
}

pub fn chrome_manifest_path_in(dir: &Path) -> PathBuf {
    dir.join(format!("{NATIVE_HOST_NAME}.chrome.json"))
}

pub fn firefox_manifest_path_in(dir: &Path) -> PathBuf {
    dir.join(format!("{NATIVE_HOST_NAME}.firefox.json"))
}

/// Returns the expected path of the sibling `clip-relay-reader` executable given any executable
/// inside the ClipRelay installation directory (either `clip-relay` or `clip-relay-reader`).
pub fn expected_reader_exe_from(current_exe: &Path) -> PathBuf {
    if let Some(file_name) = current_exe.file_name().and_then(|s| s.to_str()) {
        if file_name.eq_ignore_ascii_case("clip-relay-reader.exe")
            || file_name.eq_ignore_ascii_case("clip-relay-reader")
        {
            return current_exe.to_path_buf();
        }
    }
    if let Some(parent) = current_exe.parent() {
        return parent.join(READER_EXE_NAME);
    }
    PathBuf::from(READER_EXE_NAME)
}

/// Resolves the sibling `clip-relay-reader` executable if it exists on disk.
pub fn resolve_reader_exe_from(current_exe: &Path) -> Option<PathBuf> {
    let candidate = expected_reader_exe_from(current_exe);
    if candidate.is_file() {
        return Some(candidate);
    }
    #[cfg(not(windows))]
    {
        if let Some(parent) = current_exe.parent() {
            let win_sibling = parent.join("clip-relay-reader.exe");
            if win_sibling.is_file() {
                return Some(win_sibling);
            }
        }
    }
    None
}

pub fn resolve_reader_exe() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    resolve_reader_exe_from(&exe)
}

pub fn expected_reader_exe() -> PathBuf {
    std::env::current_exe()
        .map(|exe| expected_reader_exe_from(&exe))
        .unwrap_or_else(|_| PathBuf::from(READER_EXE_NAME))
}

/// Parse user-entered Chrome/Edge extension IDs (comma, semicolon, whitespace, or full
/// `chrome-extension://<id>/` URLs).
pub fn parse_chrome_extension_ids(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    for part in raw.split(|c: char| c == ',' || c == ';' || c.is_whitespace()) {
        let mut s = part.trim().to_ascii_lowercase();
        if let Some(rest) = s.strip_prefix("chrome-extension://") {
            s = rest.trim_end_matches('/').to_string();
        }
        if let Some(rest) = s.strip_prefix("extension://") {
            s = rest.trim_end_matches('/').to_string();
        }
        let s = s.trim_matches('/');
        if is_valid_chrome_extension_id(s) && !out.iter().any(|x| x == s) {
            out.push(s.to_string());
        }
    }
    out
}

pub fn is_valid_chrome_extension_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| (b'a'..=b'p').contains(&b))
}

/// Read saved `chrome_extension_ids` from the shared `reader-config.json` file.
pub fn load_saved_chrome_extension_ids() -> Vec<String> {
    load_saved_chrome_extension_ids_from(&reader_config_path())
}

pub fn load_saved_chrome_extension_ids_from(path: &Path) -> Vec<String> {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return Vec::new();
    };
    val.get("chrome_extension_ids")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str())
                .filter(|s| is_valid_chrome_extension_id(s))
                .map(|s| s.to_string())
                .collect()
        })
        .unwrap_or_default()
}

/// Persist `chrome_extension_ids` into the shared `reader-config.json` without overwriting
/// unrelated reader preferences.
pub fn save_chrome_extension_ids(ids: &[String]) -> Result<(), String> {
    save_chrome_extension_ids_to(&reader_config_path(), ids)
}

pub fn save_chrome_extension_ids_to(path: &Path, ids: &[String]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("无法创建配置目录: {e}"))?;
    }
    let mut obj = std::fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();

    obj.insert(
        "chrome_extension_ids".to_string(),
        serde_json::Value::Array(
            ids.iter()
                .map(|id| serde_json::Value::String(id.clone()))
                .collect(),
        ),
    );

    let json = serde_json::to_string_pretty(&serde_json::Value::Object(obj))
        .map_err(|e| format!("无法保存浏览器配对配置: {e}"))?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, &json).map_err(|e| format!("写入临时配置失败: {e}"))?;
    if std::fs::rename(&tmp, path).is_err() {
        let _ = std::fs::remove_file(&tmp);
        std::fs::write(path, &json).map_err(|e| format!("写入配置失败: {e}"))?;
    }
    Ok(())
}

fn build_chrome_manifest(exe_path: &Path, chrome_ids: &[String]) -> ChromeHostManifest {
    let allowed_origins = chrome_ids
        .iter()
        .map(|id| format!("chrome-extension://{id}/"))
        .collect();
    ChromeHostManifest {
        name: NATIVE_HOST_NAME,
        description: "ClipRelay Reader — Read-only SQLite viewer & Native Messaging bridge",
        path: exe_path.to_string_lossy().into_owned(),
        host_type: "stdio",
        allowed_origins,
    }
}

fn build_firefox_manifest(exe_path: &Path) -> FirefoxHostManifest {
    FirefoxHostManifest {
        name: NATIVE_HOST_NAME,
        description: "ClipRelay Reader — Read-only SQLite viewer & Native Messaging bridge",
        path: exe_path.to_string_lossy().into_owned(),
        host_type: "stdio",
        allowed_extensions: vec![FIREFOX_EXTENSION_ID.to_string()],
    }
}

#[cfg(windows)]
mod win_reg {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegOpenKeyExW, RegQueryValueExW,
        RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_OPTION_NON_VOLATILE,
        REG_SZ,
    };

    pub const CHROME_SUBKEY: &str =
        "Software\\Google\\Chrome\\NativeMessagingHosts\\io.cliprelay.reader";
    pub const EDGE_SUBKEY: &str =
        "Software\\Microsoft\\Edge\\NativeMessagingHosts\\io.cliprelay.reader";
    pub const FIREFOX_SUBKEY: &str =
        "Software\\Mozilla\\NativeMessagingHosts\\io.cliprelay.reader";

    fn wide(s: &str) -> Vec<u16> {
        OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
    }

    pub fn set_default_string(subkey: &str, value: &str) -> Result<(), String> {
        let subkey_w = wide(subkey);
        let mut hkey: HKEY = null_mut();
        let rc = unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                subkey_w.as_ptr(),
                0,
                null(),
                REG_OPTION_NON_VOLATILE,
                KEY_WRITE,
                null(),
                &mut hkey,
                null_mut(),
            )
        };
        if rc != ERROR_SUCCESS {
            return Err(format!("写入当前用户浏览器连接配置失败 (code={rc})"));
        }

        let val_w = wide(value);
        let byte_len = (val_w.len() * std::mem::size_of::<u16>()) as u32;
        let set_rc = unsafe {
            RegSetValueExW(
                hkey,
                null(),
                0,
                REG_SZ,
                val_w.as_ptr() as *const u8,
                byte_len,
            )
        };
        unsafe {
            RegCloseKey(hkey);
        }
        if set_rc != ERROR_SUCCESS {
            return Err(format!("保存当前用户浏览器连接配置失败 (code={set_rc})"));
        }
        Ok(())
    }

    pub fn read_default_string(subkey: &str) -> Option<String> {
        let subkey_w = wide(subkey);
        let mut hkey: HKEY = null_mut();
        let rc = unsafe {
            RegOpenKeyExW(HKEY_CURRENT_USER, subkey_w.as_ptr(), 0, KEY_READ, &mut hkey)
        };
        if rc != ERROR_SUCCESS {
            return None;
        }
        let mut reg_type: u32 = 0;
        let mut byte_len: u32 = 0;
        let q1 = unsafe {
            RegQueryValueExW(
                hkey,
                null(),
                null_mut(),
                &mut reg_type,
                null_mut(),
                &mut byte_len,
            )
        };
        if q1 != ERROR_SUCCESS || byte_len == 0 {
            unsafe {
                RegCloseKey(hkey);
            }
            return None;
        }
        let mut buf = vec![0u16; (byte_len as usize + 1) / 2];
        let q2 = unsafe {
            RegQueryValueExW(
                hkey,
                null(),
                null_mut(),
                &mut reg_type,
                buf.as_mut_ptr() as *mut u8,
                &mut byte_len,
            )
        };
        unsafe {
            RegCloseKey(hkey);
        }
        if q2 != ERROR_SUCCESS {
            return None;
        }
        while buf.last() == Some(&0) {
            buf.pop();
        }
        Some(String::from_utf16_lossy(&buf))
    }

    pub fn delete_key(subkey: &str) {
        let subkey_w = wide(subkey);
        unsafe {
            let _ = RegDeleteTreeW(HKEY_CURRENT_USER, subkey_w.as_ptr());
        }
    }
}

pub fn inspect_registration_status(target_exe: &Path) -> RegistrationStatus {
    #[allow(unused_mut)]
    let mut status = inspect_manifests_in_dir(&config_dir(), target_exe);

    #[cfg(windows)]
    {
        if let Some(v) = win_reg::read_default_string(win_reg::CHROME_SUBKEY) {
            status.chrome_registered = Path::new(&v).exists();
        }
        if let Some(v) = win_reg::read_default_string(win_reg::EDGE_SUBKEY) {
            status.edge_registered = Path::new(&v).exists();
        }
        if let Some(v) = win_reg::read_default_string(win_reg::FIREFOX_SUBKEY) {
            status.firefox_registered = Path::new(&v).exists();
        }
    }

    status
}

pub fn inspect_manifests_in_dir(dir: &Path, target_exe: &Path) -> RegistrationStatus {
    let chrome_path = chrome_manifest_path_in(dir);
    let firefox_path = firefox_manifest_path_in(dir);

    let mut status = RegistrationStatus {
        chrome_registered: false,
        edge_registered: false,
        firefox_registered: false,
        chrome_manifest_path: chrome_path.clone(),
        firefox_manifest_path: firefox_path.clone(),
        registered_exe_path: None,
        chrome_origins_count: 0,
        exe_matches: false,
    };

    if let Ok(raw) = std::fs::read_to_string(&chrome_path) {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) {
            if let Some(arr) = v.get("allowed_origins").and_then(|x| x.as_array()) {
                status.chrome_origins_count = arr.len();
            }
            if let Some(p) = v.get("path").and_then(|x| x.as_str()) {
                status.registered_exe_path = Some(PathBuf::from(p));
                status.exe_matches = Path::new(p) == target_exe;
            }
        }
    } else if let Ok(raw) = std::fs::read_to_string(&firefox_path) {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) {
            if let Some(p) = v.get("path").and_then(|x| x.as_str()) {
                status.registered_exe_path = Some(PathBuf::from(p));
                status.exe_matches = Path::new(p) == target_exe;
            }
        }
    }

    status
}

/// Write browser connection manifests and register under the current user scope (no admin required).
/// Returns a plain-language summary message for UI toasts.
pub fn register_native_host(exe_path: &Path, chrome_ids: &[String]) -> Result<String, String> {
    register_native_host_in_dir(&config_dir(), exe_path, chrome_ids, true)
}

fn register_native_host_in_dir(
    dir: &Path,
    exe_path: &Path,
    chrome_ids: &[String],
    #[allow(unused_variables)] write_os_registry: bool,
) -> Result<String, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("无法创建浏览器连接配置目录: {e}"))?;

    let ff_path = firefox_manifest_path_in(dir);
    let ff_manifest = build_firefox_manifest(exe_path);
    let ff_json = serde_json::to_string_pretty(&ff_manifest)
        .map_err(|e| format!("生成 Firefox 连接配置失败: {e}"))?;
    std::fs::write(&ff_path, ff_json).map_err(|e| format!("保存 Firefox 连接配置失败: {e}"))?;

    #[allow(unused_mut)]
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut registered: Vec<&'static str> = Vec::new();

    #[cfg(windows)]
    if write_os_registry {
        win_reg::set_default_string(win_reg::FIREFOX_SUBKEY, &ff_path.to_string_lossy())?;
        registered.push("Firefox");
    }

    if !chrome_ids.is_empty() {
        let ch_path = chrome_manifest_path_in(dir);
        let ch_manifest = build_chrome_manifest(exe_path, chrome_ids);
        let ch_json = serde_json::to_string_pretty(&ch_manifest)
            .map_err(|e| format!("生成 Chrome / Edge 连接配置失败: {e}"))?;
        std::fs::write(&ch_path, ch_json)
            .map_err(|e| format!("保存 Chrome / Edge 连接配置失败: {e}"))?;

        #[cfg(windows)]
        if write_os_registry {
            win_reg::set_default_string(win_reg::CHROME_SUBKEY, &ch_path.to_string_lossy())?;
            win_reg::set_default_string(win_reg::EDGE_SUBKEY, &ch_path.to_string_lossy())?;
            registered.push("Chrome");
            registered.push("Edge");
        }
    } else {
        return Ok(format!(
            "已完成 {} 浏览器连接；如需连接 Chrome / Edge，请粘贴浏览器 ID 后再次点击「连接浏览器」",
            if registered.is_empty() {
                "Firefox".to_string()
            } else {
                registered.join(" / ")
            }
        ));
    }

    Ok(format!(
        "已为当前用户连接浏览器扩展（{}），已配对 {} 个 Chrome / Edge 扩展",
        if registered.is_empty() {
            "Chrome / Edge / Firefox".to_string()
        } else {
            registered.join(" + ")
        },
        chrome_ids.len()
    ))
}

pub fn unregister_native_host() -> Result<String, String> {
    unregister_native_host_in_dir(&config_dir(), true)
}

fn unregister_native_host_in_dir(
    dir: &Path,
    #[allow(unused_variables)] write_os_registry: bool,
) -> Result<String, String> {
    let _ = std::fs::remove_file(chrome_manifest_path_in(dir));
    let _ = std::fs::remove_file(firefox_manifest_path_in(dir));
    #[cfg(windows)]
    if write_os_registry {
        win_reg::delete_key(win_reg::CHROME_SUBKEY);
        win_reg::delete_key(win_reg::EDGE_SUBKEY);
        win_reg::delete_key(win_reg::FIREFOX_SUBKEY);
    }
    Ok("已断开当前用户的浏览器连接配置".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_valid_chrome_and_firefox_manifests() {
        let exe = Path::new(r"C:\Tools\clip-relay-reader.exe");
        let ch = build_chrome_manifest(exe, &["aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string()]);
        let ch_json = serde_json::to_value(&ch).unwrap();
        assert_eq!(ch_json["name"], NATIVE_HOST_NAME);
        assert_eq!(ch_json["type"], "stdio");
        assert_eq!(
            ch_json["allowed_origins"][0],
            "chrome-extension://aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/"
        );

        let ff = build_firefox_manifest(exe);
        let ff_json = serde_json::to_value(&ff).unwrap();
        assert_eq!(ff_json["allowed_extensions"][0], FIREFOX_EXTENSION_ID);
    }

    #[test]
    fn resolves_sibling_reader_executable() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let main_exe = tmp.path().join("clip-relay.exe");
        let reader_exe = tmp.path().join(READER_EXE_NAME);
        std::fs::write(&main_exe, b"main").unwrap();
        assert!(resolve_reader_exe_from(&main_exe).is_none());

        std::fs::write(&reader_exe, b"reader").unwrap();
        assert_eq!(resolve_reader_exe_from(&main_exe), Some(reader_exe.clone()));
        assert_eq!(resolve_reader_exe_from(&reader_exe), Some(reader_exe));
    }

    #[test]
    fn detects_stale_host_path_and_returns_plain_language_toasts() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let old_exe = tmp.path().join("old").join(READER_EXE_NAME);
        let new_exe = tmp.path().join("new").join(READER_EXE_NAME);
        let ids = vec!["aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string()];

        let reg_msg = register_native_host_in_dir(tmp.path(), &old_exe, &ids, false).unwrap();
        assert!(!reg_msg.contains("HKCU"));
        assert!(!reg_msg.contains("Native Messaging"));

        let matching = inspect_manifests_in_dir(tmp.path(), &old_exe);
        assert!(matching.exe_matches);
        assert_eq!(matching.chrome_origins_count, 1);
        assert_eq!(matching.registered_exe_path, Some(old_exe.clone()));

        let stale = inspect_manifests_in_dir(tmp.path(), &new_exe);
        assert!(!stale.exe_matches);
        assert_eq!(stale.registered_exe_path, Some(old_exe));

        let repair_msg = register_native_host_in_dir(tmp.path(), &new_exe, &ids, false).unwrap();
        assert!(!repair_msg.contains("HKCU"));
        let repaired = inspect_manifests_in_dir(tmp.path(), &new_exe);
        assert!(repaired.exe_matches);

        let unreg_msg = unregister_native_host_in_dir(tmp.path(), false).unwrap();
        assert!(!unreg_msg.contains("HKCU"));
        assert!(!unreg_msg.contains("Native Messaging"));
    }

    #[test]
    fn syncs_chrome_extension_ids_without_clobbering_reader_config() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let cfg_path = tmp.path().join("reader-config.json");
        std::fs::write(
            &cfg_path,
            r#"{"theme_mode":"dark","auto_refresh":false,"chrome_extension_ids":[]}"#,
        )
        .unwrap();

        let ids = parse_chrome_extension_ids(
            "chrome-extension://aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/, bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
        );
        save_chrome_extension_ids_to(&cfg_path, &ids).unwrap();

        let loaded_ids = load_saved_chrome_extension_ids_from(&cfg_path);
        assert_eq!(loaded_ids, ids);

        let raw: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&cfg_path).unwrap()).unwrap();
        assert_eq!(raw["theme_mode"], "dark");
        assert_eq!(raw["auto_refresh"], false);
    }
}
