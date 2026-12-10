//! Live data + settings channel between the daemon and the dashboard web page - WITHOUT any network port.
//!
//! * `live.js` (log dir): rewritten by the daemon every cycle as `window.BT_LIVE = {...};`.  The dashboard page
//!   re-loads it with a `<script>` tag every few seconds (works from file:// where fetch() is blocked), which
//!   gives live counters and graphs.  It contains no keys, ids, IPs or MACs - only the per-run `nonce`, a random
//!   token that proves a settings request came from a page that could read this local file.
//! * `control/settings_request.json`: written by `battery_tray.exe --apply` (the handler of the
//!   `batterytelemetry:` links the Settings tab opens).  The daemon validates every key against
//!   `settings.rs`, re-validates the whole config with the real parser, applies it atomically and reports the
//!   result back in `live.js`.  Replays (old id), wrong tokens and unknown keys are refused and logged.

use crate::config::{Config, Ini};
use crate::settings;
use crate::status::BattDetail;
use serde_json::{json, Map, Value};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};

pub const LIVE_FILE: &str = "live.js";
pub const REQUEST_FILE: &str = "settings_request.json";
const RING_MAX: usize = 720;
const MAX_REQUEST_BYTES: u64 = 16 * 1024;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct PlugLive {
    pub index: u8,
    pub name: String,
    pub checked: bool,
    pub online: bool,
    pub relay: Option<bool>,
    pub power_w: Option<f32>,
    pub voltage_v: Option<f32>,
    pub current_ma: Option<u32>,
    pub energy_wh: Option<u32>,
    pub keep_on: bool,
    pub charger: bool,
    /// manual hold: None = automatic
    pub hold: Option<bool>,
    pub poll_secs: u64,
}

pub struct Live {
    pub nonce: String,
    started: u64,
    ring: VecDeque<Value>,
    last_id: u64,
    pub last_apply: Value,
    /// text of the last REJECTED config.ini edit (None = the file on disk is the one in use); shown by the dashboard
    pub config_error: Option<String>,
}

pub fn request_path(log_dir: &Path) -> PathBuf { log_dir.join("control").join(REQUEST_FILE) }

fn hex(b: &[u8]) -> String { b.iter().map(|x| format!("{x:02x}")).collect() }

