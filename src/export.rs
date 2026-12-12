//! Decode the binary partitions, merge the three streams on a common timeline
//! and produce (a) CSV and (b) the JSON payload embedded in the dashboard.
//!
//! Merge rule: the union of all timestamps, sorted; each stream's last known
//! value is carried forward.  The engine writes battery + plug records with
//! the same cycle timestamp, so rows normally align exactly; extra "switch
//! event" records get their own row, which is what lets the dashboard mark the
//! exact moment a relay flipped.

use crate::config::Config;
use crate::records::*;
use crate::storage::{path_for, read_records, Stream};
use crate::timeutil::local_civil;
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PlugCol {
    pub have: bool,
    pub relay: bool,
    pub offline: bool,
    pub nometer: bool,
    pub v_dv: u16,
    pub i_ma: u16,
    pub p_dw: u16,
    pub e_wh: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Row {
    pub ts: u32,
    pub batt: u8,
    pub have_batt: bool,
    pub ac: bool,
    pub charging: bool,
    pub saver: bool,
    pub plug: [PlugCol; 2],
}

pub fn load(dir: &Path, months: &[String]) -> Vec<Row> {
    let mut batt: BTreeMap<u32, BatteryRec> = BTreeMap::new();
    let mut plugs: [BTreeMap<u32, PlugRec>; 2] = [BTreeMap::new(), BTreeMap::new()];
    for m in months {
        if let Ok(v) = read_records(&path_for(dir, Stream::Battery, m), BATT_LEN) {
            for r in v.iter().filter_map(|b| BatteryRec::decode(b)) {
                batt.insert(r.ts, r);
            }
        }
        for (i, s) in [Stream::Plug1, Stream::Plug2].into_iter().enumerate() {
            if let Ok(v) = read_records(&path_for(dir, s, m), PLUG_LEN) {
                for r in v.iter().filter_map(|b| PlugRec::decode(b)) {
                    plugs[i].insert(r.ts, r);
                }
            }
        }
    }
    let mut ts: Vec<u32> = batt.keys().copied().chain(plugs[0].keys().copied()).chain(plugs[1].keys().copied()).collect();
    ts.sort_unstable();
    ts.dedup();
    let mut rows = Vec::with_capacity(ts.len());
    let mut cur = Row::default();
    for t in ts {
        cur.ts = t;
        if let Some(b) = batt.get(&t) {
            cur.have_batt = b.pct <= 100;
            cur.batt = b.pct;
            cur.ac = b.flags & BF_AC != 0;
            cur.charging = b.flags & BF_CHARGING != 0;
            cur.saver = b.flags & BF_SAVER != 0;
        }
        for i in 0..2 {
            if let Some(p) = plugs[i].get(&t) {
                cur.plug[i] = PlugCol {
                    have: true,
                    relay: p.flags & PF_RELAY != 0,
                    offline: p.flags & PF_OFFLINE != 0,
                    nometer: p.flags & PF_NOMETER != 0,
                    v_dv: p.voltage_dv,
                    i_ma: p.current_ma,
                    p_dw: p.power_dw,
                    e_wh: p.energy_wh,
                };
            }
        }
        rows.push(cur);
    }
    rows
}

pub fn current_month_key() -> String {
    local_civil(crate::timeutil::now_unix()).ym()
}

pub fn all_months(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = Stream::ALL.iter().flat_map(|s| crate::storage::list_months(dir, *s)).collect();
    v.sort();
    v.dedup();
    v
}

fn opt_num(valid: bool, v: f64, dec: usize) -> String {
    if valid { format!("{v:.dec$}") } else { "null".into() }
}

fn push_col(out: &mut String, name: &str, vals: impl Iterator<Item = String>, last: bool) {
    out.push_str(&format!("\"{name}\":["));
    let mut first = true;
    for v in vals {
        if !first {
            out.push(',');
        }
        first = false;
        out.push_str(&v);
    }
    out.push(']');
    if !last {
        out.push(',');
    }
}

/// Column-oriented JSON (far smaller than an array of objects for ~86k rows/month).
pub fn to_json(rows: &[Row], cfg: &Config) -> String { to_json_with(rows, cfg, None) }

/// What `thin` did: rows older than `before` are one-per-`bucket` seconds; `from` = row count before thinning.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Thin { pub before: u32, pub bucket: u32, pub from: usize }

/// Keep the dashboard page small for years of data: rows of the last `FULL_RES_SECS` stay as they are; older rows are
/// reduced to one per time bucket (5 min, growing until the total fits `max_rows`).  A row is ALWAYS kept where the
/// state changes (relay, offline, AC, charging, plug presence), so switch events and offline periods survive.
/// The files on disk are never touched - only what is embedded in the page.
pub const FULL_RES_SECS: u32 = 14 * 86400;
pub const DASH_MAX_ROWS: usize = 150_000;
pub fn thin(rows: &[Row], max_rows: usize) -> (Vec<Row>, Option<Thin>) {
    if rows.len() <= max_rows { return (rows.to_vec(), None); }
    let end = rows.last().map(|r| r.ts).unwrap_or(0);
    let before = end.saturating_sub(FULL_RES_SECS);
    let split = rows.partition_point(|r| r.ts < before);
    let sig = |r: &Row| (r.ac, r.charging, r.have_batt, r.plug[0].have, r.plug[0].relay, r.plug[0].offline, r.plug[1].have, r.plug[1].relay, r.plug[1].offline);
    let mut out = Vec::new();
    for bucket in [300u32, 900, 1800, 3600, 7200, 21_600] {
        out.clear();
        let mut last_b = u32::MAX;
        for (k, r) in rows[..split].iter().enumerate() {
            let b = r.ts / bucket;
            if b != last_b || k == 0 || sig(r) != sig(&rows[k - 1]) { out.push(*r); last_b = b; }
        }
        if out.len() + (rows.len() - split) <= max_rows || bucket == 21_600 {
            out.extend_from_slice(&rows[split..]);
            return (out, Some(Thin { before, bucket, from: rows.len() }));
        }
    }
    (rows.to_vec(), None)
}

pub fn to_json_with(rows: &[Row], cfg: &Config, thin: Option<Thin>) -> String {
    let mut o = String::with_capacity(rows.len() * 80 + 512);
    let esc = |s: &str| serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into());
    o.push_str(&format!(
        "{{\"meta\":{{\"currency\":{},\"tariff\":{},\"interval\":{},\"names\":[{},{}],\"lowThreshold\":{},\"turnOn\":{},\"turnOff\":{},\"generated\":{}{}}},\"cols\":{{",
        esc(&cfg.visual.currency), cfg.visual.cost_per_kwh, cfg.poll_secs,
        esc(&cfg.plugs[0].name), esc(&cfg.plugs[1].name), cfg.tray.low_threshold,
        cfg.charge.turn_on_below, cfg.charge.turn_off_above, crate::timeutil::now_unix(),
        thin.map(|t| format!(",\"thin\":{{\"before\":{},\"bucket\":{},\"from\":{}}}", t.before, t.bucket, t.from)).unwrap_or_default()
    ));
    push_col(&mut o, "ts", rows.iter().map(|r| r.ts.to_string()), false);
    push_col(&mut o, "b", rows.iter().map(|r| if r.have_batt { r.batt.to_string() } else { "null".into() }), false);
    push_col(&mut o, "ac", rows.iter().map(|r| (r.ac as u8).to_string()), false);
    push_col(&mut o, "ch", rows.iter().map(|r| (r.charging as u8).to_string()), false);
    for i in 0..2 {
        let n = i + 1;
        let on = |r: &Row| r.plug[i].have && !r.plug[i].offline;
        push_col(&mut o, &format!("r{n}"), rows.iter().map(|r| if r.plug[i].have { (r.plug[i].relay as u8).to_string() } else { "null".into() }), false);
        push_col(&mut o, &format!("o{n}"), rows.iter().map(|r| if r.plug[i].have { (r.plug[i].offline as u8).to_string() } else { "null".into() }), false);
        push_col(&mut o, &format!("w{n}"), rows.iter().map(|r| opt_num(on(r) && r.plug[i].p_dw != NA, r.plug[i].p_dw as f64 / 10.0, 1)), false);
        push_col(&mut o, &format!("v{n}"), rows.iter().map(|r| opt_num(on(r) && r.plug[i].v_dv != NA, r.plug[i].v_dv as f64 / 10.0, 1)), false);
        push_col(&mut o, &format!("i{n}"), rows.iter().map(|r| opt_num(on(r) && r.plug[i].i_ma != NA, r.plug[i].i_ma as f64, 0)), i == 1);
    }
    o.push_str("}}");
    o
}

