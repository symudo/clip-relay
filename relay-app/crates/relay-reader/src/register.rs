use crate::config::ReaderConfig;
use serde::Serialize;
use std::path::{Path, PathBuf};

pub const NATIVE_HOST_NAME: &str = "io.cliprelay.reader";
pub const FIREFOX_EXTENSION_ID: &str = "clip-relay@symudo.github.io";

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
    pub chrome_origins_count: usize,
    pub exe_matches: bool,
}

pub fn chrome_manifest_path() -> PathBuf {
    ReaderConfig::config_dir().join(format!("{NATIVE_HOST_NAME}.chrome.json"))
}

pub fn firefox_manifest_path() -> PathBuf {
    ReaderConfig::config_dir().join(format!("{NATIVE_HOST_NAME}.firefox.json"))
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
            return Err(format!("创建 HKCU\\{subkey} 失败 (code={rc})"));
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
            return Err(format!("写入 HKCU\\{subkey} 默认值失败 (code={set_rc})"));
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

pub fn inspect_registration_status(current_exe: &Path) -> RegistrationStatus {
    let chrome_path = chrome_manifest_path();
    let firefox_path = firefox_manifest_path();

    let mut status = RegistrationStatus {
        chrome_registered: false,
        edge_registered: false,
        firefox_registered: false,
        chrome_manifest_path: chrome_path.clone(),
        firefox_manifest_path: firefox_path.clone(),
        chrome_origins_count: 0,
        exe_matches: false,
    };

    if let Ok(raw) = std::fs::read_to_string(&chrome_path) {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) {
            if let Some(arr) = v.get("allowed_origins").and_then(|x| x.as_array()) {
                status.chrome_origins_count = arr.len();
            }
            if let Some(p) = v.get("path").and_then(|x| x.as_str()) {
                status.exe_matches = Path::new(p) == current_exe;
            }
        }
    } else if let Ok(raw) = std::fs::read_to_string(&firefox_path) {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) {
            if let Some(p) = v.get("path").and_then(|x| x.as_str()) {
                status.exe_matches = Path::new(p) == current_exe;
            }
        }
    }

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

/// 写入 Native Messaging 清单并注册到 HKCU（零管理员权限）。
/// 返回可读汇总文案。
pub fn register_native_host(exe_path: &Path, chrome_ids: &[String]) -> Result<String, String> {
    let dir = ReaderConfig::config_dir();
    std::fs::create_dir_all(&dir)
        .map_err(|e| format!("创建清单目录失败 {}: {e}", dir.display()))?;

    let ff_path = firefox_manifest_path();
    let ff_manifest = build_firefox_manifest(exe_path);
    let ff_json = serde_json::to_string_pretty(&ff_manifest)
        .map_err(|e| format!("序列化 Firefox 清单失败: {e}"))?;
    std::fs::write(&ff_path, ff_json).map_err(|e| format!("写入 Firefox 清单失败: {e}"))?;

    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut registered: Vec<&'static str> = Vec::new();

    #[cfg(windows)]
    {
        win_reg::set_default_string(win_reg::FIREFOX_SUBKEY, &ff_path.to_string_lossy())?;
        registered.push("Firefox");
    }

    if !chrome_ids.is_empty() {
        let ch_path = chrome_manifest_path();
        let ch_manifest = build_chrome_manifest(exe_path, chrome_ids);
        let ch_json = serde_json::to_string_pretty(&ch_manifest)
            .map_err(|e| format!("序列化 Chrome/Edge 清单失败: {e}"))?;
        std::fs::write(&ch_path, ch_json)
            .map_err(|e| format!("写入 Chrome/Edge 清单失败: {e}"))?;

        #[cfg(windows)]
        {
            win_reg::set_default_string(win_reg::CHROME_SUBKEY, &ch_path.to_string_lossy())?;
            win_reg::set_default_string(win_reg::EDGE_SUBKEY, &ch_path.to_string_lossy())?;
            registered.push("Chrome");
            registered.push("Edge");
        }
    } else {
        return Ok(format!(
            "已完成 {} 注册；如需支持 Chrome/Edge，请先在下方粘贴扩展 ID 后再次点击注册",
            if registered.is_empty() {
                "清单生成".to_string()
            } else {
                registered.join(" / ")
            }
        ));
    }

    Ok(format!(
        "已通过 HKCU 免管理员权限注册 Native Messaging 宿主（{}），绑定 {} 个 Chrome/Edge 扩展 ID",
        if registered.is_empty() {
            "清单已写入".to_string()
        } else {
            registered.join(" + ")
        },
        chrome_ids.len()
    ))
}

pub fn unregister_native_host() -> Result<String, String> {
    let _ = std::fs::remove_file(chrome_manifest_path());
    let _ = std::fs::remove_file(firefox_manifest_path());
    #[cfg(windows)]
    {
        win_reg::delete_key(win_reg::CHROME_SUBKEY);
        win_reg::delete_key(win_reg::EDGE_SUBKEY);
        win_reg::delete_key(win_reg::FIREFOX_SUBKEY);
    }
    Ok("已卸载本机 HKCU Native Messaging 宿主注册与清单文件".to_string())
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
}
