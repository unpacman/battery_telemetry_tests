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
    let cloud = crate::cloud::load_all(&cfg.log_dir);
    let cloud_json = crate::cloud::to_dashboard_json(&cloud, 60, 5000);
    // v2.5: the battery-health analysis as of page generation; the page refreshes it from health.js when it changes
    let health_json = crate::health::analyse(&crate::health::Db::load(&cfg.log_dir), crate::timeutil::now_unix(),
        if cfg.battery_enabled { crate::battery::read_detail().filter(|d| d.full_mwh.is_some()) } else { None }.as_ref()).to_string();
    let exe_dir = std::env::current_exe().ok().and_then(|e| e.parent().map(|p| p.to_path_buf())).unwrap_or_default();
    let boot = format!(
        "{{\"history\":{},\"cloud\":{},\"health\":{},\"hw\":{},\"hwinfo\":{},\"schema\":{},\"config\":{},\"liveUrl\":{},\"trayUrl\":{},\"healthUrl\":{},\"logDir\":{},\"exportDir\":{},\"exeDir\":{},\"tab\":{},\"version\":{}}}",
        to_json_with(&thin_rows, cfg, thin_info), cloud_json, health_json, crate::hw::dashboard_json(&cfg.log_dir, crate::timeutil::now_unix()), crate::hw::info_json(cfg), crate::settings::schema_json(), crate::live::Live::settings_snapshot(cfg),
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