pub fn to_csv(rows: &[Row]) -> String {
    let mut o = String::from("unix_ts,local_time,battery_pct,ac_online,charging,battery_saver");
    for n in 1..=2 {
        o.push_str(&format!(",plug{n}_relay,plug{n}_state,plug{n}_V,plug{n}_mA,plug{n}_W,plug{n}_Wh"));
    }
    o.push('\n');
    for r in rows {
        o.push_str(&format!("{},{},{},{},{},{}", r.ts, local_civil(r.ts).stamp(),
            if r.have_batt { r.batt.to_string() } else { String::new() }, r.ac as u8, r.charging as u8, r.saver as u8));
        for p in &r.plug {
            if !p.have {
                o.push_str(",,,,,,");
                continue;
            }
            let state = if p.offline { "offline" } else if p.nometer { "online-unmetered" } else { "online" };
            let f = |valid: bool, v: f64, d: usize| if valid { format!("{v:.d$}") } else { String::new() };
            let live = !p.offline;
            o.push_str(&format!(",{},{},{},{},{},{}", p.relay as u8, state,
                f(live && p.v_dv != NA, p.v_dv as f64 / 10.0, 1),
                f(live && p.i_ma != NA, p.i_ma as f64, 0),
                f(live && p.p_dw != NA, p.p_dw as f64 / 10.0, 1),
                if live { p.e_wh.to_string() } else { String::new() }));
        }
        o.push('\n');
    }
    o
}