/// constant-time comparison so the token cannot be guessed byte by byte
fn ct_eq(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

impl Live {
    pub fn new(now: u64) -> Live {
        Live { nonce: hex(&crate::tuya::random_bytes::<16>()), started: now, ring: VecDeque::new(), last_id: 0, last_apply: Value::Null, config_error: None }
    }

    pub fn push_sample(&mut self, t: u64, pct: Option<u8>, d: &BattDetail, plugs: &[PlugLive]) {
        let pw = |i: usize| plugs.iter().find(|p| p.index as usize == i).and_then(|p| p.power_w).map(|w| json!(w)).unwrap_or(Value::Null);
        let pv = |i: usize| plugs.iter().find(|p| p.index as usize == i).and_then(|p| p.voltage_v).map(|w| json!(w)).unwrap_or(Value::Null);
        self.ring.push_back(json!([t, pct, d.rate_mw, pw(1), pw(2), pv(1), pv(2), d.rate_mah()]));
        while self.ring.len() > RING_MAX { self.ring.pop_front(); }
    }

    /// Current values of every changeable daemon setting (so the Settings tab shows what is really active).
    pub fn settings_snapshot(cfg: &Config) -> Value {
        let ini = Config::read_text(&cfg.path).map(|t| Ini::parse(&t)).unwrap_or_default();
        let mut m = Map::new();
        for def in settings::DEFS.iter().filter(|d| !settings::is_tray(d.key) && !settings::is_control(d.key)) {
            let (sec, key) = def.key.split_once('.').unwrap_or(("", def.key));
            let raw = ini.get(sec, key).unwrap_or(def.default);
            m.insert(def.key.into(), json!(settings::validate(def.key, raw).unwrap_or_else(|_| def.default.to_string())));
        }
        Value::Object(m)
    }

    /// Handle a pending settings request.  Returns true when config.ini was changed.
    pub fn process_requests(&mut self, cfg: &Config, now: u64) -> bool {
        let path = request_path(&cfg.log_dir);
        let Ok(meta) = std::fs::metadata(&path) else { return false };
        let oversized = meta.len() > MAX_REQUEST_BYTES;
        let text = if oversized { String::new() } else { std::fs::read_to_string(&path).unwrap_or_default() };
        let _ = std::fs::remove_file(&path); // consumed (also when invalid): a request is only ever processed once
        let fail = |this: &mut Live, id: u64, msg: String, code: &str| {
            crate::log_warn!("[{code}] settings request refused: {msg}");
            this.last_apply = json!({ "id": id, "ts": now, "ok": false, "applied": [], "errors": [msg] });
            false
        };
        if oversized { return fail(self, 0, "request file too large".into(), "BT-K310"); }
        let v: Value = match serde_json::from_str(&text) { Ok(v) => v, Err(_) => return fail(self, 0, "unreadable request".into(), "BT-K310") };
        let id = v.get("id").and_then(|x| x.as_u64()).unwrap_or(0);
        if !ct_eq(v.get("n").and_then(|x| x.as_str()).unwrap_or(""), &self.nonce) {
            return fail(self, id, "security token does not match this service run - reload the dashboard page and try again".into(), "BT-K311");
        }
        if id <= self.last_id { return fail(self, id, "stale or repeated request ignored".into(), "BT-K311"); }
        if now.saturating_sub(v.get("ts").and_then(|x| x.as_u64()).unwrap_or(0)) > 600 { return fail(self, id, "request is older than 10 minutes - press Apply again".into(), "BT-K311"); }
        self.last_id = id;
        let Some(arr) = v.get("set").and_then(|x| x.as_array()) else { return fail(self, id, "no settings in request".into(), "BT-K310") };
        if arr.is_empty() || arr.len() > settings::MAX_SETS { return fail(self, id, "wrong number of settings".into(), "BT-K310"); }
        let mut changes: Vec<(String, String)> = vec![];
        let mut errors: Vec<String> = vec![];
        let mut holds: Vec<(String, String)> = vec![]; // CONTROL.* pseudo-settings → control.json
        for e in arr {
            let (Some(k), Some(val)) = (e.get(0).and_then(|x| x.as_str()), e.get(1).and_then(|x| x.as_str())) else { errors.push("malformed entry".into()); continue };
            if settings::is_tray(k) { continue; } // per-user applet settings are handled by battery_tray.exe itself
            if settings::is_control(k) {
                match settings::validate(k, val) { Ok(n) => holds.push((settings::find(k).map(|d| d.key).unwrap_or(k).to_string(), n)), Err(e) => errors.push(e) }
                continue;
            }
            match settings::validate(k, val) { Ok(n) => changes.push((settings::find(k).map(|d| d.key).unwrap_or(k).to_string(), n)), Err(e) => errors.push(e) }
        }
        if !errors.is_empty() {
            crate::log_warn!("[BT-K310] settings request refused: {}", errors.join("; "));
            self.last_apply = json!({ "id": id, "ts": now, "ok": false, "applied": [], "errors": errors });
            return false;
        }
        // Manual holds: applied first (all validated already), independent of config.ini.
        let mut applied: Vec<Value> = vec![];
        if !holds.is_empty() {
            let r = crate::control::update(&cfg.log_dir, now, |c| {
                for (k, v) in &holds {
                    let h = crate::control::parse_hold(v).unwrap_or(None);
                    if k.ends_with("plug1_hold") { c.hold[0] = h; } else { c.hold[1] = h; }
                }
            });
            if let Err(e) = r { return fail(self, id, format!("could not write control.json: {e}"), "BT-K310"); }
            crate::log_info!("⚙  Manual hold set from the dashboard: {}", holds.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join(", "));
            applied.extend(holds.iter().map(|(k, v)| json!([k, v])));
        }
        if changes.is_empty() {
            self.last_apply = json!({ "id": id, "ts": now, "ok": true, "applied": applied, "errors": [] });
            return false;
        }
        let mut cfg_text = match Config::read_text(&cfg.path) { Ok(t) => t, Err(e) => return fail(self, id, e, "BT-K310") };
        for (k, val) in &changes {
            let (sec, key) = k.split_once('.').unwrap_or(("", k));
            cfg_text = crate::cfgedit::set_key(&cfg_text, sec, key, val);
        }
        match crate::cfgedit::apply(&cfg.path, &cfg_text) {
            Ok(_) => {
                crate::log_info!("⚙  Settings applied from the dashboard: {}", changes.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join(", "));
                applied.extend(changes.iter().map(|(k, v)| json!([k, v])));
                self.last_apply = json!({ "id": id, "ts": now, "ok": true, "applied": applied, "errors": [] });
                true
            }
            Err(e) => fail(self, id, format!("not applied - the combination is invalid: {e}"), "BT-K310"),
        }
    }

    /// Atomically publish the snapshot.  Errors are returned (never fatal).
    pub fn write(&self, cfg: &Config, snap: Value) -> Result<(), String> {
        let mut doc = snap;
        doc["v"] = json!(1);
        doc["nonce"] = json!(self.nonce);
        doc["started"] = json!(self.started);
        doc["settings"] = Self::settings_snapshot(cfg);
        doc["config_error"] = json!(self.config_error);
        doc["alerts"] = json!(crate::status::alerts_limited(&cfg.log_dir, 0, 100).iter().rev()
            .map(|a| json!({ "id": a.id, "ts": a.ts, "sev": a.sev, "title": a.title, "msg": a.msg })).collect::<Vec<_>>());
        doc["apply"] = self.last_apply.clone();
        doc["ring"] = Value::Array(self.ring.iter().cloned().collect());
        let body = doc.to_string().replace('\u{2028}', "\\u2028").replace('\u{2029}', "\\u2029");
        // The dashboard loads control/tray_live.js too; until the tray applet has written it, publish an empty stub
        // so the browser does not log a "file not found" error on every refresh.
        let tl = cfg.log_dir.join("control").join("tray_live.js");
        if !tl.exists() {
            let _ = std::fs::create_dir_all(cfg.log_dir.join("control"));
            let _ = std::fs::write(&tl, "window.BT_TRAY=null;\n");
        }
        write_replace(&cfg.log_dir.join(LIVE_FILE), &format!("window.BT_LIVE={body};\n"))
    }
}

/// Atomically replace `path` (write `<path>.tmp`, rename over it).  On Windows the rename can fail for a moment when
/// a browser/antivirus has the old file open; retry a few times, then fall back to an in-place write so the dashboard
/// never keeps showing data that is minutes old.
pub fn write_replace(path: &Path, text: &str) -> Result<(), String> {
    let tmp = PathBuf::from(format!("{}.tmp", path.display()));
    std::fs::write(&tmp, text).map_err(|e| format!("{}: {e}", tmp.display()))?;
    let mut last = String::new();
    for i in 0..4 {
        match std::fs::rename(&tmp, path) {
            Ok(_) => return Ok(()),
            Err(e) => { last = e.to_string(); std::thread::sleep(std::time::Duration::from_millis(15 * (i + 1))); }
        }
    }
    let r = std::fs::write(path, text).map_err(|e| format!("{}: {e} (rename: {last})", path.display()));
    let _ = std::fs::remove_file(&tmp);
    r
}

#[cfg(test)]
mod tests {
    use super::*;
    fn setup(tag: &str) -> (Config, PathBuf) {
        let d = std::env::temp_dir().join(format!("bt_live_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("logs").join("control")).unwrap();
        let ini = d.join("config.ini");
        std::fs::write(&ini, "[DAEMON]\nlog_directory = ./logs\n[SMART_CHARGING_AUTOMATION]\nturn_on_below = 15\nturn_off_above = 75\n[SMART_PLUG_1]\nlocal_key = SECRET;#KEY\n").unwrap();
        (Config::load(&ini).unwrap(), d)
    }
    fn req(cfg: &Config, n: &str, id: u64, ts: u64, sets: &[(&str, &str)]) {
        let v = json!({"n": n, "id": id, "ts": ts, "set": sets.iter().map(|(k, v)| json!([k, v])).collect::<Vec<_>>()});
        std::fs::write(request_path(&cfg.log_dir), v.to_string()).unwrap();
    }
    #[test]
    fn applies_valid_request_and_refuses_everything_else() {
        let (cfg, d) = setup("apply");
        let mut l = Live::new(1000);
        assert_eq!(l.nonce.len(), 32);
        // wrong nonce
        req(&cfg, "0000", 1, 1000, &[("SMART_CHARGING_AUTOMATION.turn_off_above", "80")]);
        assert!(!l.process_requests(&cfg, 1000)); assert_eq!(l.last_apply["ok"], false);
        assert!(!request_path(&cfg.log_dir).exists(), "request consumed even when refused");
        assert!(std::fs::read_to_string(&cfg.path).unwrap().contains("turn_off_above = 75"));
        // good request
        let n = l.nonce.clone();
        req(&cfg, &n, 2, 1000, &[("SMART_CHARGING_AUTOMATION.turn_off_above", "80"), ("VISUALIZER.live_interval_seconds", "10"), ("TRAY.font", "Georgia")]);
        assert!(l.process_requests(&cfg, 1005));
        let t = std::fs::read_to_string(&cfg.path).unwrap();
        assert!(t.contains("turn_off_above = 80") && t.contains("live_interval_seconds = 10") && !t.contains("Georgia"), "tray keys are not written to config.ini");
        assert!(t.contains("local_key = SECRET;#KEY"), "secrets untouched");
        assert_eq!(l.last_apply["ok"], true); assert_eq!(l.last_apply["applied"].as_array().unwrap().len(), 2);
        // replay
        req(&cfg, &n, 2, 1000, &[("SMART_CHARGING_AUTOMATION.turn_off_above", "90")]);
        assert!(!l.process_requests(&cfg, 1006)); assert!(std::fs::read_to_string(&cfg.path).unwrap().contains("turn_off_above = 80"));
        // dangerous / unknown key
        for key in ["SMART_PLUG_1.local_key", "ARCHIVAL.seven_zip_path", "SMART_PLUG_1.ip_address", "NOPE.x"] {
            req(&cfg, &n, 10 + key.len() as u64, 1000, &[(key, "evil"), ("DAEMON.log_level", "debug")]);
            assert!(!l.process_requests(&cfg, 1010), "{key}");
            assert!(!std::fs::read_to_string(&cfg.path).unwrap().contains("evil") && !std::fs::read_to_string(&cfg.path).unwrap().contains("debug"), "all-or-nothing for {key}");
        }
        // invalid combination rejected by the real parser, file untouched
        req(&cfg, &n, 100, 1000, &[("SMART_CHARGING_AUTOMATION.turn_on_below", "90")]);
        assert!(!l.process_requests(&cfg, 1020)); assert!(l.last_apply["errors"][0].as_str().unwrap().contains("invalid"), "{}", l.last_apply);
        assert!(std::fs::read_to_string(&cfg.path).unwrap().contains("turn_on_below = 15"));
        // too old, too big, garbage
        req(&cfg, &n, 101, 100, &[("DAEMON.log_level", "debug")]);
        assert!(!l.process_requests(&cfg, 5000));
        std::fs::write(request_path(&cfg.log_dir), "x".repeat(20000)).unwrap(); assert!(!l.process_requests(&cfg, 5000));
        std::fs::write(request_path(&cfg.log_dir), "not json").unwrap(); assert!(!l.process_requests(&cfg, 5000));
        let _ = d;
    }
    #[test]
    fn live_file_has_no_secrets_and_snapshot_defaults() {
        let (cfg, _d) = setup("write");
        let mut l = Live::new(5);
        l.push_sample(6, Some(50), &BattDetail { rate_mw: Some(-9000), voltage_mv: Some(12000), ..Default::default() }, &[]);
        l.write(&cfg, json!({"ts": 7})).unwrap();
        let s = std::fs::read_to_string(cfg.log_dir.join(LIVE_FILE)).unwrap();
        assert!(s.starts_with("window.BT_LIVE={") && s.trim_end().ends_with(";"));
        assert!(!s.contains("SECRET") && !s.contains("local_key"));
        let v: Value = serde_json::from_str(&s["window.BT_LIVE=".len()..s.len() - 2]).unwrap();
        assert_eq!(v["settings"]["SMART_CHARGING_AUTOMATION.turn_off_above"], "75");
        assert_eq!(v["settings"]["VISUALIZER.live_updates"], "true", "defaults for keys absent from config.ini");
        assert_eq!(v["ring"][0][7], -750);
        for _ in 0..(RING_MAX + 50) { l.push_sample(1, None, &BattDetail::default(), &[]); }
        assert_eq!(l.ring.len(), RING_MAX);
    }
}
