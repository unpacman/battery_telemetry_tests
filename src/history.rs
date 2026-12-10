//! Offline import of historical plug data (exported from the Tuya cloud by `tuya_cloud.py` (source: tools/tuya_smartlife_exporter.py))
//! plus the daily summary `report`.
//!
//! SECURITY / SAFETY
//!   * Pure file processing: no network, no credentials.  The export file contains no secrets
//!     (the helper writes only timestamps and measurements).
//!   * Everything is validated: schema tag, plug number, size caps, timestamp range, value ranges.
//!   * Live data is authoritative: an imported record NEVER replaces an existing record with the same
//!     timestamp; imports only fill gaps.
//!   * Refuses to run while the daemon is alive (it would race with the daemon's own appends) unless
//!     `--force`; each touched month file is backed up first (`*.pre-import`) and rewritten atomically
//!     (tmp + rename).  `--dry-run` shows what would happen.
//!
//! Import file (schema `bt-history-v1`):
//!   {"schema":"bt-history-v1","plug":2,"records":[{"ts":1790000000,"relay":true,"voltage_v":231.2,
//!     "current_ma":283,"power_w":65.2,"energy_wh":123456}, ...]}      (every field but ts optional)

use crate::records::*;
use crate::storage::{path_for, read_records, Stream, MAX_VALID_TS, MIN_VALID_TS};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::Path;

pub const MAX_IMPORT_BYTES: u64 = 64 * 1024 * 1024;
pub const MAX_IMPORT_RECORDS: usize = 3_000_000;
/// An imported record this close to a REAL local record is the same sample (not added again).
pub const NEAR_SECS: u32 = 10;
/// An OFFLINE placeholder this close to freshly imported real data is replaced by it.
pub const COVER_SECS: u32 = 120;

#[derive(Debug, Default, PartialEq)]
pub struct Parsed {
    pub plug: u8,
    pub recs: Vec<PlugRec>,
    pub rejected: usize,
}

#[derive(Debug, Default, PartialEq)]
pub struct MergeReport {
    pub added: usize,
    pub already_present: usize,
    /// "offline" placeholder records (written while the plug could not be reached) replaced by real imported data
    pub placeholders_replaced: usize,
    pub months: Vec<(String, usize)>,
}

fn num(v: &Value, k: &str) -> Option<f64> {
    v.get(k).and_then(|x| x.as_f64()).filter(|x| x.is_finite() && *x >= 0.0)
}

/// Validate + convert.  Rows with a bad timestamp are rejected and counted; absent measurements
/// become the "n/a" sentinel so they can never be mistaken for zero.
pub fn parse(text: &str, now: u32) -> Result<Parsed, String> {
    let v: Value = serde_json::from_str(text).map_err(|e| format!("not valid JSON: {e}"))?;
    if v.get("schema").and_then(|s| s.as_str()) != Some("bt-history-v1") {
        return Err("unsupported file (schema must be \"bt-history-v1\")".into());
    }
    let plug = v.get("plug").and_then(|p| p.as_u64()).filter(|p| *p == 1 || *p == 2).ok_or("`plug` must be 1 or 2")? as u8;
    let arr = v.get("records").and_then(|r| r.as_array()).ok_or("`records` must be a list")?;
    if arr.len() > MAX_IMPORT_RECORDS {
        return Err(format!("too many records ({} > {MAX_IMPORT_RECORDS})", arr.len()));
    }
    let mut out = Parsed { plug, ..Default::default() };
    for r in arr {
        let Some(ts) = r.get("ts").and_then(|t| t.as_u64()).filter(|t| *t >= MIN_VALID_TS as u64 && *t <= (MAX_VALID_TS as u64).min(now as u64 + 86_400)) else { out.rejected += 1; continue };
        let relay = r.get("relay").and_then(|b| b.as_bool());
        let sc = |x: Option<f64>, mul: f64| x.map(|n| (n * mul).round()).filter(|n| *n < NA as f64).map(|n| n as u16).unwrap_or(NA);
        let (volt, cur, pw) = (sc(num(r, "voltage_v"), 10.0), sc(num(r, "current_ma"), 1.0), sc(num(r, "power_w"), 10.0));
        let have_meter = volt != NA || cur != NA || pw != NA;
        out.recs.push(PlugRec {
            ts: ts as u32, voltage_dv: volt, current_ma: cur, power_dw: pw,
            energy_wh: num(r, "energy_wh").map(|e| e.min(u32::MAX as f64) as u32).unwrap_or(0),
            flags: (if relay == Some(true) { PF_RELAY } else { 0 }) | (if have_meter { 0 } else { PF_NOMETER }),
        });
    }
    Ok(out)
}

