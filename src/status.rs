//! One-way channel daemon → tray applet (and humans): `status.json` + `alerts.jsonl`.
//!
//! DESIGN: the daemon runs as a Windows service in session 0 (no desktop, no tray, no pop-ups) and
//! must not open any socket/pipe.  So it *publishes files* in the log directory and the per-user tray
//! applet (`battery_tray.exe`) reads them.  Nothing here contains a secret (no IP, key, device id).
//!
//! `status.json` is rewritten atomically (tmp + rename) when something changed or every
//! `HEARTBEAT_SECS`; its `ts` doubles as the daemon heartbeat — the applet shows a warning icon when
//! it goes stale, which is how a dead/hung service becomes visible to the user.
//!
//! This file is compiled into BOTH binaries (`#[path]` include in tray_main.rs), so it may only depend
//! on std + serde_json.

use serde_json::{json, Value};
use std::io::Write;
use std::path::{Path, PathBuf};

/// Rewrite status.json at least this often even when nothing changed (heartbeat).
pub const HEARTBEAT_SECS: u64 = 60;
/// The applet treats status older than this as "daemon not running".
pub const STALE_AFTER_SECS: u64 = 180;
pub const STATUS_FILE: &str = "status.json";
pub const ALERTS_FILE: &str = "alerts.jsonl";
/// alerts.jsonl is trimmed to the newest `ALERTS_KEEP` lines once it exceeds `ALERTS_MAX_BYTES`.
const ALERTS_MAX_BYTES: u64 = 128 * 1024;
const ALERTS_KEEP: usize = 100;

#[derive(Debug, Clone, PartialEq, Default)]
pub struct PlugStatus {
    pub index: u8,
    pub name: String,
    pub online: bool,
    /// false = this plug has not been polled yet (service just started / LAN gate closed): NOT the same as offline.
    pub checked: bool,
    pub relay: Option<bool>,
    pub power_w: Option<f32>,
    /// v2.6: mains voltage and current measured by the plug
    pub voltage_v: Option<f32>,
    pub current_ma: Option<u32>,
    pub keep_on: bool,
    pub charger: bool,
    /// MANUAL HOLD: None = automatic, Some(true) = held ON, Some(false) = held OFF
    pub hold: Option<bool>,
    /// v2.4 Always-On supervisor state ("on", "restoring", "unreachable", "held", "paused", "disabled", "unknown";
    /// empty when written by an older service)
    pub always_on: String,
}

/// Detailed battery data from the Windows battery driver (IOCTL_BATTERY_QUERY_STATUS / _INFORMATION).
/// Every field is optional: many laptops do not report all of them.  Rates are signed:
/// positive = charging, negative = discharging.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct BattDetail {
    pub rate_mw: Option<i32>,
    pub voltage_mv: Option<u32>,
    pub cap_mwh: Option<u32>,
    pub full_mwh: Option<u32>,
    pub design_mwh: Option<u32>,
    pub cycles: Option<u32>,
}

