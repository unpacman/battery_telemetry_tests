//! Offline import + local store of Tuya-cloud statistics (`bt-cloudstats-v1`), produced by
//! `tools/tuya_cloud.py`.  This is the home of everything the cloud knows that the 30 s local
//! recording does not: lifetime totals, daily/monthly/hourly energy statistics and event logs, for ALL
//! devices of the Smart Life account (not only the two plugs).
//!
//! SECURITY / SAFETY
//!   * Pure file processing: no network, no credentials.  The file contains no keys, device ids, IPs or MACs;
//!     devices are identified by a 10-hex reference (SHA-256 prefix of the device id).
//!   * Everything is validated and size-capped; text is sanitised; keys must be real dates; numbers finite.
//!   * Merge rule: a value for the same device/metric/period is REPLACED by the newer export (the cloud corrects
//!     recent days); periods missing from the new export are KEPT (history is never shrunk).  Events are a
//!     union by (time, code).  Every touched store file is backed up once per import as `*.pre-import`.
//!   * Store: `<log_dir>/cloud/dev_<ref>.json`, written atomically (tmp + rename).  The daemon never reads or
//!     writes this folder, so no service stop is needed.

use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub const MAX_IMPORT_BYTES: u64 = 128 * 1024 * 1024;
pub const MAX_DEVICES: usize = 64;
pub const MAX_POINTS: usize = 600_000;
pub const MAX_EVENTS: usize = 300_000;
pub const SCHEMA: &str = "bt-cloudstats-v1";

pub type Series = BTreeMap<String, BTreeMap<String, f64>>;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Dev {
    pub id: String,        // 10-hex reference
    pub name: String,
    pub category: String,
    pub product: String,
    pub oldest: String,    // YYYY-MM-DD
    pub plug: u8,          // 0 = not one of ours, else 1/2
    pub totals: BTreeMap<String, f64>,
    /// (exported_at, metric, value): lifetime totals over time
    pub totals_log: Vec<(u64, String, f64)>,
    pub monthly: Series,
    pub daily: Series,
    pub hourly: Series,
    /// (unix seconds, code, value, unit)
    pub events: Vec<(u32, String, Value, String)>,
    pub updated: u64,
}

#[derive(Debug, Default, PartialEq)]
pub struct Report {
    pub devices_new: usize,
    pub devices_updated: usize,
    pub points_added: usize,
    pub points_replaced: usize,
    pub events_added: usize,
    pub rejected: usize,
    pub names: Vec<String>,
}

/// Stable, non-reversible reference of a Tuya device id (same as the Python exporter).
pub fn device_ref(device_id: &str) -> String {
    let h = Sha256::digest(device_id.as_bytes());
    h.iter().take(5).map(|b| format!("{b:02x}")).collect()
}

fn clean_text(s: &str, max: usize) -> String {
    s.chars().filter(|c| !c.is_control()).take(max).collect::<String>().trim().to_string()
}

pub fn valid_ref(s: &str) -> bool {
    s.len() == 10 && s.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
}

/// `YYYY-MM`, `YYYY-MM-DD` or `YYYY-MM-DD HH:00` → true if it is a plausible calendar key of that kind.
fn valid_key(k: &str, kind: u8) -> bool {
    let b = k.as_bytes();
    let digits = |r: std::ops::Range<usize>| b.get(r).map_or(false, |s| s.iter().all(|c| c.is_ascii_digit()));
    let num = |r: std::ops::Range<usize>| k.get(r).and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
    let year_ok = digits(0..4) && (2000..=2100).contains(&num(0..4)) && b.get(4) == Some(&b'-') && digits(5..7) && (1..=12).contains(&num(5..7));
    match kind {
        0 => k.len() == 7 && year_ok,
        1 => k.len() == 10 && year_ok && b[7] == b'-' && digits(8..10) && (1..=31).contains(&num(8..10)),
        _ => k.len() == 16 && year_ok && b[7] == b'-' && digits(8..10) && (1..=31).contains(&num(8..10)) && b[10] == b' ' && digits(11..13) && num(11..13) < 24 && &k[13..] == ":00",
    }
}

