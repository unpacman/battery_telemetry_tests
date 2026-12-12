//! BACKFILL of plug history after an outage.
//!
//! While a plug cannot be reached the local recording has only "offline" placeholders (or nothing).  The plugs keep no
//! history themselves, but the Tuya cloud does.  Three cooperating pieces keep the service LAN-only:
//!   1. the SERVICE finds the gaps (`scan`) and lists them in `control/backfill_pending.json`;
//!   2. a USER-LEVEL fetcher (`battery_telemetry backfill run`, started automatically by the tray applet, or by hand from
//!      the tray menu) runs the exporter `tuya_cloud.py` for exactly the gap window with the user's own credentials file
//!      and drops the result into `backfill_inbox/`;
//!   3. the SERVICE ingests the inbox (validated, deduplicated merge, see `history::merge`), moves the files to
//!      `backfill_inbox/done/` (never deleted) and re-scans: the gaps that were filled disappear.
//! The service never touches the internet or credentials; only the service writes the data files (no races).
use crate::records::{PlugRec, PLUG_LEN};
use crate::storage::{list_months, path_for, read_records, Stream};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

pub const MAX_TRIES: u32 = 3;
/// A fetch for the same gap is retried at most this often.
pub const RETRY_SECS: u64 = 1800;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Gap {
    pub plug: u8,
    pub from: u32,
    pub to: u32,
    pub tries: u32,
    pub last_try: u64,
}

impl Gap {
    pub fn actionable(&self, now: u64) -> bool { self.tries < MAX_TRIES && now.saturating_sub(self.last_try) >= RETRY_SECS }
}

pub fn control_dir(log_dir: &Path) -> PathBuf { log_dir.join("control") }
pub fn pending_path(log_dir: &Path) -> PathBuf { control_dir(log_dir).join("backfill_pending.json") }
pub fn inbox(log_dir: &Path) -> PathBuf { log_dir.join("backfill_inbox") }

/// Pure: holes between consecutive GOOD (non-offline) records longer than `min_gap` seconds.
pub fn find_gaps(mut good: Vec<u32>, min_gap: u32) -> Vec<(u32, u32)> {
    good.sort_unstable();
    good.dedup();
    good.windows(2).filter(|w| w[1] - w[0] > min_gap).map(|w| (w[0], w[1])).collect()
}

/// Gaps of both plugs within the last `max_age_days` (only gaps that already ended: a running outage is not a gap yet).
pub fn scan(log_dir: &Path, now: u32, max_age_days: u32, min_gap: u32) -> Vec<(u8, u32, u32)> {
    let since = now.saturating_sub(max_age_days.saturating_mul(86_400));
    let mut out = vec![];
    for plug in 1..=2u8 {
        let st = Stream::plug(plug);
        let mut good: Vec<u32> = vec![];
        for ym in list_months(log_dir, st) {
            let Ok(recs) = read_records(&path_for(log_dir, st, &ym), PLUG_LEN) else { continue };
            for b in recs {
                if let Some(r) = PlugRec::decode(&b) { if r.ts >= since.saturating_sub(86_400) && !r.is_offline() { good.push(r.ts); } }
            }
        }
        if good.is_empty() { continue; }
        for (a, b) in find_gaps(good, min_gap) { if b >= since { out.push((plug, a, b)); } }
    }
    out
}

pub fn read_pending(log_dir: &Path) -> Vec<Gap> {
    let Ok(t) = std::fs::read_to_string(pending_path(log_dir)) else { return vec![] };
    let Ok(v) = serde_json::from_str::<Value>(&t) else { return vec![] };
    v["gaps"].as_array().map(|a| a.iter().filter_map(|g| Some(Gap {
        plug: g["plug"].as_u64()? as u8, from: g["from"].as_u64()? as u32, to: g["to"].as_u64()? as u32,
        tries: g["tries"].as_u64().unwrap_or(0) as u32, last_try: g["last_try"].as_u64().unwrap_or(0),
    })).collect()).unwrap_or_default()
}