/// Merge into the month partitions.  `dry_run` computes the report without touching disk.
pub fn merge(dir: &Path, plug: u8, recs: &[PlugRec], dry_run: bool) -> Result<MergeReport, String> {
    let stream = Stream::plug(plug);
    let mut by_month: BTreeMap<String, BTreeMap<u32, PlugRec>> = BTreeMap::new();
    for r in recs {
        by_month.entry(crate::timeutil::local_civil(r.ts).ym()).or_default().entry(r.ts).or_insert(*r);
    }
    let mut rep = MergeReport::default();
    for (ym, new) in by_month {
        let path = path_for(dir, stream, &ym);
        let mut all: BTreeMap<u32, [u8; PLUG_LEN]> = BTreeMap::new();
        if let Ok(old) = read_records(&path, PLUG_LEN) {
            for b in old {
                if let Some(r) = PlugRec::decode(&b) { all.insert(r.ts, r.encode()); }
            }
        }
        let before = all.len();
        let mut changed = false;
        let mut new_ts: Vec<u32> = vec![];
        for (ts, r) in &new {
            let ts = *ts;
            let is_real = |b: &[u8; PLUG_LEN]| b[14] & PF_OFFLINE == 0;
            // 1. same timestamp: live data wins, but an OFFLINE placeholder gives way to real data
            if let Some(old) = all.get(&ts) {
                if !is_real(old) && r.flags & PF_OFFLINE == 0 { all.insert(ts, r.encode()); rep.placeholders_replaced += 1; changed = true; new_ts.push(ts); }
                else { rep.already_present += 1; }
                continue;
            }
            // 2. a REAL record within NEAR_SECS is the same sample seen from the other side (cloud vs local clock/poll jitter)
            let lo = ts.saturating_sub(NEAR_SECS);
            if all.range(lo..=ts.saturating_add(NEAR_SECS)).any(|(_, b)| is_real(b)) { rep.already_present += 1; continue; }
            all.insert(ts, r.encode());
            new_ts.push(ts);
            changed = true;
        }
        // 3. placeholders right next to freshly imported real data are now superseded
        let drop: Vec<u32> = all.iter().filter(|(t, b)| b[14] & PF_OFFLINE != 0 && !new_ts.contains(t)
            && new_ts.iter().any(|n| n.abs_diff(**t) <= COVER_SECS)).map(|(t, _)| *t).collect();
        for t in &drop { all.remove(t); rep.placeholders_replaced += 1; changed = true; }
        let added = (all.len() + drop.len()).saturating_sub(before);
        rep.added += added;
        if !changed { continue; }
        rep.months.push((ym.clone(), added));
        if dry_run { continue; }
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        if path.exists() {
            let bak = path.with_extension("bin.pre-import");
            if !bak.exists() { std::fs::copy(&path, &bak).map_err(|e| format!("backup {}: {e}", bak.display()))?; }
        }
        let mut buf = Vec::with_capacity(all.len() * PLUG_LEN);
        for b in all.values() { buf.extend_from_slice(b); }
        let tmp = path.with_extension("bin.importing");
        std::fs::write(&tmp, &buf).map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, &path).map_err(|e| e.to_string())?;
    }
    Ok(rep)
}

// ───────────────────────────── daily report ─────────────────────────────

/// Gaps longer than this are not integrated (the plug/daemon was offline; we do not invent energy).
const MAX_GAP_S: u32 = 300;

