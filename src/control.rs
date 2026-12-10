//! Tiny file-based control channel between the CLI/tray applet/dashboard and the daemon.
//!
//! WHY A FILE: the daemon must not open any listening socket or named pipe (see README "Security").
//! `control\control.json` lives in a sub-folder of the log directory; the daemon re-reads it
//! every cycle.  Only the fields below are honoured, everything else is ignored, values are
//! range-checked, and a missing/garbled file simply means "no overrides".
//!
//!   { "keep_on_pause_until": <unix seconds>,   keep-on enforcement paused until then (max 24 h)
//!     "hold1": "on" | "off",                   MANUAL HOLD of plug 1 (absent = automatic)
//!     "hold2": "on" | "off" }                  MANUAL HOLD of plug 2
//!
//! A manual hold has NO expiry: the plug is put in the requested state at once and then smart
//! charging, keep-on and every other automatic rule leave it alone until the hold is set back to
//! automatic (tray menu, dashboard, or `battery_telemetry plug-hold <1|2> auto`).
//! Writers must use [`update`] (read-modify-write) so one writer never erases another's field.

use std::path::{Path, PathBuf};

/// Longest pause we accept (a forgotten pause must never disable keep-on for days).
pub const MAX_PAUSE_SECS: u64 = 24 * 3600;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Control {
    pub keep_on_pause_until: u64,
    /// per plug: None = automatic, Some(true) = held ON, Some(false) = held OFF
    pub hold: [Option<bool>; 2],
}

pub fn path(log_dir: &Path) -> PathBuf {
    log_dir.join("control").join("control.json")
}

fn hold_from(v: &serde_json::Value, key: &str) -> Option<bool> {
    match v.get(key).and_then(|x| x.as_str()) {
        Some("on") => Some(true),
        Some("off") => Some(false),
        _ => None,
    }
}

/// Never fails: garbage ⇒ defaults.  `now` bounds the pause to [now, now + MAX_PAUSE_SECS].
pub fn read(log_dir: &Path, now: u64) -> Control {
    let Ok(meta) = std::fs::metadata(path(log_dir)) else { return Control::default() };
    if meta.len() > 4096 {
        return Control::default();
    }
    let Ok(text) = std::fs::read_to_string(path(log_dir)) else { return Control::default() };
    let v: serde_json::Value = serde_json::from_str(&text).unwrap_or(serde_json::Value::Null);
    let until = v.get("keep_on_pause_until").and_then(|x| x.as_u64()).unwrap_or(0);
    Control {
        keep_on_pause_until: if until > now { until.min(now + MAX_PAUSE_SECS) } else { 0 },
        hold: [hold_from(&v, "hold1"), hold_from(&v, "hold2")],
    }
}

/// Atomic write (tmp + rename) so the daemon never reads a half-written file.
pub fn write(log_dir: &Path, c: &Control) -> Result<(), String> {
    let dir = log_dir.join("control");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let tmp = dir.join("control.json.tmp");
    let h = |x: Option<bool>| match x { Some(true) => ",\"HOLD\":\"on\"", Some(false) => ",\"HOLD\":\"off\"", None => "" };
    let text = format!("{{\"keep_on_pause_until\":{}{}{}}}\n", c.keep_on_pause_until,
        h(c.hold[0]).replace("HOLD", "hold1"), h(c.hold[1]).replace("HOLD", "hold2"));
    std::fs::write(&tmp, text).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, path(log_dir)).map_err(|e| e.to_string())
}

/// Read-modify-write: change one thing, keep everything else.
pub fn update(log_dir: &Path, now: u64, f: impl FnOnce(&mut Control)) -> Result<Control, String> {
    let mut c = read(log_dir, now);
    f(&mut c);
    write(log_dir, &c)?;
    Ok(c)
}

/// Parse "on"/"off"/"auto" (case-insensitive) → Some(Some(bool)) / Some(None) / None = invalid.
pub fn parse_hold(s: &str) -> Option<Option<bool>> {
    match s.trim().to_ascii_lowercase().as_str() {
        "on" => Some(Some(true)),
        "off" => Some(Some(false)),
        "auto" | "automatic" => Some(None),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn tmp() -> PathBuf {
        // unique per call: tests run in parallel inside one process
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let d = std::env::temp_dir().join(format!("bt_ctl_{}_{}", std::process::id(), N.fetch_add(1, std::sync::atomic::Ordering::SeqCst)));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }
    #[test]
    fn roundtrip_clamp_and_garbage() {
        let d = tmp();
        assert_eq!(read(&d, 1000), Control::default());
        write(&d, &Control { keep_on_pause_until: 1600, ..Default::default() }).unwrap();
        assert_eq!(read(&d, 1000).keep_on_pause_until, 1600);
        assert_eq!(read(&d, 2000).keep_on_pause_until, 0, "expired pause is ignored");
        write(&d, &Control { keep_on_pause_until: 1000 + 10 * MAX_PAUSE_SECS, ..Default::default() }).unwrap();
        assert_eq!(read(&d, 1000).keep_on_pause_until, 1000 + MAX_PAUSE_SECS, "clamped to 24 h");
        for junk in ["", "{", "[1,2]", "{\"keep_on_pause_until\":-5}", "{\"keep_on_pause_until\":\"x\"}", "\u{0}\u{0}", "{\"hold1\":\"maybe\",\"hold2\":5}"] {
            std::fs::write(path(&d), junk).unwrap();
            assert_eq!(read(&d, 1000), Control::default(), "{junk:?}");
        }
        std::fs::write(path(&d), vec![b'a'; 100_000]).unwrap();
        assert_eq!(read(&d, 1000), Control::default());
    }
    #[test]
    fn holds_persist_and_updates_do_not_clobber() {
        let d = tmp();
        update(&d, 1000, |c| c.hold[0] = Some(false)).unwrap();
        update(&d, 1000, |c| c.hold[1] = Some(true)).unwrap();
        update(&d, 1000, |c| c.keep_on_pause_until = 1500).unwrap();
        let c = read(&d, 1000);
        assert_eq!(c.hold, [Some(false), Some(true)]);
        assert_eq!(c.keep_on_pause_until, 1500);
        // holds do not expire with time
        assert_eq!(read(&d, 9_999_999).hold, [Some(false), Some(true)]);
        update(&d, 1000, |c| c.hold[0] = None).unwrap();
        assert_eq!(read(&d, 1000).hold, [None, Some(true)]);
        assert_eq!(parse_hold("ON"), Some(Some(true)));
        assert_eq!(parse_hold("auto"), Some(None));
        assert_eq!(parse_hold("x"), None);
    }
}