fn parse_series(v: &Value, kind: u8, rejected: &mut usize, budget: &mut usize) -> Series {
    let mut out = Series::new();
    let Some(obj) = v.as_object() else { return out };
    for (metric, pts) in obj.iter().take(32) {
        let m = clean_text(metric, 48);
        if m.is_empty() { *rejected += 1; continue; }
        let Some(p) = pts.as_object() else { continue };
        for (k, x) in p {
            let n = x.as_f64().filter(|n| n.is_finite() && n.abs() < 1e12);
            match n {
                Some(n) if valid_key(k, kind) && *budget > 0 => { *budget -= 1; out.entry(m.clone()).or_default().insert(k.clone(), n); }
                _ => *rejected += 1,
            }
        }
    }
    out
}

pub fn parse(text: &str, _now: u64) -> Result<(u64, Vec<Dev>, usize), String> {
    let v: Value = serde_json::from_str(text).map_err(|e| format!("not valid JSON: {e}"))?;
    if v.get("schema").and_then(|s| s.as_str()) != Some(SCHEMA) {
        return Err(format!("unsupported file (schema must be \"{SCHEMA}\")"));
    }
    let exported = v.get("exported_at").and_then(|x| x.as_u64()).unwrap_or(0);
    let arr = v.get("devices").and_then(|d| d.as_array()).ok_or("`devices` must be a list")?;
    if arr.len() > MAX_DEVICES { return Err(format!("too many devices ({} > {MAX_DEVICES})", arr.len())); }
    let (mut rejected, mut devs) = (0usize, vec![]);
    for d in arr {
        let id = d.get("ref").and_then(|x| x.as_str()).unwrap_or("");
        if !valid_ref(id) { rejected += 1; continue; }
        let mut budget = MAX_POINTS;
        let mut dev = Dev { id: id.into(), name: clean_text(d.get("name").and_then(|x| x.as_str()).unwrap_or("Device"), 60),
            category: clean_text(d.get("category").and_then(|x| x.as_str()).unwrap_or(""), 20),
            product: clean_text(d.get("product").and_then(|x| x.as_str()).unwrap_or(""), 60), ..Default::default() };
        if dev.name.is_empty() { dev.name = "Device".into(); }
        let oldest = d.get("oldest").and_then(|x| x.as_str()).unwrap_or("");
        dev.oldest = if valid_key(oldest, 1) { oldest.into() } else { String::new() };
        if let Some(t) = d.get("totals").and_then(|x| x.as_object()) {
            for (k, x) in t.iter().take(32) {
                if let Some(n) = x.as_f64().filter(|n| n.is_finite() && n.abs() < 1e12) { dev.totals.insert(clean_text(k, 48), n); } else { rejected += 1; }
            }
        }
        dev.monthly = parse_series(&d["monthly"], 0, &mut rejected, &mut budget);
        dev.daily = parse_series(&d["daily"], 1, &mut rejected, &mut budget);
        dev.hourly = parse_series(&d["hourly"], 2, &mut rejected, &mut budget);
        if let Some(ev) = d.get("events").and_then(|x| x.as_array()) {
            for e in ev.iter().take(MAX_EVENTS) {
                let Some(a) = e.as_array() else { rejected += 1; continue };
                let ts = a.first().and_then(|x| x.as_u64()).filter(|t| (946_684_800..=4_102_444_800).contains(t));
                let code = a.get(1).and_then(|x| x.as_str()).map(|s| clean_text(s, 40)).filter(|s| !s.is_empty());
                let val = a.get(2).cloned().filter(|x| x.is_boolean() || x.is_number() || x.is_string()).map(|x| match x { Value::String(s) => Value::String(clean_text(&s, 60)), o => o });
                match (ts, code, val) {
                    (Some(t), Some(c), Some(x)) => dev.events.push((t as u32, c, x, clean_text(a.get(3).and_then(|u| u.as_str()).unwrap_or(""), 12))),
                    _ => rejected += 1,
                }
            }
        }
        devs.push(dev);
    }
    Ok((exported, devs, rejected))
}

pub fn dir(log_dir: &Path) -> PathBuf { log_dir.join("cloud") }
fn file(log_dir: &Path, id: &str) -> PathBuf { dir(log_dir).join(format!("dev_{id}.json")) }

