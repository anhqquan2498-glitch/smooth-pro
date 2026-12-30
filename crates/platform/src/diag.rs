use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

const MAX_FILE_BYTES: u64 = 512 * 1024;

static ENABLED: AtomicBool = AtomicBool::new(false);
static TARGET: OnceLock<Mutex<Option<PathBuf>>> = OnceLock::new();

fn target() -> &'static Mutex<Option<PathBuf>> {
    TARGET.get_or_init(|| Mutex::new(None))
}

pub fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

pub fn enable(path: PathBuf) {
    if let Ok(mut slot) = target().lock() {
        *slot = Some(path);
    }
    ENABLED.store(true, Ordering::Release);
    log_line(
        "diag",
        &format!(
            "enabled pid={} version={} build={} win11={}",
            std::process::id(),
            env!("CARGO_PKG_VERSION"),
            crate::util::windows_build(),
            crate::util::win11()
        ),
    );
}

fn stamp() -> String {
    let now = crate::util::local_now();
    let d = smooth_core::date::Date::of(now);
    let secs = now.rem_euclid(86_400);
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    format!("{:04}-{:02}-{:02} {:02}:{:02}:{:02}", d.y, d.m, d.d, h, m, s)
}

pub fn log_line(tag: &str, msg: &str) {
    if !enabled() {
        return;
    }
    let line = format!("[{}] [{}] [{}] {}\n", stamp(), std::process::id(), tag, msg.trim_end());
    if let Ok(slot) = target().lock() {
        if let Some(path) = slot.as_deref() {
            write_rolling(path, line.as_bytes(), MAX_FILE_BYTES);
        }
    }
}

pub fn log_panic(path: PathBuf, text: &str) {
    let entry = format!("[{}] [{}] [panic] {}\n", stamp(), std::process::id(), text.trim_end());
    if let Ok(_guard) = target().lock() {
        write_rolling(&path, entry.as_bytes(), MAX_FILE_BYTES);
    } else {
        write_rolling(&path, entry.as_bytes(), MAX_FILE_BYTES);
    }
}

fn backup_path(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".1");
    path.with_file_name(name)
}

fn write_rolling(path: &Path, data: &[u8], max_bytes: u64) {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let len = fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    if len > 0 && len.saturating_add(data.len() as u64) > max_bytes {
        let backup = backup_path(path);
        let _ = fs::remove_file(&backup);
        let _ = fs::rename(path, &backup);
    }
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = file.write_all(data);
    }
}

#[macro_export]
macro_rules! diag_log {
    ($tag:expr, $($arg:tt)*) => {
        if $crate::diag::enabled() {
            $crate::diag::log_line($tag, &format!($($arg)*));
        }
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backup_path_appends_dot_one() {
        let p = Path::new(r"C:\data\smooth.log");
        assert_eq!(backup_path(p), Path::new(r"C:\data\smooth.log.1"));
    }

    #[test]
    fn rolling_log_rotates_and_caps_size() {
        let dir = std::env::temp_dir().join(format!("smooth-diag-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("smooth.log");
        let line = b"0123456789abcdef0123456789abcdef\n";
        for _ in 0..12 {
            write_rolling(&path, line, 128);
        }
        let backup = backup_path(&path);
        assert!(path.exists());
        assert!(backup.exists());
        let active_len = fs::metadata(&path).unwrap().len();
        let backup_len = fs::metadata(&backup).unwrap().len();
        assert!(active_len <= 128 + line.len() as u64);
        assert!(backup_len <= 128 + line.len() as u64);
        let _ = fs::remove_dir_all(&dir);
    }
}