impl BattDetail {
    /// Charge/discharge current in mA (== "mAh per hour"), signed.  None when rate or voltage is unknown.
    pub fn rate_mah(&self) -> Option<i32> {
        let (r, v) = (self.rate_mw?, self.voltage_mv?);
        if v < 1000 { return None; }
        Some(((r as f64) * 1000.0 / v as f64).round() as i32)
    }
    pub fn cap_mah(&self) -> Option<u32> { self.mwh_to_mah(self.cap_mwh) }
    pub fn full_mah(&self) -> Option<u32> { self.mwh_to_mah(self.full_mwh) }
    pub fn design_mah(&self) -> Option<u32> { self.mwh_to_mah(self.design_mwh) }
    fn mwh_to_mah(&self, x: Option<u32>) -> Option<u32> {
        let (x, v) = (x?, self.voltage_mv?);
        if v < 1000 { return None; }
        Some(((x as f64) * 1000.0 / v as f64).round() as u32)
    }
    /// Battery health: full-charge capacity as % of design capacity.
    pub fn health_pct(&self) -> Option<u8> {
        let (f, d) = (self.full_mwh?, self.design_mwh?);
        if d == 0 { return None; }
        Some(((f as u64 * 100 / d as u64).min(200)) as u8)
    }
    /// Minutes until full (charging) or empty (discharging) from the instantaneous rate; None if unknowable.
    pub fn eta_minutes(&self, charging: bool) -> Option<u32> {
        let r = self.rate_mw?;
        let (cap, full) = (self.cap_mwh?, self.full_mwh?);
        if r == 0 { return None; }
        let m = if charging && r > 0 { (full.saturating_sub(cap) as f64) / r as f64 * 60.0 }
                else if !charging && r < 0 { cap as f64 / (-r) as f64 * 60.0 } else { return None };
        if m.is_finite() && m >= 0.0 && m < 99.0 * 60.0 { Some(m.round() as u32) } else { None }
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Status {
    pub ts: u64,
    pub pid: u32,
    pub version: String,
    /// "service" or "console"
    pub mode: String,
    pub battery_valid: bool,
    pub pct: u8,
    pub ac: bool,
    pub charging: bool,
    pub plugs: Vec<PlugStatus>,
    pub keep_on_paused_until: u64,
    pub charge_on_below: u8,
    pub charge_off_above: u8,
    pub charge_enabled: bool,
    pub detail: BattDetail,
    /// v2.6 power-flow model (hw::flow): laptop draw, components, other devices on the socket
    pub flow: Value,
}

impl Status {
    pub fn to_json(&self) -> Value {
        json!({
            "v": 1, "ts": self.ts, "pid": self.pid, "version": self.version, "mode": self.mode,
            "battery": { "valid": self.battery_valid, "pct": self.pct, "ac": self.ac, "charging": self.charging,
                "rate_mw": self.detail.rate_mw, "voltage_mv": self.detail.voltage_mv, "cap_mwh": self.detail.cap_mwh,
                "full_mwh": self.detail.full_mwh, "design_mwh": self.detail.design_mwh, "cycles": self.detail.cycles,
                "rate_mah": self.detail.rate_mah(), "health_pct": self.detail.health_pct(),
                "eta_min": self.detail.eta_minutes(self.charging) },
            "charge": { "enabled": self.charge_enabled, "on_below": self.charge_on_below, "off_above": self.charge_off_above },
            "keep_on_paused_until": self.keep_on_paused_until,
            "plugs": self.plugs.iter().map(|p| json!({
                "index": p.index, "name": p.name, "online": p.online, "checked": p.checked, "relay": p.relay,
                "power_w": p.power_w, "voltage_v": p.voltage_v, "current_ma": p.current_ma, "keep_on": p.keep_on, "charger": p.charger,
                "hold": match p.hold { Some(true) => "on", Some(false) => "off", None => "auto" }, "always_on": p.always_on })).collect::<Vec<_>>(),
            "flow": self.flow,
        })
    }

    /// Tolerant parser: anything missing/garbled falls back to defaults (never panics).
    pub fn from_json(v: &Value) -> Status {
        let u = |x: &Value| x.as_u64().unwrap_or(0);
        let b = v.get("battery").cloned().unwrap_or(Value::Null);
        let c = v.get("charge").cloned().unwrap_or(Value::Null);
        Status {
            ts: u(&v["ts"]),
            pid: u(&v["pid"]) as u32,
            version: v["version"].as_str().unwrap_or("").chars().take(32).collect(),
            mode: v["mode"].as_str().unwrap_or("").chars().take(16).collect(),
            battery_valid: b["valid"].as_bool().unwrap_or(false),
            pct: u(&b["pct"]).min(100) as u8,
            ac: b["ac"].as_bool().unwrap_or(false),
            charging: b["charging"].as_bool().unwrap_or(false),
            charge_enabled: c["enabled"].as_bool().unwrap_or(false),
            charge_on_below: u(&c["on_below"]).min(100) as u8,
            charge_off_above: u(&c["off_above"]).min(100) as u8,
            keep_on_paused_until: u(&v["keep_on_paused_until"]),
            detail: BattDetail {
                rate_mw: b["rate_mw"].as_i64().map(|x| x.clamp(-500_000, 500_000) as i32),
                voltage_mv: b["voltage_mv"].as_u64().map(|x| x.min(100_000) as u32),
                cap_mwh: b["cap_mwh"].as_u64().map(|x| x.min(10_000_000) as u32),
                full_mwh: b["full_mwh"].as_u64().map(|x| x.min(10_000_000) as u32),
                design_mwh: b["design_mwh"].as_u64().map(|x| x.min(10_000_000) as u32),
                cycles: b["cycles"].as_u64().map(|x| x.min(100_000) as u32),
            },
            plugs: v["plugs"].as_array().map(|a| a.iter().take(4).map(|p| PlugStatus {
                index: u(&p["index"]).min(9) as u8,
                name: p["name"].as_str().unwrap_or("").chars().take(40).collect(),
                online: p["online"].as_bool().unwrap_or(false),
                checked: p["checked"].as_bool().unwrap_or(true),
                relay: p["relay"].as_bool(),
                power_w: p["power_w"].as_f64().map(|x| x as f32),
                voltage_v: p["voltage_v"].as_f64().map(|x| x as f32),
                current_ma: p["current_ma"].as_u64().map(|x| x.min(100_000) as u32),
                keep_on: p["keep_on"].as_bool().unwrap_or(false),
                charger: p["charger"].as_bool().unwrap_or(false),
                hold: match p["hold"].as_str() { Some("on") => Some(true), Some("off") => Some(false), _ => None },
                always_on: p["always_on"].as_str().unwrap_or("").chars().take(16).collect(),
            }).collect()).unwrap_or_default(),
            flow: v.get("flow").cloned().unwrap_or(Value::Null),
        }
    }

    /// Same content apart from the timestamp (used to decide whether a rewrite is needed).
    pub fn same_content(&self, o: &Status) -> bool {
        let mut a = self.clone();
        a.ts = o.ts;
        a == *o
    }
}

pub fn status_path(dir: &Path) -> PathBuf {
    dir.join(STATUS_FILE)
}

/// Atomic publish.  Errors are returned, never fatal.
pub fn write(dir: &Path, s: &Status) -> Result<(), String> {
    let tmp = dir.join("status.json.tmp");
    std::fs::write(&tmp, s.to_json().to_string()).map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, status_path(dir)).map_err(|e| e.to_string())
}

/// `None` if missing/oversized/garbled.
pub fn read(dir: &Path) -> Option<Status> {
    let p = status_path(dir);
    if std::fs::metadata(&p).ok()?.len() > 64 * 1024 {
        return None;
    }
    let v: Value = serde_json::from_str(&std::fs::read_to_string(p).ok()?).ok()?;
    if v.get("v").and_then(|x| x.as_u64()) != Some(1) {
        return None;
    }
    Some(Status::from_json(&v))
}

pub fn is_stale(s: &Status, now: u64) -> bool {
    now.saturating_sub(s.ts) > STALE_AFTER_SECS
}

// ───────────────────────────── alerts ─────────────────────────────

#[derive(Debug, Clone, PartialEq)]
pub struct AlertRec {
    pub id: u64, // unix milliseconds (monotonic per daemon run)
    pub ts: u64,
    /// "info" | "warn" | "crit"
    pub sev: String,
    pub title: String,
    pub msg: String,
}

/// Append one alert line.  Title/message are length-capped; the file is trimmed when large.
/// Set by the service's disk worker (workers.rs): file writes requested from the engine thread are handed to it.
/// Unset in the tray applet and the CLI, which write synchronously.
pub static OFFLOAD: std::sync::OnceLock<fn(Box<dyn FnOnce() + Send>)> = std::sync::OnceLock::new();

pub fn push_alert(dir: &Path, sev: &str, title: &str, msg: &str, now_ms: u64) {
    if std::thread::current().name() == Some("engine") {
        if let Some(off) = OFFLOAD.get() {
            let (d, sv, t, m) = (dir.to_path_buf(), sev.to_string(), title.to_string(), msg.to_string());
            off(Box::new(move || push_alert_now(&d, &sv, &t, &m, now_ms)));
            return;
        }
    }
    push_alert_now(dir, sev, title, msg, now_ms)
}
fn push_alert_now(dir: &Path, sev: &str, title: &str, msg: &str, now_ms: u64) {
    let sev = if matches!(sev, "info" | "warn" | "crit") { sev } else { "warn" };
    let line = json!({
        "id": now_ms, "ts": now_ms / 1000, "sev": sev,
        "title": title.chars().take(120).collect::<String>(),
        "msg": msg.chars().take(600).collect::<String>(),
    })
    .to_string();
    let path = dir.join(ALERTS_FILE);
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(f, "{line}");
    }
    if std::fs::metadata(&path).map(|m| m.len() > ALERTS_MAX_BYTES).unwrap_or(false) {
        if let Ok(t) = std::fs::read_to_string(&path) {
            let lines: Vec<&str> = t.lines().collect();
            let keep = &lines[lines.len().saturating_sub(ALERTS_KEEP)..];
            let tmp = dir.join("alerts.jsonl.tmp");
            if std::fs::write(&tmp, keep.join("\n") + "\n").is_ok() {
                let _ = std::fs::rename(&tmp, &path);
            }
        }
    }
}