fn series_to_json(s: &Series) -> Value {
    let mut m = Map::new();
    for (metric, pts) in s { m.insert(metric.clone(), Value::Object(pts.iter().map(|(k, v)| (k.clone(), json!(v))).collect())); }
    Value::Object(m)
}
fn dev_to_json(d: &Dev) -> Value {
    json!({ "ref": d.id, "name": d.name, "category": d.category, "product": d.product, "oldest": d.oldest, "plug": d.plug, "updated": d.updated,
        "totals": d.totals, "totals_log": d.totals_log.iter().map(|(t, m, v)| json!([t, m, v])).collect::<Vec<_>>(),
        "monthly": series_to_json(&d.monthly), "daily": series_to_json(&d.daily), "hourly": series_to_json(&d.hourly),
        "events": d.events.iter().map(|(t, c, v, u)| json!([t, c, v, u])).collect::<Vec<_>>() })
}

/// Read one store file (tolerant: garbage ⇒ None).
fn read_dev(path: &Path) -> Option<Dev> {
    if std::fs::metadata(path).ok()?.len() > MAX_IMPORT_BYTES { return None; }
    let text = std::fs::read_to_string(path).ok()?;
    let v: Value = serde_json::from_str(&text).ok()?;
    let mut doc = json!({"schema": SCHEMA, "devices": [v.clone()]});
    doc["exported_at"] = json!(0);
    let (_, mut devs, _) = parse(&doc.to_string(), 0).ok()?;
    let mut d = devs.pop()?;
    d.plug = v.get("plug").and_then(|x| x.as_u64()).filter(|p| *p <= 2).unwrap_or(0) as u8;
    d.updated = v.get("updated").and_then(|x| x.as_u64()).unwrap_or(0);
    if let Some(l) = v.get("totals_log").and_then(|x| x.as_array()) {
        d.totals_log = l.iter().filter_map(|e| { let a = e.as_array()?; Some((a.first()?.as_u64()?, clean_text(a.get(1)?.as_str()?, 48), a.get(2)?.as_f64()?)) }).take(5000).collect();
    }
    Some(d)
}

pub fn load_all(log_dir: &Path) -> Vec<Dev> {
    let Ok(rd) = std::fs::read_dir(dir(log_dir)) else { return vec![] };
    let mut v: Vec<Dev> = rd.filter_map(|e| e.ok()).filter(|e| {
        let n = e.file_name().to_string_lossy().to_string(); n.starts_with("dev_") && n.ends_with(".json")
    }).filter_map(|e| read_dev(&e.path())).collect();
    v.sort_by(|a, b| (a.plug == 0, a.plug, a.name.clone()).cmp(&(b.plug == 0, b.plug, b.name.clone())));
    v
}

fn merge_series(dst: &mut Series, src: &Series, rep: &mut Report) {
    for (m, pts) in src {
        let d = dst.entry(m.clone()).or_default();
        for (k, v) in pts {
            match d.insert(k.clone(), *v) {
                None => rep.points_added += 1,
                Some(old) if (old - v).abs() > 1e-9 => rep.points_replaced += 1,
                _ => {}
            }
        }
    }
}

/// Merge an import document into the store.  `plug_refs[i]` = device_ref of configured plug i+1.
pub fn merge(log_dir: &Path, exported_at: u64, devs: &[Dev], plug_refs: &[Option<String>; 2], dry_run: bool, now: u64) -> Result<Report, String> {
    let mut rep = Report::default();
    if !dry_run { std::fs::create_dir_all(dir(log_dir)).map_err(|e| format!("create {}: {e}", dir(log_dir).display()))?; }
    for nd in devs {
        let path = file(log_dir, &nd.id);
        let mut cur = read_dev(&path);
        let is_new = cur.is_none();
        let mut d = cur.take().unwrap_or_else(|| Dev { id: nd.id.clone(), ..Default::default() });
        d.name = nd.name.clone(); d.category = nd.category.clone(); d.product = nd.product.clone();
        if !nd.oldest.is_empty() && (d.oldest.is_empty() || nd.oldest < d.oldest) { d.oldest = nd.oldest.clone(); }
        d.plug = plug_refs.iter().position(|r| r.as_deref() == Some(nd.id.as_str())).map(|i| i as u8 + 1).unwrap_or(d.plug);
        for (m, v) in &nd.totals {
            d.totals.insert(m.clone(), *v);
            if !d.totals_log.iter().any(|(t, mm, _)| *t == exported_at && mm == m) { d.totals_log.push((exported_at, m.clone(), *v)); }
        }
        d.totals_log.sort_by(|a, b| (a.0, a.1.clone()).partial_cmp(&(b.0, b.1.clone())).unwrap_or(std::cmp::Ordering::Equal));
        merge_series(&mut d.monthly, &nd.monthly, &mut rep);
        merge_series(&mut d.daily, &nd.daily, &mut rep);
        merge_series(&mut d.hourly, &nd.hourly, &mut rep);
        let have: std::collections::HashSet<(u32, String)> = d.events.iter().map(|(t, c, _, _)| (*t, c.clone())).collect();
        for e in &nd.events { if !have.contains(&(e.0, e.1.clone())) { d.events.push(e.clone()); rep.events_added += 1; } }
        d.events.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        if d.events.len() > MAX_EVENTS { let cut = d.events.len() - MAX_EVENTS; d.events.drain(..cut); }
        d.updated = now;
        rep.names.push(format!("{} ({})", d.name, if d.plug > 0 { format!("plug {}", d.plug) } else { "other device".into() }));
        if is_new { rep.devices_new += 1 } else { rep.devices_updated += 1 }
        if dry_run { continue; }
        if path.exists() { let _ = std::fs::copy(&path, path.with_extension("json.pre-import")); }
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, dev_to_json(&d).to_string()).map_err(|e| format!("write {}: {e}", tmp.display()))?;
        std::fs::rename(&tmp, &path).map_err(|e| format!("replace {}: {e}", path.display()))?;
    }
    Ok(rep)
}