// ═══════════════════════ v2.6: per-session view data (loaded by the page only when used) ═══════════════════════
//
// The page embeds an OVERVIEW of all history (bucket averages that keep every state change, plus the newest days at full
// resolution).  Full-resolution months are written as small script files into `<export dir>\view\` only for the
// dashboard run that needs them: when the page is opened the folder is emptied and a new session id is drawn; the page
// asks for further months through a `batterytelemetry://view?...` link (battery_tray.exe → `battery_telemetry.exe view`).
// Nothing in `view\` is kept: the next dashboard run, or the service after 24 h, removes it.

pub const VIEW_DIR: &str = "view";
pub const VIEW_KINDS: [&str; 3] = ["hist", "hw", "cloud"];
/// days at the newest end that the overview keeps at full resolution
pub const OV_FULL_DAYS: u32 = 3;
pub const OV_TARGET_ROWS: u64 = 40_000;

pub fn view_dir(cfg: &Config) -> std::path::PathBuf { cfg.export_dir.join(VIEW_DIR) }

fn is_view_file(n: &str) -> bool { n == "session.txt" || (n.ends_with(".js") && (n.contains("_hist_") || n.contains("_hw_") || n.contains("_cloud_"))) || n.ends_with(".js.part") }

/// Remove the files of earlier dashboard runs (only files this feature writes; anything else in the folder stays).
pub fn view_clear(dir: &Path, older_than: Option<u32>) -> usize {
    let now = crate::timeutil::now_unix() as u64;
    let mut n = 0;
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        if !is_view_file(&name) { continue; }
        if let Some(age) = older_than {
            let m = e.metadata().ok().and_then(|m| m.modified().ok()).and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs()).unwrap_or(0);
            if now.saturating_sub(m) < age as u64 { continue; }
        }
        if std::fs::remove_file(e.path()).is_ok() { n += 1; }
    }
    n
}

/// A new session: empty the view folder and record the id the page will use.
pub fn view_new_session(cfg: &Config) -> String {
    let dir = view_dir(cfg);
    let _ = std::fs::create_dir_all(&dir);
    view_clear(&dir, None);
    let b: [u8; 8] = crate::tuya::random_bytes();
    let sid: String = b.iter().map(|x| format!("{x:02x}")).collect();
    let _ = std::fs::write(dir.join("session.txt"), &sid);
    sid
}

pub fn view_session(cfg: &Config) -> Option<String> {
    std::fs::read_to_string(view_dir(cfg).join("session.txt")).ok().map(|s| s.trim().to_string()).filter(|s| s.len() == 16 && s.bytes().all(|b| b.is_ascii_hexdigit()))
}

pub fn view_file(sid: &str, kind: &str, ym: &str) -> String { format!("{sid}_{kind}_{ym}.js") }

