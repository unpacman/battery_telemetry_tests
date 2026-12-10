//! User-visible alerts.  Every alert goes to three places:
//!   * `ALERT.txt`   – human-readable history in the log directory,
//!   * `alerts.jsonl` – machine-readable queue the tray applet turns into desktop notifications
//!     (the daemon runs as a Windows service in session 0, which has no desktop),
//!   * a `MessageBoxW` – ONLY in foreground mode (`run`), on its own thread, never blocking the loop.
//! Identical alerts are rate-limited (default: once per 10 minutes).

use crate::timeutil::{local_civil, now_unix};
use crate::{log_error, log_warn};
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Message boxes are only possible when we run in a user session (foreground `run`); the service
/// leaves them to the tray applet (alerts.jsonl).
static POPUPS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
pub fn set_popups(on: bool) {
    POPUPS.store(on, std::sync::atomic::Ordering::Relaxed);
}
fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

static LAST: Mutex<Option<HashMap<String, Instant>>> = Mutex::new(None);
const RATE_LIMIT: Duration = Duration::from_secs(600);

pub fn write_alert_file(dir: &Path, title: &str, msg: &str) {
    let path: PathBuf = dir.join("ALERT.txt");
    match std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        Ok(mut f) => {
            let _ = writeln!(f, "\n{}\n{}\n{}\n{}", "=".repeat(60), local_civil(now_unix()).stamp(), title, msg);
        }
        Err(e) => log_error!("cannot write {}: {e}", path.display()),
    }
}

/// `key` groups repeats for rate limiting.  `force` bypasses the limiter and the popup setting
/// (used for the critical-battery emergency).
pub fn raise(dir: &Path, key: &str, title: &str, msg: &str, popup: bool, force: bool) {
    {
        let mut g = LAST.lock().unwrap_or_else(|e| e.into_inner());
        let map = g.get_or_insert_with(HashMap::new);
        let now = Instant::now();
        if !force {
            if let Some(t) = map.get(key) {
                if now.duration_since(*t) < RATE_LIMIT {
                    return;
                }
            }
        }
        map.insert(key.to_string(), now);
    }
    log_warn!("ALERT: {title} — {}", msg.replace('\n', " "));
    // v2.4: from the engine thread the two file writes go to the disk worker (a hung log drive must never stall
    // plug control); everywhere else they happen right here as before.
    let (d, t, m, ts) = (dir.to_path_buf(), title.to_string(), msg.to_string(), now_ms());
    crate::workers::offload(move || {
        write_alert_file(&d, &t, &m);
        // The tray applet picks this up (the service has no desktop to show anything on).
        crate::status::push_alert(&d, if force { "crit" } else { "warn" }, &t, &m, ts);
    });
    if (popup || force) && POPUPS.load(std::sync::atomic::Ordering::Relaxed) {
        let (t, m) = (title.to_string(), msg.to_string());
        let _ = std::thread::Builder::new().name("alert".into()).spawn(move || message_box(&t, &m));
    }
}

#[cfg(windows)]
pub fn message_box(title: &str, msg: &str) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONWARNING, MB_OK, MB_SETFOREGROUND, MB_TOPMOST};
    let t: Vec<u16> = title.encode_utf16().chain(Some(0)).collect();
    let m: Vec<u16> = msg.encode_utf16().chain(Some(0)).collect();
    unsafe {
        MessageBoxW(std::ptr::null_mut(), m.as_ptr(), t.as_ptr(), MB_OK | MB_ICONWARNING | MB_SETFOREGROUND | MB_TOPMOST);
    }
}

#[cfg(not(windows))]
pub fn message_box(_title: &str, _msg: &str) {}
