use relay_core::storage::{RelayDb, RelayItemSummary, StorageStats};
use relay_core::protocol::ActiveArchiveCache;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FileStamp {
    pub exists: bool,
    pub len: u64,
    pub modified_nanos: u128,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DbFingerprint {
    pub db: FileStamp,
    pub wal: FileStamp,
}

fn stamp_file(path: &Path) -> FileStamp {
    match std::fs::metadata(path) {
        Ok(meta) => {
            let modified_nanos = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            FileStamp {
                exists: true,
                len: meta.len(),
                modified_nanos,
            }
        }
        Err(_) => FileStamp::default(),
    }
}

pub fn fingerprint_db(db_path: &Path) -> DbFingerprint {
    let mut wal_os = db_path.as_os_str().to_os_string();
    wal_os.push("-wal");
    let wal_path = PathBuf::from(wal_os);
    DbFingerprint {
        db: stamp_file(db_path),
        wal: stamp_file(&wal_path),
    }
}

#[derive(Debug, Clone)]
pub struct DbSnapshot {
    pub items: Vec<RelayItemSummary>,
    pub stats: StorageStats,
    pub excluded_apps: Vec<String>,
    pub fingerprint: DbFingerprint,
}

pub fn read_db_snapshot(db_path: &Path) -> Result<DbSnapshot, String> {
    let fp = fingerprint_db(db_path);
    let (items, stats, excluded_apps) = RelayDb::with_read_only_retry(db_path, |db| {
        let items = db.list_item_summaries()?;
        let stats = db.stats()?;
        let excluded_apps = db.load_settings().excluded_apps;
        Ok((items, stats, excluded_apps))
    })?;
    Ok(DbSnapshot {
        items,
        stats,
        excluded_apps,
        fingerprint: fp,
    })
}

pub struct DbWatcherGuard {
    shutdown: Arc<AtomicBool>,
    #[cfg(windows)]
    stop_event: Option<Arc<relay_core::win32_pipe::WinEvent>>,
    #[cfg(not(windows))]
    stop_cond: Arc<(Mutex<bool>, std::sync::Condvar)>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for DbWatcherGuard {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        #[cfg(windows)]
        if let Some(ev) = &self.stop_event {
            ev.signal();
        }
        #[cfg(not(windows))]
        {
            let (lock, cvar) = &*self.stop_cond;
            if let Ok(mut stopped) = lock.lock() {
                *stopped = true;
                cvar.notify_all();
            }
        }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

/// 混合数据库变更监听：
/// - Windows 目录事件监听（FindFirstChangeNotificationW）+ 250ms 防抖
/// - 2 秒轻量 `fs::metadata`（`relay.db` + `relay.db-wal`）兜底，零 SQLite 句柄常驻
pub fn spawn_db_watcher<F>(
    watch_path: Arc<Mutex<PathBuf>>,
    enabled: Arc<AtomicBool>,
    archive_cache: Arc<ActiveArchiveCache>,
    on_change: F,
) -> DbWatcherGuard
where
    F: Fn(PathBuf, DbFingerprint) + Send + 'static,
{
    let shutdown = Arc::new(AtomicBool::new(false));
    let stop_bg = Arc::clone(&shutdown);

    #[cfg(windows)]
    let (stop_event, thread) = {
        let stop_ev = relay_core::win32_pipe::WinEvent::new_manual_reset()
            .ok()
            .map(Arc::new);
        let stop_ev_bg = stop_ev.clone();
        let handle = std::thread::Builder::new()
            .name("clip-relay-reader-db-watcher".to_string())
            .spawn(move || {
                run_watcher_loop(
                    watch_path,
                    enabled,
                    archive_cache,
                    stop_bg,
                    stop_ev_bg,
                    on_change,
                );
            })
            .ok();
        (stop_ev, handle)
    };

    #[cfg(not(windows))]
    let (stop_cond, thread) = {
        let stop_cond = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
        let stop_cond_bg = Arc::clone(&stop_cond);
        let handle = std::thread::Builder::new()
            .name("clip-relay-reader-db-watcher".to_string())
            .spawn(move || {
                run_watcher_loop(
                    watch_path,
                    enabled,
                    archive_cache,
                    stop_bg,
                    stop_cond_bg,
                    on_change,
                );
            })
            .ok();
        (stop_cond, handle)
    };

    DbWatcherGuard {
        shutdown,
        #[cfg(windows)]
        stop_event,
        #[cfg(not(windows))]
        stop_cond,
        thread,
    }
}

fn current_watch_path(watch_path: &Arc<Mutex<PathBuf>>) -> PathBuf {
    watch_path
        .lock()
        .map(|p| p.clone())
        .unwrap_or_else(|_| relay_core::storage::default_db_path())
}

#[cfg(windows)]
fn run_watcher_loop<F>(
    watch_path: Arc<Mutex<PathBuf>>,
    enabled: Arc<AtomicBool>,
    archive_cache: Arc<ActiveArchiveCache>,
    shutdown: Arc<AtomicBool>,
    stop_event: Option<Arc<relay_core::win32_pipe::WinEvent>>,
    on_change: F,
) where
    F: Fn(PathBuf, DbFingerprint) + Send + 'static,
{
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{INVALID_HANDLE_VALUE, WAIT_OBJECT_0};
    use windows_sys::Win32::Storage::FileSystem::{
        FindCloseChangeNotification, FindFirstChangeNotificationW, FindNextChangeNotification,
        FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE, FILE_NOTIFY_CHANGE_SIZE,
    };
    use windows_sys::Win32::System::Threading::{WaitForMultipleObjects, WaitForSingleObject};

    let mut tracked_path = current_watch_path(&watch_path);
    let mut tracked_dir = tracked_path.parent().map(Path::to_path_buf);
    let mut last_fp = fingerprint_db(&tracked_path);
    let mut dir_handle = open_dir_notify(tracked_dir.as_deref());

    fn open_dir_notify(dir: Option<&Path>) -> windows_sys::Win32::Foundation::HANDLE {
        let Some(d) = dir else {
            return INVALID_HANDLE_VALUE;
        };
        if !d.exists() {
            return INVALID_HANDLE_VALUE;
        }
        let wide: Vec<u16> = OsStr::new(d)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        unsafe {
            FindFirstChangeNotificationW(
                wide.as_ptr(),
                0,
                FILE_NOTIFY_CHANGE_FILE_NAME
                    | FILE_NOTIFY_CHANGE_LAST_WRITE
                    | FILE_NOTIFY_CHANGE_SIZE,
            )
        }
    }

    while !shutdown.load(Ordering::SeqCst) {
        let latest_path = current_watch_path(&watch_path);
        if latest_path != tracked_path {
            tracked_path = latest_path;
            last_fp = fingerprint_db(&tracked_path);
            let next_dir = tracked_path.parent().map(Path::to_path_buf);
            if next_dir != tracked_dir {
                if dir_handle != INVALID_HANDLE_VALUE && !dir_handle.is_null() {
                    unsafe {
                        let _ = FindCloseChangeNotification(dir_handle);
                    }
                }
                tracked_dir = next_dir;
                dir_handle = open_dir_notify(tracked_dir.as_deref());
            }
        } else if (dir_handle == INVALID_HANDLE_VALUE || dir_handle.is_null())
            && tracked_dir.as_deref().map(Path::exists).unwrap_or(false)
        {
            dir_handle = open_dir_notify(tracked_dir.as_deref());
        }

        let triggered_by_os = if dir_handle != INVALID_HANDLE_VALUE && !dir_handle.is_null() {
            let wait_hit_dir = if let Some(ev) = &stop_event {
                let handles = [ev.handle(), dir_handle];
                let wait = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, 1800) };
                if wait == WAIT_OBJECT_0 {
                    break;
                }
                wait == WAIT_OBJECT_0 + 1
            } else {
                unsafe { WaitForSingleObject(dir_handle, 1800) == WAIT_OBJECT_0 }
            };
            if wait_hit_dir {
                unsafe {
                    if FindNextChangeNotification(dir_handle) == 0 {
                        let _ = FindCloseChangeNotification(dir_handle);
                        dir_handle = INVALID_HANDLE_VALUE;
                    }
                }
                // 250ms debounce to coalesce bursts of WAL writes (interruptible on shutdown)
                if let Some(ev) = &stop_event {
                    if ev.wait_timeout(250) {
                        break;
                    }
                } else {
                    std::thread::sleep(Duration::from_millis(250));
                }
                true
            } else {
                false
            }
        } else {
            if let Some(ev) = &stop_event {
                if ev.wait_timeout(1800) {
                    break;
                }
            } else {
                std::thread::sleep(Duration::from_millis(1800));
            }
            false
        };

        if shutdown.load(Ordering::SeqCst) {
            break;
        }
        archive_cache.evict_if_idle();
        if !enabled.load(Ordering::Relaxed) {
            continue;
        }

        let now_fp = fingerprint_db(&tracked_path);
        if now_fp != last_fp {
            last_fp = now_fp.clone();
            on_change(tracked_path.clone(), now_fp);
        } else if triggered_by_os {
            // Directory changed for an unrelated file (e.g., reader-config.json); skip DB read
        }
    }

    if dir_handle != INVALID_HANDLE_VALUE && !dir_handle.is_null() {
        unsafe {
            let _ = FindCloseChangeNotification(dir_handle);
        }
    }
}

#[cfg(not(windows))]
fn run_watcher_loop<F>(
    watch_path: Arc<Mutex<PathBuf>>,
    enabled: Arc<AtomicBool>,
    archive_cache: Arc<ActiveArchiveCache>,
    shutdown: Arc<AtomicBool>,
    stop_cond: Arc<(Mutex<bool>, std::sync::Condvar)>,
    on_change: F,
) where
    F: Fn(PathBuf, DbFingerprint) + Send + 'static,
{
    let mut tracked_path = current_watch_path(&watch_path);
    let mut last_fp = fingerprint_db(&tracked_path);
    while !shutdown.load(Ordering::SeqCst) {
        let (lock, cvar) = &*stop_cond;
        if let Ok(guard) = lock.lock() {
            if !*guard {
                let _ = cvar.wait_timeout(guard, Duration::from_millis(1500));
            }
        }
        if shutdown.load(Ordering::SeqCst) {
            break;
        }
        archive_cache.evict_if_idle();
        let latest = current_watch_path(&watch_path);
        if latest != tracked_path {
            tracked_path = latest;
            last_fp = fingerprint_db(&tracked_path);
            continue;
        }
        if !enabled.load(Ordering::Relaxed) {
            continue;
        }
        let now_fp = fingerprint_db(&tracked_path);
        if now_fp != last_fp {
            last_fp = now_fp.clone();
            on_change(tracked_path.clone(), now_fp);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn db_watcher_guard_drop_wakes_and_joins_promptly() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("watch_shutdown.db");
        let watch_path = Arc::new(Mutex::new(db_path));
        let enabled = Arc::new(AtomicBool::new(true));
        let cache = Arc::new(ActiveArchiveCache::new());

        let guard = spawn_db_watcher(watch_path, enabled, cache, |_, _| {});
        std::thread::sleep(Duration::from_millis(20));
        let t0 = Instant::now();
        drop(guard);
        let elapsed = t0.elapsed();
        assert!(
            elapsed < Duration::from_millis(300),
            "DbWatcherGuard::drop must wake and join promptly, took {elapsed:?}"
        );
    }
}