fn write_pending(log_dir: &Path, gaps: &[Gap], now: u64) {
    let p = pending_path(log_dir);
    let _ = std::fs::create_dir_all(p.parent().unwrap_or(Path::new(".")));
    let doc = json!({ "v": 1, "updated": now, "gaps": gaps.iter().map(|g| json!({ "plug": g.plug, "from": g.from, "to": g.to, "tries": g.tries, "last_try": g.last_try })).collect::<Vec<_>>() });
    let tmp = p.with_extension("json.tmp");
    if std::fs::write(&tmp, doc.to_string()).is_ok() { let _ = std::fs::rename(&tmp, &p); }
}

/// Pure: new scan result + previous list (keeps the attempt counters of overlapping gaps).
pub fn combine(found: &[(u8, u32, u32)], prev: &[Gap]) -> Vec<Gap> {
    found.iter().map(|&(plug, from, to)| {
        let o: Vec<&Gap> = prev.iter().filter(|g| g.plug == plug && g.from <= to && from <= g.to).collect();
        Gap { plug, from, to, tries: o.iter().map(|g| g.tries).max().unwrap_or(0), last_try: o.iter().map(|g| g.last_try).max().unwrap_or(0) }
    }).collect()
}

/// Rescan and persist.  Returns the list.  Writes the file only when something changed.
pub fn refresh(log_dir: &Path, now: u32, max_age_days: u32, min_gap: u32) -> Vec<Gap> {
    let prev = read_pending(log_dir);
    let gaps = combine(&scan(log_dir, now, max_age_days, min_gap), &prev);
    if gaps != prev { write_pending(log_dir, &gaps, now as u64); }
    gaps
}

/// An import for `plug` covering [from, to] was ingested: count one attempt on every gap it overlaps.
pub fn note_attempt(log_dir: &Path, plug: u8, from: u32, to: u32, now: u64) {
    let mut g = read_pending(log_dir);
    for x in g.iter_mut().filter(|x| x.plug == plug && x.from <= to && from <= x.to) { x.tries += 1; x.last_try = now; }
    write_pending(log_dir, &g, now);
}