/// Dashboard payload.  Hourly data is limited to the newest `hourly_days` days and events to the newest
/// `max_events` per device so the page stays light; the store keeps everything.
pub fn to_dashboard_json(devs: &[Dev], hourly_days: usize, max_events: usize) -> Value {
    let arr: Vec<Value> = devs.iter().map(|d| {
        let mut days: Vec<&str> = d.hourly.values().flat_map(|p| p.keys().map(|k| &k[..10])).collect();
        days.sort_unstable(); days.dedup();
        let cutoff = days.len().saturating_sub(hourly_days);
        let min_day = days.get(cutoff).copied().unwrap_or("");
        let hourly: Series = d.hourly.iter().map(|(m, p)| (m.clone(), p.iter().filter(|(k, _)| &k[..10] >= min_day).map(|(k, v)| (k.clone(), *v)).collect())).collect();
        let ev_skip = d.events.len().saturating_sub(max_events);
        json!({ "ref": d.id, "name": d.name, "category": d.category, "product": d.product, "oldest": d.oldest, "plug": d.plug, "updated": d.updated,
            "totals": d.totals, "totalsLog": d.totals_log.iter().map(|(t, m, v)| json!([t, m, v])).collect::<Vec<_>>(),
            "monthly": series_to_json(&d.monthly), "daily": series_to_json(&d.daily), "hourly": series_to_json(&hourly),
            "events": d.events[ev_skip..].iter().map(|(t, c, v, u)| json!([t, c, v, u])).collect::<Vec<_>>(),
            "eventsTotal": d.events.len(), "hourlyFrom": min_day, "hourlyDaysTotal": days.len() })
    }).collect();
    Value::Array(arr)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn tmpdir(tag: &str) -> PathBuf { let d = std::env::temp_dir().join(format!("bt_cloud_{tag}_{}", std::process::id())); let _ = std::fs::remove_dir_all(&d); d }
    fn doc(extra_daily: &str) -> String {
        format!(r#"{{"schema":"bt-cloudstats-v1","exported_at":1790000000,"devices":[{{"ref":"{}","name":"Laptop\u0007 Charger","category":"cz","product":"X","oldest":"2026-09-28",
          "totals":{{"add_ele":12.5}},"monthly":{{"add_ele":{{"2026-09":1.5,"2026-10":3.25,"2026-13":9}}}},
          "daily":{{"add_ele":{{"2026-10-01":0.5,"2026-10-02":0.75,"bad":1,"2026-02-30x":2{extra_daily}}}}},
          "hourly":{{"add_ele":{{"2026-10-01 13:00":0.02,"2026-10-01 25:00":1}}}},
          "events":[[1790000000,"switch_1",true,""],[1790000030,"cur_power",65.2,"W"],[5,"x",1,""],"junk"]}}]}}"#, device_ref("devid-1"))
    }
    #[test]
    fn ref_is_stable_10_hex() { let r = device_ref("devid-1"); assert_eq!(r.len(), 10); assert_eq!(r, device_ref("devid-1")); assert_ne!(r, device_ref("devid-2")); assert!(valid_ref(&r)); }
    #[test]
    fn parse_validates_and_sanitises() {
        let (ex, devs, rej) = parse(&doc(""), 0).unwrap();
        assert_eq!(ex, 1790000000); assert_eq!(devs.len(), 1);
        let d = &devs[0];
        assert_eq!(d.name, "Laptop Charger", "control chars removed");
        assert_eq!(d.monthly["add_ele"].len(), 2, "bad month rejected");
        assert_eq!(d.daily["add_ele"].len(), 2, "bad day keys rejected");
        assert_eq!(d.hourly["add_ele"].len(), 1, "hour 25 rejected");
        assert_eq!(d.events.len(), 2, "pre-2000 and non-array events rejected");
        assert!(rej >= 6, "{rej}");
        assert!(parse("{}", 0).is_err() && parse("nope", 0).is_err() && parse(r#"{"schema":"x"}"#, 0).is_err());
        let bad_ref = doc("").replace(&device_ref("devid-1"), "ZZZ");
        assert!(parse(&bad_ref, 0).unwrap().1.is_empty(), "invalid ref rejected");
    }
    #[test]
    fn merge_replaces_same_period_keeps_old_and_roundtrips() {
        let d = tmpdir("merge");
        let (ex, devs, _) = parse(&doc(""), 0).unwrap();
        let refs = [Some(device_ref("devid-1")), None];
        let dry = merge(&d, ex, &devs, &refs, true, 5).unwrap();
        assert_eq!(dry.devices_new, 1); assert!(!dir(&d).exists(), "dry run writes nothing");
        let r = merge(&d, ex, &devs, &refs, false, 5).unwrap();
        assert_eq!((r.devices_new, r.points_added, r.events_added), (1, 2 + 2 + 1, 2));
        // second export: one day corrected, one new day, an older day absent (must be kept)
        let t2 = doc("").replace("\"2026-10-01\":0.5", "\"2026-10-01\":0.6").replace("\"2026-10-02\":0.75", "\"2026-10-03\":0.9").replace("1790000000,\"cur", "1790000100,\"cur");
        let (ex2, devs2, _) = parse(&t2.replace("\"exported_at\":1790000000", "\"exported_at\":1790001000"), 0).unwrap();
        let r2 = merge(&d, ex2, &devs2, &refs, false, 9).unwrap();
        assert_eq!((r2.devices_updated, r2.points_replaced), (1, 1), "{r2:?}");
        let all = load_all(&d);
        assert_eq!(all.len(), 1); let x = &all[0];
        assert_eq!(x.plug, 1); assert_eq!(x.daily["add_ele"]["2026-10-01"], 0.6);
        assert_eq!(x.daily["add_ele"]["2026-10-02"], 0.75, "history never shrinks");
        assert_eq!(x.daily["add_ele"]["2026-10-03"], 0.9);
        assert_eq!(x.totals_log.len(), 2, "lifetime total logged per export");
        assert!(file(&d, &x.id).with_extension("json.pre-import").exists());
        let j = to_dashboard_json(&all, 30, 10);
        assert_eq!(j[0]["name"], "Laptop Charger"); assert_eq!(j[0]["daily"]["add_ele"]["2026-10-03"], 0.9);
        // corrupt store file is skipped, not fatal
        std::fs::write(dir(&d).join("dev_ffffffffff.json"), "garbage").unwrap();
        assert_eq!(load_all(&d).len(), 1);
    }
    #[test]
    fn dashboard_limits_hourly_and_events() {
        let mut dev = Dev { id: device_ref("a"), name: "A".into(), ..Default::default() };
        for day in 1..=5 { dev.hourly.entry("add_ele".into()).or_default().insert(format!("2026-10-0{day} 01:00"), 1.0); }
        for i in 0..50u32 { dev.events.push((1_790_000_000 + i, "c".into(), json!(1), "".into())); }
        let j = to_dashboard_json(&[dev], 2, 7);
        assert_eq!(j[0]["hourly"]["add_ele"].as_object().unwrap().len(), 2);
        assert_eq!(j[0]["events"].as_array().unwrap().len(), 7); assert_eq!(j[0]["eventsTotal"], 50);
    }
}