/// `2026_12` / `2026-12` → `2026_12` (validated).
pub fn norm_month(m: &str) -> Option<String> {
    let m = m.replace('-', "_");
    let ok = m.len() == 7 && m.as_bytes()[4] == b'_' && m[..4].parse::<u32>().map_or(false, |y| (2000..2200).contains(&y)) && m[5..].parse::<u32>().map_or(false, |x| (1..=12).contains(&x));
    ok.then_some(m)
}

fn cols_json(rows: &[Row]) -> String {
    let mut o = String::with_capacity(rows.len() * 70 + 64);
    o.push('{');
    push_col(&mut o, "ts", rows.iter().map(|r| r.ts.to_string()), false);
    push_col(&mut o, "b", rows.iter().map(|r| if r.have_batt { r.batt.to_string() } else { "null".into() }), false);
    push_col(&mut o, "ac", rows.iter().map(|r| (r.ac as u8).to_string()), false);
    push_col(&mut o, "ch", rows.iter().map(|r| (r.charging as u8).to_string()), false);
    for i in 0..2 {
        let n = i + 1;
        let on = |r: &Row| r.plug[i].have && !r.plug[i].offline;
        push_col(&mut o, &format!("r{n}"), rows.iter().map(|r| if r.plug[i].have { (r.plug[i].relay as u8).to_string() } else { "null".into() }), false);
        push_col(&mut o, &format!("o{n}"), rows.iter().map(|r| if r.plug[i].have { (r.plug[i].offline as u8).to_string() } else { "null".into() }), false);
        push_col(&mut o, &format!("w{n}"), rows.iter().map(|r| opt_num(on(r) && r.plug[i].p_dw != NA, r.plug[i].p_dw as f64 / 10.0, 1)), false);
        push_col(&mut o, &format!("v{n}"), rows.iter().map(|r| opt_num(on(r) && r.plug[i].v_dv != NA, r.plug[i].v_dv as f64 / 10.0, 1)), false);
        push_col(&mut o, &format!("i{n}"), rows.iter().map(|r| opt_num(on(r) && r.plug[i].i_ma != NA, r.plug[i].i_ma as f64, 0)), i == 1);
    }
    o.push('}');
    o
}

/// Write one month of one kind for session `sid`.  Returns the number of records written.
pub fn view_write(cfg: &Config, sid: &str, kind: &str, ym: &str) -> std::io::Result<usize> {
    let dir = view_dir(cfg);
    std::fs::create_dir_all(&dir)?;
    let (n, body) = match kind {
        "hist" => { let rows = load(&cfg.log_dir, &[ym.to_string()]); (rows.len(), cols_json(&rows)) }
        "hw" => { let (n, j) = crate::hw::month_json(&cfg.log_dir, ym); (n, j) }
        // `ym` is a cloud device reference here: that device's complete history (every hourly value and event)
        "cloud" => {
            let devs: Vec<_> = crate::cloud::load_all(&cfg.log_dir).into_iter().filter(|d| d.id == ym).collect();
            if devs.is_empty() { return Err(std::io::Error::new(std::io::ErrorKind::NotFound, "no such cloud device")); }
            let j = crate::cloud::to_dashboard_json(&devs, usize::MAX, usize::MAX);
            (devs[0].events.len(), j[0].to_string())
        }
        _ => return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "unknown kind")),
    };
    let js = format!("window.BT_VIEW&&window.BT_VIEW({},{},{},{});\n", serde_json::json!(sid), serde_json::json!(kind), serde_json::json!(if kind == "cloud" { ym.to_string() } else { ym.replace('_', "-") }), body.replace('<', "\\u003c"));
    let path = dir.join(view_file(sid, kind, ym));
    let part = path.with_extension("js.part");
    std::fs::write(&part, js)?;
    std::fs::rename(&part, &path)?;
    Ok(n)
}