pub fn report_csv(rows: &[crate::export::Row]) -> String {
    #[derive(Default, Clone)]
    struct Day { n: u32, bmin: u8, bmax: u8, have_b: bool, ac_s: u64, span: u64, p: [(f64, u64, u64, u64, u32); 2] } // (Ws, on_s, off_s, offline_s, flips)
    let mut days: BTreeMap<String, Day> = BTreeMap::new();
    let mut prev: Option<crate::export::Row> = None;
    for r in rows {
        let key = { let c = crate::timeutil::local_civil(r.ts); format!("{:04}-{:02}-{:02}", c.year, c.month, c.day) };
        let d = days.entry(key).or_insert_with(|| Day { bmin: 255, ..Default::default() });
        d.n += 1;
        if r.have_batt { d.have_b = true; d.bmin = d.bmin.min(r.batt); d.bmax = d.bmax.max(r.batt); }
        if let Some(p) = prev {
            let dt = r.ts.saturating_sub(p.ts);
            if dt > 0 && dt <= MAX_GAP_S {
                d.span += dt as u64;
                if p.ac { d.ac_s += dt as u64; }
                for i in 0..2 {
                    let c = p.plug[i];
                    if c == crate::export::PlugCol::default() { continue; } // no data for this plug at that time
                    if c.offline { d.p[i].3 += dt as u64; continue; }
                    if c.relay { d.p[i].1 += dt as u64; } else { d.p[i].2 += dt as u64; }
                    if c.p_dw != NA { d.p[i].0 += c.p_dw as f64 / 10.0 * dt as f64; }
                }
            }
            for i in 0..2 {
                if !p.plug[i].offline && !r.plug[i].offline && p.plug[i].relay != r.plug[i].relay { d.p[i].4 += 1; }
            }
        }
        prev = Some(*r);
    }
    let mut s = String::from("date,samples,battery_min_pct,battery_max_pct,on_ac_hours,plug1_on_hours,plug1_off_hours,plug1_offline_hours,plug1_kwh,plug1_switches,plug2_on_hours,plug2_off_hours,plug2_offline_hours,plug2_kwh,plug2_switches\n");
    for (k, d) in days {
        let h = |x: u64| format!("{:.2}", x as f64 / 3600.0);
        s.push_str(&format!("{k},{},{},{},{}", d.n, if d.have_b { d.bmin.to_string() } else { String::new() }, if d.have_b { d.bmax.to_string() } else { String::new() }, h(d.ac_s)));
        for i in 0..2 {
            let p = d.p[i];
            s.push_str(&format!(",{},{},{},{:.3},{}", h(p.1), h(p.2), h(p.3), p.0 / 3.6e6, p.4));
        }
        s.push('\n');
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    fn tmp(n: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("bt_hist_{n}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }
    const NOW: u32 = 1_794_000_000;
    #[test]
    fn parse_validates() {
        assert!(parse("garbage", NOW).is_err());
        assert!(parse(r#"{"schema":"x","plug":1,"records":[]}"#, NOW).is_err());
        assert!(parse(r#"{"schema":"bt-history-v1","plug":3,"records":[]}"#, NOW).is_err());
        let p = parse(r#"{"schema":"bt-history-v1","plug":2,"records":[{"ts":1790000000,"relay":true,"voltage_v":231.2,"current_ma":283,"power_w":65.2,"energy_wh":99},{"ts":5},{"ts":1790000060},{"ts":1790000120,"power_w":-4},{"ts":4000000000}]}"#, NOW).unwrap();
        assert_eq!((p.plug, p.recs.len(), p.rejected), (2, 3, 2));
        assert_eq!((p.recs[0].voltage_dv, p.recs[0].power_dw, p.recs[0].current_ma, p.recs[0].energy_wh), (2312, 652, 283, 99));
        assert!(p.recs[0].relay_on() && p.recs[0].flags & PF_NOMETER == 0);
        assert!(p.recs[1].flags & PF_NOMETER != 0 && p.recs[1].power_dw == NA, "no data is n/a, never zero");
        assert_eq!(p.recs[2].power_dw, NA, "negative value rejected to n/a");
    }
    #[test]
    fn merge_fills_gaps_never_overwrites_and_is_idempotent() {
        let d = tmp("m");
        let live = PlugRec { ts: 1_790_000_100, voltage_dv: 2300, current_ma: 1, power_dw: 1, energy_wh: 1, flags: PF_RELAY };
        let ym = crate::timeutil::local_civil(live.ts).ym();
        std::fs::write(path_for(&d, Stream::Plug1, &ym), live.encode()).unwrap();
        let imp: Vec<PlugRec> = [1_790_000_000u32, 1_790_000_100, 1_790_000_200].iter().map(|&ts| PlugRec { ts, voltage_dv: 1, current_ma: 2, power_dw: 3, energy_wh: 4, flags: 0 }).collect();
        let dry = merge(&d, 1, &imp, true).unwrap();
        assert_eq!((dry.added, dry.already_present), (2, 1));
        assert_eq!(std::fs::metadata(path_for(&d, Stream::Plug1, &ym)).unwrap().len(), 16, "dry run writes nothing");
        let r = merge(&d, 1, &imp, false).unwrap();
        assert_eq!((r.added, r.already_present), (2, 1));
        let recs: Vec<PlugRec> = read_records(&path_for(&d, Stream::Plug1, &ym), PLUG_LEN).unwrap().iter().map(|b| PlugRec::decode(b).unwrap()).collect();
        assert_eq!(recs.iter().map(|r| r.ts).collect::<Vec<_>>(), vec![1_790_000_000, 1_790_000_100, 1_790_000_200], "sorted");
        assert_eq!(recs[1], live, "live record untouched");
        assert!(path_for(&d, Stream::Plug1, &ym).with_extension("bin.pre-import").exists());
        let again = merge(&d, 1, &imp, false).unwrap();
        assert_eq!((again.added, again.already_present), (0, 3), "idempotent");
    }
    #[test]
    fn merge_replaces_offline_placeholders_and_skips_near_duplicates() {
        let d = tmp("ph");
        let base = 1_790_000_000u32;
        let rec = |ts, flags| PlugRec { ts, voltage_dv: 2300, current_ma: 1, power_dw: 5, energy_wh: 1, flags };
        let mut old = vec![rec(base, PF_RELAY)];
        for k in 1..=10 { old.push(PlugRec::offline(base + k * 30, true)); } // outage placeholders at 30 s cadence
        old.push(rec(base + 400, PF_RELAY)); // plug is back
        let ym = crate::timeutil::local_civil(base).ym();
        let path = path_for(&d, Stream::Plug1, &ym);
        std::fs::write(&path, old.iter().flat_map(|r| r.encode()).collect::<Vec<u8>>()).unwrap();
        // cloud data: covers 40..170 s (every 45 s), plus a sample 4 s away from the real record at base+400
        let imp: Vec<PlugRec> = [base + 40, base + 85, base + 130, base + 170, base + 404].iter().map(|&ts| rec(ts, PF_RELAY)).collect();
        let r = merge(&d, 1, &imp, false).unwrap();
        assert_eq!(r.already_present, 1, "the +404 sample duplicates the real +400 record");
        let load = || -> Vec<PlugRec> { read_records(&path, PLUG_LEN).unwrap().iter().map(|b| PlugRec::decode(b).unwrap()).collect() };
        let after = load();
        let ts: Vec<u32> = after.iter().map(|r| r.ts - base).collect();
        assert!(ts.windows(2).all(|w| w[0] < w[1]), "sorted, no duplicate timestamps: {ts:?}");
        assert!(after.iter().filter(|r| r.is_offline()).all(|r| r.ts - base > 290), "placeholders inside the covered span are gone: {ts:?}");
        assert!(after.iter().any(|r| r.ts == base + 85 && !r.is_offline()));
        let snapshot = std::fs::read(&path).unwrap();
        let again = merge(&d, 1, &imp, false).unwrap();
        assert_eq!((again.added, again.placeholders_replaced), (0, 0), "second pass changes nothing");
        assert_eq!(std::fs::read(&path).unwrap(), snapshot, "file byte-identical after re-import");
        // overlapping window with partly new data: only the new part lands
        let imp2: Vec<PlugRec> = [base + 130, base + 170, base + 215, base + 260].iter().map(|&ts| rec(ts, PF_RELAY)).collect();
        let r2 = merge(&d, 1, &imp2, false).unwrap();
        assert_eq!(r2.already_present, 2);
        let n_after = load().len();
        assert_eq!(merge(&d, 1, &imp2, false).unwrap().added, 0);
        assert_eq!(load().len(), n_after);
    }

    #[test]
    fn report_integrates_energy_and_ignores_gaps() {
        use crate::export::{PlugCol, Row};
        let mk = |ts, p: u16, relay, offline| Row { ts, plug: [PlugCol { relay, offline, p_dw: p, ..Default::default() }, PlugCol::default()], ..Default::default() };
        let base = 1_790_000_000u32;
        let rows = vec![mk(base, 3600, true, false), mk(base + 60, 3600, true, false), mk(base + 120, 3600, true, false), mk(base + 10_000, 3600, true, false)];
        let csv = report_csv(&rows);
        let line = csv.lines().nth(1).unwrap();
        let f: Vec<&str> = line.split(',').collect();
        assert_eq!(f[8], "0.012", "360 W for 120 s = 0.012 kWh; 10000 s gap not integrated: {line}");
    }
}