/// Alerts with id > `after_id`, oldest first, at most 20 (a flood must not spam the desktop).
pub fn alerts_since(dir: &Path, after_id: u64) -> Vec<AlertRec> { alerts_limited(dir, after_id, 20) }

/// Same, with a caller-chosen cap (the dashboard's Alerts history shows up to 100).
pub fn alerts_limited(dir: &Path, after_id: u64, cap: usize) -> Vec<AlertRec> {
    let path = dir.join(ALERTS_FILE);
    match std::fs::metadata(&path) {
        Ok(m) if m.len() <= 2 * ALERTS_MAX_BYTES => {}
        _ => return vec![],
    }
    let Ok(t) = std::fs::read_to_string(path) else { return vec![] };
    let mut out: Vec<AlertRec> = t.lines().filter_map(|l| {
        let v: Value = serde_json::from_str(l).ok()?;
        let id = v["id"].as_u64()?;
        (id > after_id).then(|| AlertRec {
            id,
            ts: v["ts"].as_u64().unwrap_or(0),
            sev: v["sev"].as_str().unwrap_or("warn").to_string(),
            title: v["title"].as_str().unwrap_or("").chars().take(120).collect(),
            msg: v["msg"].as_str().unwrap_or("").chars().take(600).collect(),
        })
    }).collect();
    out.sort_by_key(|a| a.id);
    let n = out.len();
    out.split_off(n.saturating_sub(cap))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn tmp() -> PathBuf {
        let d = std::env::temp_dir().join(format!("bt_st_{}_{:?}", std::process::id(), std::thread::current().id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }
    fn sample() -> Status {
        Status { ts: 1000, pid: 7, version: "2.3.0".into(), mode: "service".into(), battery_valid: true, pct: 42, ac: true, charging: true,
            plugs: vec![PlugStatus { index: 2, name: "Always-On Socket".into(), online: true, checked: true, relay: Some(true), power_w: Some(65.2), voltage_v: None, current_ma: None, keep_on: true, charger: false, hold: None, always_on: "on".into() }],
            keep_on_paused_until: 0, charge_on_below: 15, charge_off_above: 75, charge_enabled: true, detail: BattDetail { rate_mw: Some(-9000), voltage_mv: Some(12000), cap_mwh: Some(30000), full_mwh: Some(40000), design_mwh: Some(50000), cycles: Some(120) }, flow: Value::Null }
    }
    #[test]
    fn status_roundtrip_and_staleness() {
        let d = tmp();
        let s = sample();
        write(&d, &s).unwrap();
        let r = read(&d).unwrap();
        assert!(r.same_content(&s) && r.ts == 1000);
        assert!(!is_stale(&r, 1100) && is_stale(&r, 1000 + STALE_AFTER_SECS + 1));
    }
    #[test]
    fn hostile_status_files_never_panic() {
        let d = tmp();
        for junk in ["", "{", "[]", "null", "{\"v\":2}", "{\"v\":1,\"plugs\":5,\"battery\":7}", "{\"v\":1,\"battery\":{\"pct\":9999999999999}}", "\u{0}\u{0}"] {
            std::fs::write(status_path(&d), junk).unwrap();
            let _ = read(&d);
        }
        std::fs::write(status_path(&d), vec![b'x'; 200_000]).unwrap();
        assert!(read(&d).is_none());
        std::fs::write(status_path(&d), "{\"v\":1,\"battery\":{\"valid\":true,\"pct\":9999999}}").unwrap();
        assert_eq!(read(&d).unwrap().pct, 100, "clamped");
    }
    #[test]
    fn alerts_append_trim_and_limit() {
        let d = tmp();
        for i in 0..40u64 { push_alert(&d, "warn", "t", &format!("m{i}"), 10_000 + i); }
        let a = alerts_since(&d, 10_020);
        assert_eq!(a.len(), 19);
        assert_eq!(alerts_since(&d, 0).len(), 20, "flood limited to 20");
        push_alert(&d, "bogus", &"x".repeat(1000), &"y".repeat(5000), 99_999);
        let last = alerts_since(&d, 99_998);
        assert_eq!(last[0].sev, "warn");
        assert!(last[0].title.len() <= 120 && last[0].msg.len() <= 600);
        for i in 0..2000u64 { push_alert(&d, "info", "t", &"z".repeat(200), 200_000 + i); }
        assert!(std::fs::metadata(d.join(ALERTS_FILE)).unwrap().len() < 2 * ALERTS_MAX_BYTES);
        std::fs::write(d.join(ALERTS_FILE), "garbage\n{\"id\":\"x\"}\n{\"id\":5,\"sev\":\"crit\"}\n").unwrap();
        assert_eq!(alerts_since(&d, 0).len(), 1);
    }
}