/// Bucket averages that keep every state change (relay, offline, AC, charging, plug presence): rows older than
/// `full_from` become one row per `bucket` seconds (average power / voltage / current, last battery %), newer rows stay.
#[derive(Default)]
struct OvAcc { r: Option<Row>, bucket: u32, n: [u32; 2], p: [f64; 2], v: [f64; 2], i: [f64; 2], np: [u32; 2], nv: [u32; 2], ni: [u32; 2] }
impl OvAcc {
    fn sig(r: &Row) -> (bool, bool, bool, bool, bool, bool, bool, bool, bool) { (r.ac, r.charging, r.have_batt, r.plug[0].have, r.plug[0].relay, r.plug[0].offline, r.plug[1].have, r.plug[1].relay, r.plug[1].offline) }
    fn flush(&mut self, out: &mut Vec<Row>) {
        if let Some(mut r) = self.r.take() {
            for k in 0..2 {
                if self.np[k] > 0 { r.plug[k].p_dw = (self.p[k] / self.np[k] as f64).round().min(65_534.0) as u16; }
                if self.nv[k] > 0 { r.plug[k].v_dv = (self.v[k] / self.nv[k] as f64).round().min(65_534.0) as u16; }
                if self.ni[k] > 0 { r.plug[k].i_ma = (self.i[k] / self.ni[k] as f64).round().min(65_534.0) as u16; }
            }
            out.push(r);
        }
        *self = OvAcc { bucket: self.bucket, ..Default::default() };
    }
    fn push(&mut self, row: &Row, bucket: u32, out: &mut Vec<Row>) {
        let b = row.ts / bucket;
        let same = self.r.map_or(false, |r| r.ts / bucket == b && Self::sig(&r) == Self::sig(row));
        if !same { self.flush(out); self.r = Some(*row); }
        let r = self.r.as_mut().unwrap();
        r.batt = row.batt; r.have_batt = row.have_batt; r.saver = row.saver;
        for k in 0..2 {
            let pc = &row.plug[k];
            if pc.have && !pc.offline {
                if pc.p_dw != NA { self.p[k] += pc.p_dw as f64; self.np[k] += 1; }
                if pc.v_dv != NA { self.v[k] += pc.v_dv as f64; self.nv[k] += 1; }
                if pc.i_ma != NA { self.i[k] += pc.i_ma as f64; self.ni[k] += 1; }
            }
            self.n[k] += 1;
            r.plug[k].e_wh = pc.e_wh;
        }
    }
}

/// What the page gets about the whole history.
pub struct Overview { pub rows: Vec<Row>, pub bucket: u32, pub full_from: u32, pub total: usize, pub months: Vec<(String, u32, u32, usize)>, pub daily: String }

/// One pass over every month, one month in memory at a time.
pub fn overview(cfg: &Config) -> Overview {
    let months = all_months(&cfg.log_dir);
    let now = crate::timeutil::now_unix();
    let first = months.first().and_then(|m| Some((m[..4].parse::<i64>().ok()?, m[5..].parse::<i64>().ok()?)));
    let span = first.map(|(y, mo)| { let (cy, cm) = { let c = local_civil(now); (c.year as i64, c.month as i64) }; ((cy - y) * 12 + cm - mo + 1).max(1) as u64 * 31 * 86_400 }).unwrap_or(86_400);
    let want = span / OV_TARGET_ROWS;
    let bucket = [300u32, 600, 900, 1800, 3600, 7200, 10_800, 21_600, 43_200, 86_400].into_iter().find(|b| *b as u64 >= want).unwrap_or(86_400);
    let full_from = now.saturating_sub(OV_FULL_DAYS * 86_400);
    let gap = (cfg.poll_secs as u32).max(1) * 3;
    let mut out = Vec::new();
    let mut acc = OvAcc::default();
    let mut meta = vec![];
    let mut total = 0;
    // exact per-day energy per plug (same rule as the page: trapezoid between readings at most 3 polls apart)
    let mut daily: BTreeMap<String, [f64; 2]> = BTreeMap::new();
    let (mut day_key, mut day_end) = (String::new(), 0u32);
    let mut prev: Option<Row> = None;
    for m in &months {
        let rows = load(&cfg.log_dir, std::slice::from_ref(m));
        if rows.is_empty() { continue; }
        total += rows.len();
        meta.push((m.clone(), rows[0].ts, rows[rows.len() - 1].ts, rows.len()));
        for r in &rows {
            if r.ts >= day_end {
                let c = local_civil(r.ts);
                day_key = format!("{:04}-{:02}-{:02}", c.year, c.month, c.day);
                day_end = r.ts + 86_400 - (c.hour * 3600 + c.min * 60 + c.sec);
            }
            if let Some(p) = prev {
                let dt = r.ts.saturating_sub(p.ts);
                if dt > 0 && dt <= gap {
                    for k in 0..2 {
                        let ok = |x: &Row| x.plug[k].have && !x.plug[k].offline && x.plug[k].p_dw != NA;
                        if ok(&p) && ok(r) { daily.entry(day_key.clone()).or_default()[k] += (p.plug[k].p_dw as f64 + r.plug[k].p_dw as f64) / 20.0 * dt as f64 / 3.6e6; }
                    }
                }
            }
            // v2.6.1: a real gap (no reading for more than 3 polls) becomes an explicit empty row, so a chart never
            // draws a line across it — averaged buckets would otherwise bridge gaps up to 3 buckets long ("ghost" traces)
            if let Some(p) = prev { if r.ts.saturating_sub(p.ts) > gap && r.ts < full_from {
                acc.flush(&mut out);
                // same states as the last reading (so switch events stay continuous), no values (so lines break)
                let mut g = p;
                g.ts = p.ts + 1;
                g.have_batt = false;
                for k in 0..2 { g.plug[k].p_dw = NA; g.plug[k].v_dv = NA; g.plug[k].i_ma = NA; }
                out.push(g);
            } }
            prev = Some(*r);
            if r.ts >= full_from { acc.flush(&mut out); out.push(*r); } else { acc.push(r, bucket, &mut out); }
        }
    }
    acc.flush(&mut out);
    let d = format!("{{\"d\":{},\"e1\":[{}],\"e2\":[{}]}}", serde_json::json!(daily.keys().collect::<Vec<_>>()),
        daily.values().map(|v| format!("{:.5}", v[0])).collect::<Vec<_>>().join(","), daily.values().map(|v| format!("{:.5}", v[1])).collect::<Vec<_>>().join(","));
    Overview { rows: out, bucket, full_from, total, months: meta, daily: d }
}