/// Local calendar dates (YYYY-MM-DD) bracketing the actionable gaps: (start, end), end capped at today.
pub fn window(gaps: &[Gap], now: u32) -> Option<(String, String)> {
    let a: Vec<&Gap> = gaps.iter().filter(|g| g.actionable(now as u64)).collect();
    if a.is_empty() { return None; }
    let d = |ts: u32| { let c = crate::timeutil::local_civil(ts); format!("{:04}-{:02}-{:02}", c.year, c.month, c.day) };
    let from = a.iter().map(|g| g.from).min()?.saturating_sub(3600);
    let to = a.iter().map(|g| g.to).max()?.saturating_add(3600).min(now);
    Some((d(from), d(to)))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn tmp(n: &str) -> PathBuf { let d = std::env::temp_dir().join(format!("bt_bf_{n}_{}", std::process::id())); let _ = std::fs::remove_dir_all(&d); std::fs::create_dir_all(&d).unwrap(); d }
    #[test]
    fn gaps_are_holes_between_good_records() {
        assert_eq!(find_gaps(vec![0, 30, 60, 400, 430, 430], 180), vec![(60, 400)]);
        assert!(find_gaps(vec![0, 60, 120], 180).is_empty());
        assert!(find_gaps(vec![], 180).is_empty());
    }
    #[test]
    fn scan_ignores_offline_placeholders_and_running_outages() {
        let d = tmp("scan");
        let base = 1_790_000_000u32;
        let mut recs: Vec<PlugRec> = vec![];
        let good = |ts| PlugRec { ts, voltage_dv: 2300, current_ma: 1, power_dw: 1, energy_wh: 0, flags: 0 };
        for k in 0..4 { recs.push(good(base + k * 30)); }
        for k in 4..30 { recs.push(PlugRec::offline(base + k * 30, true)); } // placeholders every 30 s
        for k in 30..33 { recs.push(good(base + k * 30)); }
        let ym = crate::timeutil::local_civil(base).ym();
        std::fs::write(path_for(&d, Stream::Plug1, &ym), recs.iter().flat_map(|r| r.encode()).collect::<Vec<u8>>()).unwrap();
        let g = scan(&d, base + 5000, 30, 180);
        assert_eq!(g, vec![(1, base + 90, base + 900)]);
        // same gap persists with its counters across rescans; a filled gap disappears
        let l = refresh(&d, base + 5000, 30, 180);
        assert_eq!(l.len(), 1);
        note_attempt(&d, 1, base + 100, base + 200, 77);
        let l2 = refresh(&d, base + 5000, 30, 180);
        assert_eq!((l2[0].tries, l2[0].last_try), (1, 77));
        assert!(!l2[0].actionable(77 + 10) && l2[0].actionable(77 + RETRY_SECS));
        let mut full = recs.clone();
        for k in 4..30 { full[k as usize] = good(base + k * 30 + 1); }
        std::fs::write(path_for(&d, Stream::Plug1, &ym), full.iter().flat_map(|r| r.encode()).collect::<Vec<u8>>()).unwrap();
        assert!(refresh(&d, base + 5000, 30, 180).is_empty());
    }
    #[test]
    fn combine_keeps_max_tries_of_overlapping_gaps_and_gives_up() {
        let prev = vec![Gap { plug: 1, from: 100, to: 900, tries: 2, last_try: 5 }, Gap { plug: 2, from: 100, to: 900, tries: 1, last_try: 5 }];
        let c = combine(&[(1, 100, 400), (1, 600, 900), (2, 5000, 6000)], &prev);
        assert_eq!((c[0].tries, c[1].tries, c[2].tries), (2, 2, 0));
        let mut g = c[0].clone();
        g.tries = MAX_TRIES;
        assert!(!g.actionable(1_000_000), "gave up after MAX_TRIES");
    }
    #[test]
    fn window_brackets_actionable_gaps() {
        let now = 1_790_100_000u32;
        let g = vec![Gap { plug: 1, from: 1_790_000_000, to: 1_790_003_000, tries: 0, last_try: 0 }, Gap { plug: 2, from: 1_790_050_000, to: 1_790_052_000, tries: MAX_TRIES, last_try: 0 }];
        let (a, b) = window(&g, now).unwrap();
        assert!(a <= b && a.len() == 10);
        assert!(window(&[g[1].clone()], now).is_none());
    }
}


/// v2.6: remove `backfill_work/<ts>` scratch folders older than `max_age` seconds (their results were copied to the inbox
/// when the fetch finished; a failed fetch is retried from scratch).  Only numeric folder names directly inside
/// `backfill_work` are touched.  Returns how many folders were removed.
pub fn prune_work(log_dir: &std::path::Path, max_age: u32) -> usize {
    let now = crate::timeutil::now_unix();
    let mut n = 0;
    for e in std::fs::read_dir(log_dir.join("backfill_work")).into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        let Ok(ts) = name.parse::<u32>() else { continue };
        if !e.path().is_dir() || now.saturating_sub(ts) < max_age { continue; }
        if std::fs::remove_dir_all(e.path()).is_ok() { n += 1; }
    }
    n
}

#[cfg(test)]
mod prune_tests {
    #[test]
    fn prune_work_only_old_numeric_folders() {
        let d = std::env::temp_dir().join(format!("bt_prune_{}", std::process::id()));
        let w = d.join("backfill_work");
        let now = crate::timeutil::now_unix();
        for n in [format!("{}", now - 20 * 86_400), format!("{}", now - 3600), "keepme".to_string()] { std::fs::create_dir_all(w.join(&n).join("x")).unwrap(); std::fs::write(w.join(&n).join("x").join("f.json"), "1").unwrap(); }
        std::fs::write(w.join("123"), "a file, not a folder").unwrap();
        assert_eq!(super::prune_work(&d, 14 * 86_400), 1);
        assert!(w.join(format!("{}", now - 3600)).exists() && w.join("keepme").exists() && w.join("123").exists());
        let _ = std::fs::remove_dir_all(&d);
    }
}