/// The dashboard single-page app (assets/dashboard.html): tabs Overview, Battery, Plugs, Energy,
/// Cloud history, Explorer and Settings.  See DEVELOPER.md "Dashboard" for the data contract.
pub const DASHBOARD_TEMPLATE: &str = include_str!("../assets/dashboard.html");

/// `file:///C:/Program%20Files/x/live.js` style URL for a local path (so the page can load the live data
/// files with a <script> tag, which — unlike fetch() — works from a file:// page).
pub fn file_url(p: &Path) -> String {
    let s = p.to_string_lossy().replace('\\', "/");
    let mut enc = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' | b':' | b'(' | b')' | b'!' | b'$' | b',' | b';' | b'=' | b'@' | b'+' => enc.push(b as char),
            _ => enc.push_str(&format!("%{b:02X}")),
        }
    }
    if enc.starts_with('/') { format!("file://{enc}") } else { format!("file:///{enc}") }
}

/// Everything the page needs besides the history columns.
pub struct DashOpts {
    /// tab to open first (overview|battery|plugs|energy|cloud|explorer|settings)
    pub tab: String,
}

/// Build the self-contained HTML page.
pub fn dashboard_html(rows: &[Row], cfg: &Config, opts: &DashOpts) -> String {
    let (thin_rows, thin_info) = thin(rows, DASH_MAX_ROWS);
    page(to_json_with(&thin_rows, cfg, thin_info), "null".into(), cfg, opts)
}

/// v2.6: the page for one dashboard run: overview embedded, full-resolution months on request (see `view_*`).
/// The newest month of each kind is written right away (most views look at recent days).
pub fn dashboard_session(cfg: &Config, opts: &DashOpts) -> (String, usize) {
    let ov = overview(cfg);
    let sid = view_new_session(cfg);
    let hwm = crate::hw::months(&cfg.log_dir);
    let mut pre = vec![];
    if let Some(m) = ov.months.last() { if view_write(cfg, &sid, "hist", &m.0).is_ok() { pre.push(format!("hist:{}", m.0.replace('_', "-"))); } }
    if let Some(m) = hwm.last() { if view_write(cfg, &sid, "hw", &m.0).is_ok() { pre.push(format!("hw:{}", m.0.replace('_', "-"))); } }
    let mut hist = to_json_with(&ov.rows, cfg, None);
    // meta.ov describes the overview resolution (replaces v2.5's meta.thin)
    let ovm = format!(",\"ov\":{{\"bucket\":{},\"full_from\":{},\"total\":{}}}", ov.bucket, ov.full_from, ov.total);
    if let Some(i) = hist.find(",\"generated\":") { let j = hist[i + 1..].find(|c: char| c == ',' || c == '}').map(|k| i + 1 + k).unwrap_or(i); hist.insert_str(j, &ovm); }
    let mj = |v: &[(String, u32, u32, usize)]| serde_json::Value::Array(v.iter().map(|m| serde_json::json!([m.0.replace('_', "-"), m.1, m.2, m.3])).collect());
    let view = format!("{{\"sid\":{},\"base\":{},\"hist\":{},\"hw\":{},\"pre\":{},\"daily\":{}}}", serde_json::json!(sid),
        serde_json::json!(file_url(&view_dir(cfg)) + "/"), mj(&ov.months), mj(&hwm), serde_json::json!(pre), ov.daily);
    (page(hist, view, cfg, opts), ov.total)
}

fn page(hist: String, view: String, cfg: &Config, opts: &DashOpts) -> String {
    let cloud = crate::cloud::load_all(&cfg.log_dir);
    let cloud_json = crate::cloud::to_dashboard_json(&cloud, 60, 5000);
    // v2.5: the battery-health analysis as of page generation; the page refreshes it from health.js when it changes
    let health_json = crate::health::analyse(&crate::health::Db::load(&cfg.log_dir), crate::timeutil::now_unix(),
        if cfg.battery_enabled { crate::battery::read_detail().filter(|d| d.full_mwh.is_some()) } else { None }.as_ref()).to_string();
    let exe_dir = std::env::current_exe().ok().and_then(|e| e.parent().map(|p| p.to_path_buf())).unwrap_or_default();
    let boot = format!(
        "{{\"history\":{},\"view\":{},\"fonts\":{},\"cloud\":{},\"health\":{},\"hw\":{},\"hwinfo\":{},\"schema\":{},\"config\":{},\"liveUrl\":{},\"trayUrl\":{},\"healthUrl\":{},\"logDir\":{},\"exportDir\":{},\"exeDir\":{},\"tab\":{},\"version\":{}}}",
        hist, view, serde_json::json!(crate::fonts::installed()), cloud_json, health_json, crate::hw::dashboard_json(&cfg.log_dir, crate::timeutil::now_unix()), crate::hw::info_json(cfg), crate::settings::schema_json(), crate::live::Live::settings_snapshot(cfg),
        serde_json::json!(file_url(&cfg.log_dir.join("live.js"))), serde_json::json!(file_url(&cfg.log_dir.join("control").join("tray_live.js"))), serde_json::json!(file_url(&cfg.log_dir.join(crate::health::REPORT_JS))),
        serde_json::json!(cfg.log_dir.display().to_string()), serde_json::json!(cfg.export_dir.display().to_string()),
        serde_json::json!(exe_dir.display().to_string()), serde_json::json!(opts.tab), serde_json::json!(env!("CARGO_PKG_VERSION")),
    );
    // SECURITY: the JSON is embedded inside <script>.  Escaping every '<' (and the JS line separators)
    // makes it impossible for any value — e.g. a plug name from config.ini — to close the script
    // element or open an HTML comment ("<!--").  \u003c is still valid JSON for the same character.
    let boot = boot.replace('<', "\\u003c").replace('\u{2028}', "\\u2028").replace('\u{2029}', "\\u2029");
    DASHBOARD_TEMPLATE.replace("/*__BOOT__*/null", &boot)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::Storage;
    use std::path::PathBuf;

    fn setup(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("bt_export_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    fn cfg() -> Config {
        Config::from_text("[SMART_PLUG_1]\nname=Laptop \"Charger\"\n", Path::new("c.ini")).unwrap()
    }

    #[test]
    fn merge_aligns_and_carries_forward() {
        let d = setup("merge");
        let mut st = Storage::new(&d).unwrap();
        let t0 = 1_794_009_600u32;
        for i in 0..4u32 {
            let ts = t0 + i * 30;
            st.append(Stream::Battery, ts, &BatteryRec { ts, pct: 40 + i as u8, flags: BF_AC | BF_CHARGING }.encode()).unwrap();
            let p = if i == 2 { PlugRec::offline(ts, true) } else {
                PlugRec { ts, voltage_dv: 2300, current_ma: 300, power_dw: 650 + i as u16, energy_wh: 10, flags: PF_RELAY } };
            st.append(Stream::Plug1, ts, &p.encode()).unwrap();
        }
        // extra event record between cycles
        let ev = t0 + 45;
        st.append(Stream::Plug1, ev, &PlugRec { ts: ev, voltage_dv: 2300, current_ma: 0, power_dw: 4, energy_wh: 10, flags: 0 }.encode()).unwrap();
        st.close();
        let rows = load(&d, &["2026_11".to_string()]);
        assert_eq!(rows.len(), 5);
        assert_eq!(rows[0].batt, 40);
        assert!(rows[1].plug[0].relay && !rows[1].plug[0].offline);
        assert_eq!(rows[2].ts, ev); // event row sits between cycles
        assert!(!rows[2].plug[0].relay); // relay flip visible
        assert_eq!(rows[2].batt, 41); // battery carried forward
        assert!(rows[3].plug[0].offline); // the offline cycle
        assert!(!rows[0].plug[1].have); // plug 2 absent
    }

    #[test]
    fn json_and_csv_shape() {
        let d = setup("fmt");
        let mut st = Storage::new(&d).unwrap();
        let ts = 1_794_009_600u32;
        st.append(Stream::Battery, ts, &BatteryRec { ts, pct: 55, flags: BF_AC }.encode()).unwrap();
        st.append(Stream::Plug1, ts, &PlugRec { ts, voltage_dv: 2305, current_ma: 283, power_dw: 652, energy_wh: 9, flags: PF_RELAY }.encode()).unwrap();
        st.append(Stream::Plug2, ts, &PlugRec::offline(ts, false).encode()).unwrap();
        st.close();
        let rows = load(&d, &["2026_11".to_string()]);
        let j = to_json(&rows, &cfg());
        let v: serde_json::Value = serde_json::from_str(&j).expect("valid JSON");
        assert_eq!(v["cols"]["ts"][0], 1_794_009_600u32);
        assert_eq!(v["cols"]["w1"][0], 65.2);
        assert_eq!(v["cols"]["v1"][0], 230.5);
        assert!(v["cols"]["w2"][0].is_null(), "offline plug has null power");
        assert_eq!(v["cols"]["o2"][0], 1);
        assert_eq!(v["meta"]["names"][0], "Laptop \"Charger\"");
        let csv = to_csv(&rows);
        let lines: Vec<&str> = csv.lines().collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].split(',').count(), lines[1].split(',').count());
        assert!(lines[1].contains("online,230.5,283,65.2,9"));
        assert!(lines[1].contains("offline"));
    }

    #[test]
    fn thinning_bounds_size_and_keeps_transitions() {
        let end = 1_800_000_000u32;
        let mut rows = vec![];
        for k in 0..400_000u32 {
            let ts = end - 400_000 * 30 + k * 30;
            let mut r = Row { ts, batt: 50, have_batt: true, ..Default::default() };
            r.plug[0].have = true; r.plug[0].relay = (k / 5000) % 2 == 0; // a relay flip every 5000 rows
            rows.push(r);
        }
        let (t, info) = thin(&rows, 150_000);
        let info = info.expect("thinned");
        assert!(t.len() <= 150_000 + 10, "{}", t.len());
        assert_eq!(t.last().unwrap().ts, end - 30, "newest row kept");
        let recent_from = end - FULL_RES_SECS;
        assert_eq!(t.iter().filter(|r| r.ts >= recent_from).count(), rows.iter().filter(|r| r.ts >= recent_from).count(), "last 14 days at full resolution");
        let flips = |v: &[Row]| v.windows(2).filter(|w| w[0].plug[0].relay != w[1].plug[0].relay).count();
        assert_eq!(flips(&t), flips(&rows), "every relay flip survives");
        assert!(info.bucket >= 300);
        assert!(thin(&rows[..1000], 150_000).1.is_none(), "small data untouched");
    }
    #[test]
    fn script_terminator_is_escaped() {
        let c = Config::from_text("[SMART_PLUG_1]\nname=</script><b>\n", Path::new("c.ini")).unwrap();
        let html = dashboard_html(&[], &c, &DashOpts { tab: "overview".into() });
        assert!(!html.contains("</script><b>"), "raw script terminator leaked");
        assert!(html.contains("\\u003c/script>"), "should be escaped");
        let c = Config::from_text("[SMART_PLUG_1]\nname=<!-- x\n", Path::new("c.ini")).unwrap();
        assert!(!dashboard_html(&[], &c, &DashOpts { tab: "overview".into() }).contains("<!-- x"));
    }
}
