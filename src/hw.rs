//! v2.6 LAPTOP HARDWARE TELEMETRY — component power (CPU package / cores / iGPU / DRAM, discrete GPU), loads,
//! temperatures and clocks.
//!
//! Sources, in order of preference:
//!   * Open Hardware Monitor's CSV log (`OpenHardwareMonitorLog-YYYY-MM-DD.csv`, one row per second) — tailed
//!     incrementally (only the new bytes are read) for live values, and imported in bulk for history, including the
//!     members of an `OpenHardwareMonitor.zip` archive (read directly, no extraction to disk).
//!   * native sources that need no other program (see `hwnative.rs`): NVIDIA's NVML for the discrete GPU and the
//!     Windows "Energy Meter" counters for the CPU package where the platform exposes them.
//!
//! Storage: our OWN compact per-minute store (`logs/hw_YYYY_MM.bin`, 30 bytes per minute ≈ 1.3 MB per month), so the
//! history stays available without Open Hardware Monitor and without extracting archives.  One writer: the hw thread.
//!
//! Honesty: CPU/GPU figures are what the chips report about themselves (RAPL / driver) — "reported".  Nothing here
//! measures the display, SSD or Wi-Fi; the dashboard shows those only as "rest of system", derived as total − parts.

use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub const NF: usize = 12;
pub const NAMES: [&str; NF] = ["cpu_w", "cores_w", "igpu_w", "dram_w", "gpu_w", "cpu_w_max", "gpu_w_max", "cpu_load", "gpu_load", "cpu_temp", "gpu_temp", "cpu_mhz"];
const SCALE: [f32; NF] = [100.0, 100.0, 100.0, 100.0, 100.0, 100.0, 100.0, 100.0, 100.0, 100.0, 100.0, 1.0];
pub const F_OHM: u16 = 1;
pub const F_NATIVE_GPU: u16 = 2;
pub const F_NATIVE_CPU: u16 = 4;
pub const F_IMPORTED: u16 = 8;
const REC: usize = 4 + 2 + NF * 2;
const MAGIC: &[u8; 8] = b"BTHW\x01\x00\x0c\x00";
pub const JOB_REQ: &str = "hw_job.req";
pub const IMPORT_STATE: &str = "hw_import.json";
/// Serialises the live appender and the month merges of an import/archive job.
static STORE_LOCK: Mutex<()> = Mutex::new(());

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CompRec { pub ts: u32, pub flags: u16, pub v: [f32; NF] }

impl CompRec {
    pub fn empty(ts: u32) -> CompRec { CompRec { ts, flags: 0, v: [f32::NAN; NF] } }
    fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.ts.to_le_bytes());
        out.extend_from_slice(&self.flags.to_le_bytes());
        for i in 0..NF {
            let x = self.v[i];
            let q = if x.is_finite() { (x * SCALE[i]).round().clamp(0.0, 65_534.0) as u16 } else { u16::MAX };
            out.extend_from_slice(&q.to_le_bytes());
        }
    }
    fn decode(b: &[u8]) -> CompRec {
        let ts = u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
        let flags = u16::from_le_bytes([b[4], b[5]]);
        let mut v = [f32::NAN; NF];
        for i in 0..NF {
            let q = u16::from_le_bytes([b[6 + i * 2], b[7 + i * 2]]);
            if q != u16::MAX { v[i] = q as f32 / SCALE[i]; }
        }
        CompRec { ts, flags, v }
    }
}

// ═══════════════════════════════ CSV columns ═══════════════════════════════

/// Which CSV column feeds which field.  Built from OHM's two header lines (sensor ids, sensor names), so it follows
/// whatever hardware and OHM version wrote the file.
#[derive(Clone, Debug, Default)]
pub struct ColMap { single: [Option<usize>; NF], clocks: Vec<usize>, core_temps: Vec<usize>, pub ncols: usize }

impl ColMap {
    pub fn build(ids: &str, names: &str) -> Option<ColMap> {
        let ids: Vec<&str> = ids.split(',').map(|s| s.trim().trim_matches('"')).collect();
        let names: Vec<&str> = names.split(',').map(|s| s.trim().trim_matches('"')).collect();
        if ids.len() < 3 || ids.len() != names.len() { return None; }
        let mut m = ColMap { ncols: ids.len(), ..Default::default() };
        let set = |m: &mut ColMap, f: usize, i: usize| { if m.single[f].is_none() { m.single[f] = Some(i); } };
        for (i, (id, name)) in ids.iter().zip(names.iter()).enumerate().skip(1) {
            let cpu = id.contains("cpu/") && !id.contains("gpu/");
            let gpu = id.contains("gpu/");
            if id.contains("/power/") {
                if cpu && *name == "CPU Package" { set(&mut m, 0, i) }
                else if cpu && *name == "CPU Cores" { set(&mut m, 1, i) }
                else if cpu && *name == "CPU Graphics" { set(&mut m, 2, i) }
                else if cpu && *name == "CPU DRAM" { set(&mut m, 3, i) }
                else if gpu { set(&mut m, 4, i) }
            } else if id.contains("/load/") {
                if cpu && *name == "CPU Total" { set(&mut m, 7, i) }
                else if gpu && *name == "GPU Core" { set(&mut m, 8, i) }
            } else if id.contains("/temperature/") {
                if cpu && *name == "CPU Package" { set(&mut m, 9, i) }
                else if cpu && name.starts_with("CPU Core") { m.core_temps.push(i) }
                else if gpu { set(&mut m, 10, i) }
            } else if id.contains("/clock/") && cpu && name.starts_with("CPU Core") {
                m.clocks.push(i);
            }
        }
        (m.single.iter().any(|x| x.is_some()) || !m.clocks.is_empty()).then_some(m)
    }
    /// One data row → (wall-clock fields, values).  `date` = the file's date, used to tell MM/dd from dd/MM.
    pub fn row(&self, line: &str, date: (i32, u32, u32)) -> Option<(u32, [f32; NF])> {
        let cells: Vec<&str> = line.split(',').collect();
        if cells.len() < 2 { return None; }
        let ts = parse_time(cells[0], date)?;
        let num = |i: usize| cells.get(i).and_then(|c| c.trim().parse::<f32>().ok()).filter(|x| x.is_finite() && *x >= 0.0);
        let mut v = [f32::NAN; NF];
        for f in 0..NF { if let Some(i) = self.single[f] { if let Some(x) = num(i) { v[f] = x; } } }
        if v[9].is_nan() { if let Some(x) = self.core_temps.iter().filter_map(|i| num(*i)).reduce(f32::max) { v[9] = x; } }
        let ck: Vec<f32> = self.clocks.iter().filter_map(|i| num(*i)).collect();
        if !ck.is_empty() { v[11] = ck.iter().sum::<f32>() / ck.len() as f32; }
        // physically impossible readings (sensor glitches) are dropped, not stored
        for f in [0, 1, 2, 3, 4] { if v[f] > 400.0 { v[f] = f32::NAN; } }
        for f in [7, 8] { if v[f] > 100.5 { v[f] = f32::NAN; } }
        for f in [9, 10] { if v[f] > 150.0 { v[f] = f32::NAN; } }
        v[5] = v[0];
        v[6] = v[4];
        Some((ts, v))
    }
}

/// "12/12/2026 00:00:47" (also dd/MM/yyyy, yyyy-MM-dd, '.' or '-' separators, optional AM/PM) in LOCAL time.
pub fn parse_time(s: &str, date: (i32, u32, u32)) -> Option<u32> {
    let s = s.trim().trim_matches('"');
    let pm = s.ends_with("PM") || s.ends_with("pm");
    let am = s.ends_with("AM") || s.ends_with("am");
    let n: Vec<u32> = s.split(|c: char| !c.is_ascii_digit()).filter(|x| !x.is_empty()).filter_map(|x| x.parse().ok()).collect();
    if n.len() < 6 { return None; }
    let (y, mo, d) = if n[0] > 31 { (n[0] as i32, n[1], n[2]) }
        else if (n[0], n[1]) == (date.1, date.2) { (n[2] as i32, n[0], n[1]) }
        else if (n[1], n[0]) == (date.1, date.2) || n[0] > 12 { (n[2] as i32, n[1], n[0]) }
        else { (n[2] as i32, n[0], n[1]) };
    let mut h = n[3];
    if pm && h < 12 { h += 12; }
    if am && h == 12 { h = 0; }
    crate::timeutil::local_to_unix(y, mo, d, h, n[4], n[5])
}

/// OpenHardwareMonitorLog-2026-12-12.csv → (2026, 12, 12)
pub fn file_date(name: &str) -> Option<(i32, u32, u32)> {
    let base = name.rsplit(['/', '\\']).next()?;
    let rest = base.strip_prefix("OpenHardwareMonitorLog-")?;
    let d = rest.get(0..10)?;
    let p: Vec<&str> = d.split('-').collect();
    if p.len() != 3 { return None; }
    Some((p[0].parse().ok()?, p[1].parse().ok()?, p[2].parse().ok()?))
}

// ═══════════════════════════════ minute aggregation ═══════════════════════════════

#[derive(Default)]
pub struct MinuteAgg { minute: u32, sum: [f64; NF], n: [u32; NF], max: [f32; 2], flags: u16, any: bool }

impl MinuteAgg {
    pub fn push(&mut self, ts: u32, v: &[f32; NF], flags: u16) -> Option<CompRec> {
        let m = ts - ts % 60;
        let out = if self.any && m != self.minute { self.take() } else { None };
        if !self.any || m != self.minute { *self = MinuteAgg { minute: m, max: [f32::NAN; 2], ..Default::default() }; self.any = true; }
        for i in 0..NF { if v[i].is_finite() { self.sum[i] += v[i] as f64; self.n[i] += 1; } }
        if v[0].is_finite() { self.max[0] = if self.max[0].is_nan() { v[0] } else { self.max[0].max(v[0]) }; }
        if v[4].is_finite() { self.max[1] = if self.max[1].is_nan() { v[4] } else { self.max[1].max(v[4]) }; }
        self.flags |= flags;
        out
    }
    pub fn take(&mut self) -> Option<CompRec> {
        if !self.any { return None; }
        self.any = false;
        let mut r = CompRec::empty(self.minute);
        for i in 0..NF { if self.n[i] > 0 { r.v[i] = (self.sum[i] / self.n[i] as f64) as f32; } }
        r.v[5] = self.max[0];
        r.v[6] = self.max[1];
        r.flags = self.flags;
        Some(r)
    }
}

/// Parse a whole OHM CSV (bytes arrive in chunks) into minute records.
pub struct Parser { date: (i32, u32, u32), map: Option<ColMap>, ids: Option<String>, carry: Vec<u8>, agg: MinuteAgg, pub out: Vec<CompRec>, pub rows: u64, pub bad: u64, flags: u16 }

impl Parser {
    pub fn new(date: (i32, u32, u32), flags: u16) -> Parser { Parser { date, map: None, ids: None, carry: vec![], agg: Default::default(), out: vec![], rows: 0, bad: 0, flags } }
    pub fn feed(&mut self, chunk: &[u8]) {
        self.carry.extend_from_slice(chunk);
        let mut start = 0;
        while let Some(p) = self.carry[start..].iter().position(|b| *b == b'\n') {
            let line = String::from_utf8_lossy(&self.carry[start..start + p]).trim_end_matches('\r').to_string();
            self.line(&line);
            start += p + 1;
        }
        self.carry.drain(..start);
    }
    fn line(&mut self, line: &str) {
        if line.is_empty() { return; }
        if line.starts_with(',') && line.contains('/') { self.ids = Some(line.to_string()); return; }
        if line.starts_with("Time") || line.starts_with("\"Time") {
            if let Some(ids) = self.ids.take() { self.map = ColMap::build(&ids, line); }
            return;
        }
        let Some(map) = &self.map else { self.bad += 1; return };
        match map.row(line, self.date) {
            Some((ts, v)) => { self.rows += 1; if let Some(r) = self.agg.push(ts, &v, self.flags) { self.out.push(r); } }
            None => self.bad += 1,
        }
    }
    pub fn finish(&mut self) -> Vec<CompRec> {
        if !self.carry.is_empty() { let l = String::from_utf8_lossy(&std::mem::take(&mut self.carry)).trim_end().to_string(); self.line(&l); }
        if let Some(r) = self.agg.take() { self.out.push(r); }
        std::mem::take(&mut self.out)
    }
}

// ═══════════════════════════════ store ═══════════════════════════════

fn month_file(dir: &Path, ts: u32) -> PathBuf { dir.join(format!("hw_{}.bin", crate::timeutil::month_key(ts))) }

fn read_file(p: &Path) -> Vec<CompRec> {
    let Ok(b) = std::fs::read(p) else { return vec![] };
    if b.len() < MAGIC.len() || &b[..MAGIC.len()] != MAGIC { return vec![]; }
    b[MAGIC.len()..].chunks_exact(REC).map(CompRec::decode).collect()
}

/// Append live minutes (current month).
pub fn append(dir: &Path, recs: &[CompRec]) -> std::io::Result<()> {
    use std::io::Write;
    let _g = STORE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut by: std::collections::BTreeMap<PathBuf, Vec<u8>> = Default::default();
    for r in recs { r.encode(by.entry(month_file(dir, r.ts)).or_default()); }
    for (p, bytes) in by {
        let new = !p.exists() || std::fs::metadata(&p).map(|m| m.len() < MAGIC.len() as u64).unwrap_or(true);
        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(&p)?;
        if new { f.write_all(MAGIC)?; }
        f.write_all(&bytes)?;
    }
    Ok(())
}

/// Merge records into their month files (existing minutes win), rewriting each file atomically.  Returns how many
/// minutes were new.
pub fn merge(dir: &Path, recs: &[CompRec]) -> std::io::Result<usize> {
    let mut by: std::collections::BTreeMap<PathBuf, Vec<CompRec>> = Default::default();
    for r in recs { by.entry(month_file(dir, r.ts)).or_default().push(*r); }
    let mut added = 0;
    for (p, new) in by {
        let _g = STORE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut m: std::collections::BTreeMap<u32, CompRec> = read_file(&p).into_iter().map(|r| (r.ts, r)).collect();
        for r in new { if let std::collections::btree_map::Entry::Vacant(e) = m.entry(r.ts) { e.insert(r); added += 1; } }
        let mut bytes = MAGIC.to_vec();
        for r in m.values() { r.encode(&mut bytes); }
        let tmp = p.with_extension("bin.tmp");
        std::fs::write(&tmp, &bytes)?;
        std::fs::rename(&tmp, &p)?;
    }
    Ok(added)
}

/// All stored minutes in [from, to), sorted, duplicates removed.
pub fn read_range(dir: &Path, from: u32, to: u32) -> Vec<CompRec> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path())
        .filter(|p| p.file_name().and_then(|n| n.to_str()).map_or(false, |n| n.starts_with("hw_") && n.ends_with(".bin"))).collect();
    files.sort();
    let mut v: Vec<CompRec> = files.iter().flat_map(|p| read_file(p)).filter(|r| r.ts >= from && r.ts < to).collect();
    v.sort_by_key(|r| r.ts);
    v.dedup_by_key(|r| r.ts);
    v
}

/// Average into buckets of `step` seconds (max fields keep the maximum).
pub fn downsample(recs: &[CompRec], step: u32) -> Vec<CompRec> {
    let mut out = vec![];
    let mut i = 0;
    while i < recs.len() {
        let b = recs[i].ts - recs[i].ts % step;
        let mut s = [0f64; NF];
        let mut n = [0u32; NF];
        let mut r = CompRec::empty(b);
        while i < recs.len() && recs[i].ts - recs[i].ts % step == b {
            for f in 0..NF {
                let x = recs[i].v[f];
                if !x.is_finite() { continue; }
                if f == 5 || f == 6 { r.v[f] = if r.v[f].is_nan() { x } else { r.v[f].max(x) }; } else { s[f] += x as f64; n[f] += 1; }
            }
            r.flags |= recs[i].flags;
            i += 1;
        }
        for f in 0..NF { if f != 5 && f != 6 && n[f] > 0 { r.v[f] = (s[f] / n[f] as f64) as f32; } }
        out.push(r);
    }
    out
}

/// Compact JSON for the dashboard: {"fields":[...],"rows":[[ts, v...]...]} with 2-decimal values and nulls.
pub fn to_json(recs: &[CompRec]) -> String {
    let mut s = String::with_capacity(recs.len() * 60 + 64);
    s.push_str("{\"fields\":[");
    s.push_str(&NAMES.iter().map(|n| format!("\"{n}\"")).collect::<Vec<_>>().join(","));
    s.push_str("],\"rows\":[");
    for (k, r) in recs.iter().enumerate() {
        if k > 0 { s.push(','); }
        s.push('[');
        s.push_str(&r.ts.to_string());
        for x in r.v { if x.is_finite() { s.push_str(&format!(",{}", (x * 100.0).round() / 100.0)); } else { s.push_str(",null"); } }
        s.push_str(&format!(",{}]", r.flags));
    }
    s.push_str("]}");
    s
}

fn month_files(dir: &Path) -> Vec<(String, PathBuf)> {
    let mut v: Vec<(String, PathBuf)> = std::fs::read_dir(dir).into_iter().flatten().flatten().filter_map(|e| {
        let n = e.file_name().to_string_lossy().to_string();
        let ym = n.strip_prefix("hw_")?.strip_suffix(".bin")?.to_string();
        crate::export::norm_month(&ym).map(|m| (m, e.path()))
    }).collect();
    v.sort();
    v
}

/// Stored months: (YYYY_MM, first ts, last ts, minutes).
pub fn months(dir: &Path) -> Vec<(String, u32, u32, usize)> {
    month_files(dir).into_iter().filter_map(|(m, p)| {
        let n = std::fs::metadata(&p).ok()?.len().saturating_sub(MAGIC.len() as u64) as usize / REC;
        if n == 0 { return None; }
        let r = read_file(&p);
        Some((m, r.first()?.ts, r.last()?.ts, n))
    }).collect()
}

/// One month at full (per-minute) resolution, for the page's view files.
pub fn month_json(dir: &Path, ym: &str) -> (usize, String) {
    let mut r = read_file(&dir.join(format!("hw_{ym}.bin")));
    r.sort_by_key(|x| x.ts);
    r.dedup_by_key(|x| x.ts);
    (r.len(), to_json(&r))
}

/// What the dashboard embeds: everything hourly (one month in memory at a time) and the last 3 days per minute;
/// full-resolution months are loaded by the page when it shows them (export::view_write).
pub fn dashboard_json(dir: &Path, now: u32) -> String {
    let a = now.saturating_sub(3 * 86_400);
    let mut v = vec![];
    for (_, p) in month_files(dir) {
        let mut r = read_file(&p);
        r.sort_by_key(|x| x.ts);
        r.dedup_by_key(|x| x.ts);
        let k = r.partition_point(|x| x.ts < a);
        v.extend(downsample(&r[..k], 3600));
        v.extend_from_slice(&r[k..]);
    }
    if v.is_empty() { return "null".into(); }
    to_json(&v)
}

// ═══════════════════════════════ live tail ═══════════════════════════════

/// Latest component reading (live).
#[derive(Clone, Copy, Debug, Default)]
pub struct Latest { pub ts: u32, pub v: [f32; NF], pub flags: u16, /** per field: 0 = none, 1 = native, 2 = Open Hardware Monitor */ pub src: [u8; NF] }

/// v2.6: native readings first, Open Hardware Monitor only for what native sources do not provide (or when they fail).
pub fn merge_latest(native: Option<Latest>, ohm: Option<Latest>) -> Option<Latest> {
    if native.is_none() && ohm.is_none() { return None; }
    let mut o = Latest { ts: native.or(ohm).map(|l| l.ts).unwrap_or(0), v: [f32::NAN; NF], flags: 0, src: [0; NF] };
    for i in 0..NF {
        if let Some(n) = native.filter(|n| n.v[i].is_finite()) { o.v[i] = n.v[i]; o.src[i] = 1; }
        else if let Some(h) = ohm.filter(|h| h.v[i].is_finite()) { o.v[i] = h.v[i]; o.src[i] = 2; }
    }
    if o.src.contains(&1) { o.flags |= native.map_or(0, |n| n.flags); }
    if o.src.contains(&2) { o.flags |= F_OHM; }
    Some(o)
}

/// Same rule for stored minutes: a native value wins; Open Hardware Monitor fills the rest.  Peaks (cpu_w_max,
/// gpu_w_max) keep the higher of the two, because OHM samples every second and native every 5 seconds.
pub fn merge_minute(native: Option<&CompRec>, ohm: Option<&CompRec>) -> Option<CompRec> {
    let (n, h) = match (native, ohm) { (None, None) => return None, (Some(n), None) => return Some(*n), (None, Some(h)) => return Some(*h), (Some(n), Some(h)) => (n, h) };
    let mut o = CompRec::empty(n.ts);
    let mut nused = false;
    for i in 0..NF {
        if i == 5 || i == 6 { o.v[i] = match (n.v[i].is_finite(), h.v[i].is_finite()) { (true, true) => n.v[i].max(h.v[i]), (true, false) => n.v[i], (false, true) => h.v[i], _ => f32::NAN }; continue; }
        if n.v[i].is_finite() { o.v[i] = n.v[i]; nused = true; } else { o.v[i] = h.v[i]; }
    }
    o.flags = (if nused { n.flags } else { 0 }) | h.flags;
    Some(o)
}

/// Follows today's OHM log, reading only bytes appended since the last call.
#[derive(Default)]
pub struct Tail { file: Option<PathBuf>, off: u64, parser: Option<Parser>, last: Option<(u32, [f32; NF])> }

impl Tail {
    pub fn poll(&mut self, dir: &Path, now: u32) -> (Option<Latest>, Vec<CompRec>) {
        let c = crate::timeutil::local_civil(now);
        let name = format!("OpenHardwareMonitorLog-{:04}-{:02}-{:02}.csv", c.year, c.month, c.day);
        let path = dir.join(&name);
        let mut done = vec![];
        if self.file.as_ref() != Some(&path) {
            if let Some(p) = self.parser.as_mut() { done.extend(p.finish()); }
            self.file = Some(path.clone());
            self.parser = None;
            self.off = 0;
        }
        let Ok(mut f) = std::fs::File::open(&path) else { return (None, done) };
        let len = f.metadata().map(|m| m.len()).unwrap_or(0);
        if len < self.off { self.parser = None; self.off = 0; }
        if self.parser.is_none() {
            // header (two lines) from the top, then jump near the end: history of today comes from the import
            let mut head = vec![0u8; 64 * 1024];
            let n = f.read(&mut head).unwrap_or(0);
            head.truncate(n);
            let mut p = Parser::new((c.year, c.month as u32, c.day as u32), F_OHM);
            let hdr_end = head.iter().enumerate().filter(|(_, b)| **b == b'\n').nth(1).map(|(i, _)| i + 1).unwrap_or(0);
            if hdr_end == 0 { return (None, done); }
            p.feed(&head[..hdr_end]);
            self.parser = Some(p);
            self.off = len.saturating_sub(16 * 1024).max(hdr_end as u64);
            if self.off > hdr_end as u64 {
                // align to the next line start
                let _ = f.seek(SeekFrom::Start(self.off));
                let mut b = [0u8; 4096];
                let n = f.read(&mut b).unwrap_or(0);
                if let Some(i) = b[..n].iter().position(|x| *x == b'\n') { self.off += i as u64 + 1; }
            }
        }
        let want = (len - self.off).min(4 * 1024 * 1024);
        if want > 0 {
            let _ = f.seek(SeekFrom::Start(self.off));
            let mut buf = vec![0u8; want as usize];
            if f.read_exact(&mut buf).is_ok() {
                let p = self.parser.as_mut().unwrap();
                // remember the last complete row for the live value
                let upto = buf.iter().rposition(|b| *b == b'\n').map(|i| i + 1).unwrap_or(0);
                if let (Some(map), true) = (&p.map, upto > 0) {
                    let text = String::from_utf8_lossy(&buf[..upto]);
                    if let Some(l) = text.lines().rev().find(|l| !l.trim().is_empty()) {
                        if let Some(r) = map.row(l.trim_end(), (c.year, c.month as u32, c.day as u32)) { self.last = Some(r); }
                    }
                }
                p.feed(&buf[..upto]);
                self.off += upto as u64;
                done.extend(std::mem::take(&mut p.out));
            }
        }
        let latest = self.last.filter(|(ts, _)| now.abs_diff(*ts) <= 20).map(|(ts, v)| Latest { ts, v, flags: F_OHM, src: [2; NF] });
        (latest, done)
    }
}

// ═══════════════════════════════ zip (OpenHardwareMonitor.zip) ═══════════════════════════════

#[derive(Clone, Debug)]
pub struct ZipEntry { pub name: String, pub method: u16, pub csize: u64, pub usize_: u64, pub offset: u64 }

pub fn zip_list(path: &Path) -> Result<Vec<ZipEntry>, String> {
    let mut f = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let len = f.metadata().map_err(|e| e.to_string())?.len();
    let tail = len.min(66_000 + 22);
    f.seek(SeekFrom::Start(len - tail)).map_err(|e| e.to_string())?;
    let mut b = vec![0u8; tail as usize];
    f.read_exact(&mut b).map_err(|e| e.to_string())?;
    let e = (0..b.len().saturating_sub(21)).rev().find(|&i| b[i..i + 4] == [0x50, 0x4b, 0x05, 0x06]).ok_or("not a zip file (no end record)")?;
    let le16 = |x: &[u8], o: usize| u16::from_le_bytes([x[o], x[o + 1]]) as u64;
    let le32 = |x: &[u8], o: usize| u32::from_le_bytes([x[o], x[o + 1], x[o + 2], x[o + 3]]) as u64;
    let (count, cd_size, cd_off) = (le16(&b, e + 10), le32(&b, e + 12), le32(&b, e + 16));
    if cd_off == 0xFFFF_FFFF || count == 0xFFFF { return Err("ZIP64 archives are not supported; re-zip in parts".into()); }
    f.seek(SeekFrom::Start(cd_off)).map_err(|e| e.to_string())?;
    let mut cd = vec![0u8; cd_size as usize];
    f.read_exact(&mut cd).map_err(|e| e.to_string())?;
    let mut out = vec![];
    let mut p = 0;
    while p + 46 <= cd.len() && cd[p..p + 4] == [0x50, 0x4b, 0x01, 0x02] {
        let (method, csize, usz) = (le16(&cd, p + 10) as u16, le32(&cd, p + 20), le32(&cd, p + 24));
        let (nl, xl, cl) = (le16(&cd, p + 28) as usize, le16(&cd, p + 30) as usize, le16(&cd, p + 32) as usize);
        let off = le32(&cd, p + 42);
        let name = String::from_utf8_lossy(&cd[p + 46..(p + 46 + nl).min(cd.len())]).into_owned();
        out.push(ZipEntry { name, method, csize, usize_: usz, offset: off });
        p += 46 + nl + xl + cl;
    }
    Ok(out)
}

/// Stream one member's uncompressed bytes to `sink` in chunks (stored or deflated).  Nothing is written to disk.
pub fn zip_read(path: &Path, e: &ZipEntry, mut sink: impl FnMut(&[u8]) -> bool) -> Result<(), String> {
    use miniz_oxide::inflate::stream::{inflate, InflateState};
    use miniz_oxide::{DataFormat, MZFlush, MZStatus};
    let mut f = std::fs::File::open(path).map_err(|e| e.to_string())?;
    f.seek(SeekFrom::Start(e.offset)).map_err(|e| e.to_string())?;
    let mut h = [0u8; 30];
    f.read_exact(&mut h).map_err(|e| e.to_string())?;
    if h[..4] != [0x50, 0x4b, 0x03, 0x04] { return Err(format!("{}: bad local header", e.name)); }
    let skip = u16::from_le_bytes([h[26], h[27]]) as i64 + u16::from_le_bytes([h[28], h[29]]) as i64;
    f.seek(SeekFrom::Current(skip)).map_err(|e| e.to_string())?;
    let mut left = e.csize;
    let mut inb = vec![0u8; 256 * 1024];
    if e.method == 0 {
        while left > 0 {
            let n = left.min(inb.len() as u64) as usize;
            f.read_exact(&mut inb[..n]).map_err(|e| e.to_string())?;
            if !sink(&inb[..n]) { return Ok(()); }
            left -= n as u64;
        }
        return Ok(());
    }
    if e.method != 8 { return Err(format!("{}: unsupported compression method {}", e.name, e.method)); }
    let mut st = InflateState::new_boxed(DataFormat::Raw);
    let mut outb = vec![0u8; 512 * 1024];
    let mut pend: Vec<u8> = vec![];
    // v2.6.1: MZFlush::None throughout.  miniz reports `Buf` both for "need more input" and for "the output buffer
    // was too small to finish": that is NOT an error while progress is being made.  v2.6.0 passed `Finish` once all
    // input was read and treated `Buf` as fatal, so every day whose decompressed size exceeded 512 KB after the last
    // input chunk failed ("inflate error Buf") after part of it had been read.
    loop {
        if pend.is_empty() && left > 0 {
            let n = left.min(inb.len() as u64) as usize;
            f.read_exact(&mut inb[..n]).map_err(|e| e.to_string())?;
            pend.extend_from_slice(&inb[..n]);
            left -= n as u64;
        }
        let r = inflate(&mut st, &pend, &mut outb, MZFlush::None);
        pend.drain(..r.bytes_consumed);
        if r.bytes_written > 0 && !sink(&outb[..r.bytes_written]) { return Ok(()); }
        let progress = r.bytes_consumed > 0 || r.bytes_written > 0;
        match r.status {
            Ok(MZStatus::StreamEnd) => return Ok(()),
            Ok(_) | Err(miniz_oxide::MZError::Buf) if progress || (pend.is_empty() && left > 0) => {}
            Ok(_) | Err(miniz_oxide::MZError::Buf) => return Err(format!("{}: compressed data ends early (damaged zip member)", e.name)),
            Err(e2) => return Err(format!("{}: inflate error {e2:?}", e.name)),
        }
    }
}

// ═══════════════════════════════ import job ═══════════════════════════════

#[derive(Clone, Debug, Default)]
pub struct JobStatus { pub kind: String, pub done: usize, pub total: usize, pub current: String, pub minutes_added: usize, pub errors: Vec<String>, pub finished: Option<u32>, pub running: bool, pub summary: String }

pub static JOB: Mutex<Option<JobStatus>> = Mutex::new(None);

pub fn job_json() -> serde_json::Value {
    match JOB.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        Some(j) => serde_json::json!({"kind":j.kind,"done":j.done,"total":j.total,"current":j.current,"added":j.minutes_added,"errors":j.errors.len(),"running":j.running,"finished":j.finished,"summary":j.summary}),
        None => serde_json::Value::Null,
    }
}
fn job_set(f: impl FnOnce(&mut JobStatus)) { let mut g = JOB.lock().unwrap_or_else(|e| e.into_inner()); f(g.get_or_insert_with(Default::default)); }

/// A source of one day's CSV.
#[derive(Clone, Debug)]
pub enum Source { File(PathBuf, u64), Zip(PathBuf, ZipEntry) }
impl Source {
    pub fn key(&self) -> String {
        match self { Source::File(p, n) => format!("file:{}:{n}", p.file_name().unwrap_or_default().to_string_lossy()), Source::Zip(_, e) => format!("zip:{}:{}", e.name, e.usize_) }
    }
    pub fn name(&self) -> String { match self { Source::File(p, _) => p.file_name().unwrap_or_default().to_string_lossy().into_owned(), Source::Zip(_, e) => e.name.clone() } }
    pub fn date(&self) -> Option<(i32, u32, u32)> { file_date(&self.name()) }
    pub fn read(&self, sink: &mut dyn FnMut(&[u8]) -> bool) -> Result<(), String> {
        match self {
            Source::File(p, _) => {
                let mut f = std::fs::File::open(p).map_err(|e| e.to_string())?;
                let mut b = vec![0u8; 256 * 1024];
                loop { let n = f.read(&mut b).map_err(|e| e.to_string())?; if n == 0 || !sink(&b[..n]) { return Ok(()); } }
            }
            Source::Zip(z, e) => zip_read(z, e, |c| sink(c)),
        }
    }
}

/// Every daily CSV available: loose files in the OHM folder plus members of any *.zip there.  Today's file is left
/// to the live tail.
pub fn sources(ohm_dir: &Path, today: (i32, u32, u32)) -> (Vec<Source>, Vec<String>) {
    let mut v = vec![];
    let mut errs = vec![];
    for e in std::fs::read_dir(ohm_dir).into_iter().flatten().flatten() {
        let p = e.path();
        let n = p.file_name().unwrap_or_default().to_string_lossy().into_owned();
        if file_date(&n).is_some() && n.to_ascii_lowercase().ends_with(".csv") {
            let len = e.metadata().map(|m| m.len()).unwrap_or(0);
            if len > 0 && file_date(&n) != Some(today) { v.push(Source::File(p, len)); }
        } else if n.to_ascii_lowercase().ends_with(".zip") {
            match zip_list(&p) {
                Ok(es) => for z in es { if file_date(&z.name).is_some() && z.usize_ > 0 && z.name.to_ascii_lowercase().ends_with(".csv") { v.push(Source::Zip(p.clone(), z)); } },
                Err(er) => errs.push(format!("{n}: {er}")),
            }
        }
    }
    v.sort_by_key(|s| (s.date(), s.name()));
    (v, errs)
}

fn load_done(ctl: &Path) -> std::collections::BTreeSet<String> {
    std::fs::read_to_string(ctl.join(IMPORT_STATE)).ok().and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .and_then(|v| v["done"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())).unwrap_or_default()
}
fn save_done(ctl: &Path, done: &std::collections::BTreeSet<String>) {
    let _ = crate::live::write_replace(&ctl.join(IMPORT_STATE), &serde_json::json!({"done": done}).to_string());
}

/// Import every not-yet-imported daily CSV into the minute store.  Resumable (per file), duplicate-free (per source
/// key and per minute), cancellable.
pub fn import(log_dir: &Path, ohm_dir: &Path, now: u32, cancel: &std::sync::atomic::AtomicBool) -> JobStatus {
    let ctl = log_dir.join("control");
    let c = crate::timeutil::local_civil(now);
    let (srcs, errs) = sources(ohm_dir, (c.year, c.month as u32, c.day as u32));
    let mut done = load_done(&ctl);
    let todo: Vec<Source> = srcs.into_iter().filter(|s| !done.contains(&s.key())).collect();
    job_set(|j| *j = JobStatus { kind: "import".into(), total: todo.len(), running: true, errors: errs.clone(), ..Default::default() });
    let mut added = 0;
    let mut rows = 0u64;
    for (k, s) in todo.iter().enumerate() {
        if cancel.load(std::sync::atomic::Ordering::Relaxed) { break; }
        job_set(|j| { j.done = k; j.current = s.name(); });
        let Some(d) = s.date() else { continue };
        let mut p = Parser::new(d, F_OHM | F_IMPORTED);
        let mut pending: Vec<CompRec> = vec![];
        let r = s.read(&mut |chunk| { p.feed(chunk); if p.out.len() > 20_000 { pending.append(&mut p.out); } !cancel.load(std::sync::atomic::Ordering::Relaxed) });
        if cancel.load(std::sync::atomic::Ordering::Relaxed) { break; }
        pending.extend(p.finish());
        rows += p.rows;
        match r.and_then(|_| merge(log_dir, &pending).map_err(|e| e.to_string())) {
            Ok(n) => { added += n; done.insert(s.key()); save_done(&ctl, &done); }
            Err(e) => job_set(|j| j.errors.push(if e.starts_with(&s.name()) { e.clone() } else { format!("{}: {e}", s.name()) })),
        }
        job_set(|j| j.minutes_added = added);
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let cancelled = cancel.load(std::sync::atomic::Ordering::Relaxed);
    let mut out = JOB.lock().unwrap_or_else(|e| e.into_inner()).clone().unwrap_or_default();
    out.running = false;
    out.finished = Some(crate::timeutil::now_unix());
    out.done = if cancelled { out.done } else { todo.len() };
    out.summary = format!("{}: {} file(s) read, {} rows → {} new minutes stored{}{}.", if cancelled { "Import cancelled" } else { "Import finished" },
        out.done, rows, added, if todo.is_empty() { " (everything was already imported)" } else { "" },
        if out.errors.is_empty() { String::new() } else { format!("; {} problem(s): {}", out.errors.len(), out.errors.iter().take(3).cloned().collect::<Vec<_>>().join("; ")) });
    *JOB.lock().unwrap_or_else(|e| e.into_inner()) = Some(out.clone());
    out
}

// ═══════════════════════════════ monthly archives (opt-in) ═══════════════════════════════

/// Pack each closed month of raw OHM CSVs (loose files and zip members) into `archive_dir/ohm/OHM_YYYY-MM.7z`
/// (7-Zip LZMA2, verified with `7z t`).  Originals are deleted only when `delete_originals` is set, and only after the
/// archive for that month tested OK.  Zip members are extracted one month at a time into a temporary folder next to
/// the archive.
/// Only LOOSE daily CSVs are archived: days that exist only inside a zip (OpenHardwareMonitor.zip) are already compressed and
/// stay where they are (re-packing them would store them twice).  A loose CSV is deleted (with `delete_originals`) only
/// after its month's archive tested OK AND the day is already in this app's own history (imported), so nothing is lost.
pub fn archive_months(seven: &Path, archive_dir: &Path, ohm_dir: &Path, log_dir: &Path, now: u32, min_age_days: u32, delete_originals: bool, cancel: &std::sync::atomic::AtomicBool) -> JobStatus {
    let imported = load_done(&log_dir.join("control"));
    let mut kept_unimported = 0usize;
    use std::collections::BTreeMap;
    let out_dir = archive_dir.join("ohm");
    let _ = std::fs::create_dir_all(&out_dir);
    let c = crate::timeutil::local_civil(now);
    let (srcs, errs) = sources(ohm_dir, (c.year, c.month as u32, c.day as u32));
    let cutoff = now.saturating_sub(min_age_days * 86_400);
    let mut months: BTreeMap<(i32, u32), Vec<Source>> = BTreeMap::new();
    for s in srcs {
        let Some((y, m, d)) = s.date() else { continue };
        let last_day = crate::timeutil::local_to_unix(if m == 12 { y + 1 } else { y }, if m == 12 { 1 } else { m + 1 }, 1, 0, 0, 0).unwrap_or(u32::MAX);
        let _ = d;
        if matches!(s, Source::File(..)) && (y, m) < (c.year, c.month as u32) && last_day <= cutoff { months.entry((y, m)).or_default().push(s); }
    }
    let todo: Vec<((i32, u32), Vec<Source>)> = months.into_iter().filter(|((y, m), _)| !out_dir.join(format!("OHM_{y:04}-{m:02}.7z")).exists()).collect();
    job_set(|j| *j = JobStatus { kind: "archive".into(), total: todo.len(), running: true, errors: errs, ..Default::default() });
    let (mut raw, mut packed, mut ok_months) = (0u64, 0u64, 0usize);
    for (k, ((y, m), list)) in todo.iter().enumerate() {
        if cancel.load(std::sync::atomic::Ordering::Relaxed) { break; }
        let label = format!("{y:04}-{m:02}");
        job_set(|j| { j.done = k; j.current = label.clone(); });
        let tmp = out_dir.join(format!(".tmp_{label}"));
        let _ = std::fs::remove_dir_all(&tmp);
        let _ = std::fs::create_dir_all(&tmp);
        let mut files: Vec<PathBuf> = vec![];
        let mut failed = None;
        for s in list {
            match s {
                Source::File(p, _) => files.push(p.clone()),
                Source::Zip(_, e) => {
                    let dst = tmp.join(e.name.rsplit(['/', '\\']).next().unwrap_or(&e.name));
                    let mut f = match std::fs::File::create(&dst) { Ok(f) => f, Err(er) => { failed = Some(er.to_string()); break; } };
                    use std::io::Write;
                    let mut werr = None;
                    if let Err(er) = s.read(&mut |b| match f.write_all(b) { Ok(()) => true, Err(x) => { werr = Some(x.to_string()); false } }) { failed = Some(er); break; }
                    if let Some(er) = werr { failed = Some(er); break; }
                    files.push(dst);
                }
            }
        }
        let arc = out_dir.join(format!("OHM_{label}.7z"));
        let size_in: u64 = files.iter().filter_map(|p| std::fs::metadata(p).ok()).map(|m| m.len()).sum();
        let ok = failed.is_none() && {
            let mut cmd = std::process::Command::new(seven);
            cmd.args(["a", "-t7z", "-mx=9", "-mmt=2", "-ms=on", "-bso0", "-bsp0", "-y"]).arg(&arc).args(&files);
            crate::archive::run_ok(&mut cmd) && crate::archive::run_ok(std::process::Command::new(seven).arg("t").arg(&arc))
        };
        let _ = std::fs::remove_dir_all(&tmp);
        if !ok {
            let _ = std::fs::remove_file(&arc);
            job_set(|j| j.errors.push(format!("{label}: {}", failed.clone().unwrap_or_else(|| "7-Zip failed or the archive did not test OK; originals kept".into()))));
            continue;
        }
        let sz = std::fs::metadata(&arc).map(|m| m.len()).unwrap_or(0);
        raw += size_in;
        packed += sz;
        ok_months += 1;
        if delete_originals {
            for s in list { if let Source::File(p, _) = s { if imported.contains(&s.key()) { let _ = std::fs::remove_file(p); } else { kept_unimported += 1; } } }
        }
    }
    let mut out = JOB.lock().unwrap_or_else(|e| e.into_inner()).clone().unwrap_or_default();
    out.running = false;
    out.finished = Some(crate::timeutil::now_unix());
    out.done = ok_months;
    out.summary = if todo.is_empty() { "Archive: every closed month is already archived.".into() } else {
        format!("Archived {ok_months} month(s): {:.1} GB → {:.0} MB ({:.0} % smaller){}{}.", raw as f64 / 1e9, packed as f64 / 1e6, 100.0 * (1.0 - packed as f64 / raw.max(1) as f64),
            if delete_originals { if kept_unimported > 0 { format!("; loose daily CSVs removed except {kept_unimported} not imported yet (kept until imported)") } else { "; loose daily CSVs of archived months removed".to_string() } } else { "; originals kept (archive_delete_originals = false)".to_string() },
            if out.errors.is_empty() { String::new() } else { format!("; {} problem(s)", out.errors.len()) })
    };
    *JOB.lock().unwrap_or_else(|e| e.into_inner()) = Some(out.clone());
    out
}

/// Facts for the dashboard's Data & archives page (cheap: zip central directory and file sizes only).
/// The Open Hardware Monitor folder in effect: the configured one, or with `ohm_directory = auto` the folder of the
/// running OpenHardwareMonitor.exe (None when it is not running).
pub fn ohm_dir(cfg: &crate::config::Config) -> Option<PathBuf> {
    cfg.telemetry.ohm_dir.clone().or_else(|| if cfg.telemetry.ohm_auto { find_ohm_dir() } else { None })
}

pub fn info_json(cfg: &crate::config::Config) -> String {
    // one month in memory at a time
    let (mut minutes, mut imported, mut first, mut last) = (0usize, 0usize, None::<u32>, None::<u32>);
    for (_, p) in month_files(&cfg.log_dir) {
        let r = read_file(&p);
        minutes += r.len();
        imported += r.iter().filter(|x| x.flags & F_IMPORTED != 0).count();
        if let Some(a) = r.iter().map(|x| x.ts).min() { first = Some(first.map_or(a, |f: u32| f.min(a))); }
        if let Some(b) = r.iter().map(|x| x.ts).max() { last = Some(last.map_or(b, |l: u32| l.max(b))); }
    }
    let od = ohm_dir(cfg);
    let c = crate::timeutil::local_civil(crate::timeutil::now_unix());
    let (srcs, errs) = od.as_ref().map(|d| sources(d, (c.year, c.month as u32, c.day as u32))).unwrap_or_default();
    let done = load_done(&cfg.log_dir.join("control"));
    let zipped = srcs.iter().filter(|s| matches!(s, Source::Zip(..))).count();
    let raw: u64 = srcs.iter().map(|s| match s { Source::File(_, n) => *n, Source::Zip(_, e) => e.usize_ }).sum();
    let zip_bytes: u64 = od.as_ref().map(|d| std::fs::read_dir(d).into_iter().flatten().flatten()
        .filter(|e| e.file_name().to_string_lossy().to_ascii_lowercase().ends_with(".zip")).filter_map(|e| e.metadata().ok()).map(|m| m.len()).sum()).unwrap_or(0);
    let store: u64 = std::fs::read_dir(&cfg.log_dir).into_iter().flatten().flatten()
        .filter(|e| { let n = e.file_name().to_string_lossy().into_owned(); n.starts_with("hw_") && n.ends_with(".bin") }).filter_map(|e| e.metadata().ok()).map(|m| m.len()).sum();
    serde_json::json!({
        "ohm_dir": od.as_ref().map(|p| p.display().to_string()), "ohm_auto": cfg.telemetry.ohm_auto && cfg.telemetry.ohm_dir.is_none(),
        "archive_dir": cfg.archive.archive_dir.display().to_string(), "native_gpu": cfg.telemetry.native_gpu, "native_cpu": cfg.telemetry.native_cpu,
        "days_available": srcs.len(), "days_in_zip": zipped, "days_imported": srcs.iter().filter(|s| done.contains(&s.key())).count(),
        "raw_bytes": raw, "zip_bytes": zip_bytes, "store_bytes": store, "problems": errs,
        "first_day": srcs.first().and_then(|s| s.date()).map(|d| format!("{:04}-{:02}-{:02}", d.0, d.1, d.2)),
        "last_day": srcs.last().and_then(|s| s.date()).map(|d| format!("{:04}-{:02}-{:02}", d.0, d.1, d.2)),
        "minutes": minutes, "first": first, "last": last, "minutes_imported": imported,
        "archives": archives(&cfg.archive.archive_dir), "seven_zip": crate::archive::find_7z(&cfg.archive.seven_zip_path).is_some(),
        "archive_ohm": cfg.telemetry.archive_ohm, "archive_delete_originals": cfg.telemetry.archive_delete_originals, "archive_after_days": cfg.telemetry.archive_after_days,
        "auto_collect": cfg.telemetry.auto_import, "topology": if cfg.telemetry.chain { "chain" } else { "separate" }, "charger_efficiency": cfg.telemetry.charger_efficiency,
    }).to_string()
}

/// Archives present: [(name, bytes)].
pub fn archives(archive_dir: &Path) -> Vec<(String, u64)> {
    let mut v: Vec<(String, u64)> = std::fs::read_dir(archive_dir.join("ohm")).into_iter().flatten().flatten()
        .filter_map(|e| { let n = e.file_name().to_string_lossy().into_owned(); n.ends_with(".7z").then(|| (n, e.metadata().map(|m| m.len()).unwrap_or(0))) }).collect();
    v.sort();
    v
}

// ═══════════════════════════════ service thread ═══════════════════════════════

/// Latest component reading for the live view / tray (None = no source).
pub static LATEST: Mutex<Option<Latest>> = Mutex::new(None);
/// Which sources are in use right now (for the dashboard's Data page).
pub static SOURCES: Mutex<(bool, bool, bool)> = Mutex::new((false, false, false)); // (ohm, nvml, energy meter)

pub fn latest() -> Option<Latest> {
    let l = *LATEST.lock().unwrap_or_else(|e| e.into_inner());
    l.filter(|x| crate::timeutil::now_unix().saturating_sub(x.ts) <= 30)
}

/// The hw thread: tails Open Hardware Monitor, reads native sources, stores per-minute history, runs import/archive
/// jobs on request (and automatically, once a day, at background priority).
pub fn spawn(sh: std::sync::Arc<crate::engine::Shared>) {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    let _ = std::thread::Builder::new().name("hw".into()).stack_size(512 * 1024).spawn(move || {
        let started = crate::timeutil::now_unix();
        let mut tail = Tail::default();
        let (mut nvml, mut emi): (Option<crate::hwnative::Nvml>, Option<crate::hwnative::Emi>) = (None, None);
        let (mut nvml_tried, mut emi_tried) = (0u32, 0u32);
        let mut nagg = MinuteAgg::default();
        let mut pend: std::collections::BTreeMap<u32, (Option<CompRec>, Option<CompRec>)> = Default::default();
        let cancel = Arc::new(AtomicBool::new(false));
        let running = Arc::new(AtomicBool::new(false));
        let mut last_auto_day = 0u32;
        let first_delay: u32 = {
            #[cfg(debug_assertions)]
            { std::env::var("BT_TEST_HW_IMPORT_DELAY").ok().and_then(|v| v.parse().ok()).unwrap_or(600) }
            #[cfg(not(debug_assertions))]
            { 600 }
        };
        let mut auto_dir: Option<PathBuf> = None;
        let mut auto_checked = 0u32;
        while !sh.stop.load(Ordering::Relaxed) {
            let cfg0 = sh.cfg();
            let now = crate::timeutil::now_unix();
            // `ohm_directory = auto`: look for a running Open Hardware Monitor (again every 2 minutes while not found)
            if cfg0.telemetry.ohm_auto && (auto_dir.is_none() && now.saturating_sub(auto_checked) >= 120 || auto_checked == 0) {
                auto_checked = now.max(1);
                let found = find_ohm_dir();
                if found.is_some() && found != auto_dir { crate::log_info!("Laptop telemetry: Open Hardware Monitor found in {}", found.as_ref().unwrap().display()); }
                auto_dir = found;
            }
            let cfg = if cfg0.telemetry.ohm_auto && auto_dir.is_some() { let mut c = (*cfg0).clone(); c.telemetry.ohm_dir = auto_dir.clone(); std::sync::Arc::new(c) } else { cfg0 };
            let t = &cfg.telemetry;
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                // 1. Open Hardware Monitor (backup / supplement)
                let (ohm_lat, ohm_done) = match &t.ohm_dir { Some(d) => tail.poll(d, now), None => (None, vec![]) };
                let ohm_live = ohm_lat.is_some();
                // 2. native sources first.  NVIDIA: `auto` polls NVML while Open Hardware Monitor runs (it polls the GPU anyway)
                //    or the laptop is on AC — on battery alone, polling could keep a sleeping Optimus GPU awake.
                let on_ac = crate::battery::read().map_or(true, |b| b.ac);
                let want_gpu = t.native_gpu == "on" || (t.native_gpu == "auto" && (ohm_live || on_ac));
                if want_gpu && nvml.is_none() && now.saturating_sub(nvml_tried) >= 600 { nvml = crate::hwnative::Nvml::open(); nvml_tried = now; }
                if t.native_cpu && emi.is_none() && now.saturating_sub(emi_tried) >= 600 { emi = crate::hwnative::Emi::open(); emi_tried = now; }
                let mut native = Latest { ts: now, v: [f32::NAN; NF], flags: 0, src: [0; NF] };
                if want_gpu { if let Some(g) = nvml.as_ref().map(|n| n.read()) {
                    if let Some(p) = g.power_w { native.v[4] = p; native.flags |= F_NATIVE_GPU; }
                    if let Some(x) = g.load { native.v[8] = x; } if let Some(x) = g.temp { native.v[10] = x; }
                } }
                if t.native_cpu { if let Some(c) = emi.as_ref().map(|e| e.read()) {
                    if let Some(p) = c.pkg_w { native.v[0] = p; native.flags |= F_NATIVE_CPU; }
                    if let Some(p) = c.cores_w { native.v[1] = p; } if let Some(p) = c.gfx_w { native.v[2] = p; } if let Some(p) = c.dram_w { native.v[3] = p; }
                } }
                let have_native = native.v.iter().any(|x| x.is_finite());
                let lat = merge_latest(have_native.then_some(native), ohm_lat);
                // 3. history: native minutes and OHM minutes meet in a short buffer and are merged field by field
                if have_native { native.v[5] = native.v[0]; native.v[6] = native.v[4]; if let Some(r) = nagg.push(now, &native.v, native.flags) { pend.entry(r.ts).or_default().0 = Some(r); } }
                for r in ohm_done { pend.entry(r.ts).or_default().1 = Some(r); }
                let mut done = vec![];
                while let Some((&k, _)) = pend.iter().next() {
                    if k + 60 + 20 > now && pend.len() < 30 { break; }
                    let (n, h) = pend.remove(&k).unwrap();
                    if let Some(m) = merge_minute(n.as_ref(), h.as_ref()) { done.push(m); }
                }
                *LATEST.lock().unwrap_or_else(|e| e.into_inner()) = lat;
                *SOURCES.lock().unwrap_or_else(|e| e.into_inner()) = (ohm_live, nvml.is_some() && want_gpu && native.v[4].is_finite(), emi.is_some() && native.v[0].is_finite());
                if !done.is_empty() {
                    if let Err(e) = append(&cfg.log_dir, &done) {
                        crate::logger::log_limited(crate::logger::Level::Warn, "hw-write", std::time::Duration::from_secs(3600), &format!("[BT-S408] cannot write laptop telemetry history: {e}"));
                    }
                }
                // 3. jobs: on request, and the daily automatic import / archive
                let req = cfg.log_dir.join("control").join(JOB_REQ);
                let mut job: Option<String> = None;
                if req.exists() {
                    let w = std::fs::read_to_string(&req).unwrap_or_default().trim().to_ascii_lowercase();
                    let _ = std::fs::remove_file(&req);
                    match w.as_str() {
                        "cancel" => cancel.store(true, Ordering::Relaxed),
                        "import" | "archive" => job = Some(w),
                        _ => crate::log_warn!("[BT-W721] ignored an unknown laptop-telemetry request '{}'", w.chars().take(20).collect::<String>()),
                    }
                }
                let day = crate::timeutil::local_civil(now);
                let dkey = day.year as u32 * 400 + day.month * 32 + day.day;
                if job.is_none() && t.ohm_dir.is_some() && now.saturating_sub(started) >= first_delay && dkey != last_auto_day {
                    last_auto_day = dkey;
                    if t.auto_import { job = Some("import".into()); }
                    if t.archive_ohm { job = Some(if t.auto_import { "import+archive".into() } else { "archive".into() }); }
                }
                if let (Some(kind), false) = (job, running.load(Ordering::Relaxed)) {
                    let Some(ohm) = t.ohm_dir.clone() else {
                        *JOB.lock().unwrap_or_else(|e| e.into_inner()) = Some(JobStatus { kind, finished: Some(now), summary: "Open Hardware Monitor folder is not set ([TELEMETRY] ohm_directory).".into(), errors: vec!["no folder".into()], ..Default::default() });
                        return;
                    };
                    cancel.store(false, Ordering::Relaxed);
                    running.store(true, Ordering::Relaxed);
                    let (c2, r2, cfg2) = (cancel.clone(), running.clone(), cfg.clone());
                    let _ = std::thread::Builder::new().name("hw-job".into()).stack_size(1024 * 1024).spawn(move || {
                        background_priority();
                        if kind.contains("import") {
                            let j = import(&cfg2.log_dir, &ohm, crate::timeutil::now_unix(), &c2);
                            crate::log_info!("Laptop telemetry: {}", j.summary);
                        }
                        if kind.contains("archive") && !c2.load(Ordering::Relaxed) {
                            match crate::archive::find_7z(&cfg2.archive.seven_zip_path) {
                                Some(z) => { let j = archive_months(&z, &cfg2.archive.archive_dir, &ohm, &cfg2.log_dir, crate::timeutil::now_unix(), cfg2.telemetry.archive_after_days, cfg2.telemetry.archive_delete_originals, &c2); crate::log_info!("Laptop telemetry: {}", j.summary); }
                                None => { *JOB.lock().unwrap_or_else(|e| e.into_inner()) = Some(JobStatus { kind: "archive".into(), finished: Some(crate::timeutil::now_unix()), summary: "7-Zip was not found: monthly archives need 7-Zip ([ARCHIVAL] seven_zip_path).".into(), errors: vec!["7-Zip missing".into()], ..Default::default() }); }
                            }
                        }
                        r2.store(false, Ordering::Relaxed);
                    });
                }
            }));
            if r.is_err() { crate::log_error!("[BT-S409] laptop telemetry thread recovered from an internal error"); }
            std::thread::sleep(std::time::Duration::from_secs(5));
        }
    });
}

/// Folder of a running OpenHardwareMonitor.exe (that is where it writes its CSV logs), else common install folders.
#[cfg(windows)]
pub fn find_ohm_dir() -> Option<PathBuf> {
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS};
    use windows_sys::Win32::System::Threading::{OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION};
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap != INVALID_HANDLE_VALUE {
            let mut e: PROCESSENTRY32W = std::mem::zeroed();
            e.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
            let mut ok = Process32FirstW(snap, &mut e) != 0;
            while ok {
                let n = e.szExeFile.iter().position(|c| *c == 0).unwrap_or(e.szExeFile.len());
                if String::from_utf16_lossy(&e.szExeFile[..n]).eq_ignore_ascii_case("OpenHardwareMonitor.exe") {
                    let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, e.th32ProcessID);
                    if !h.is_null() {
                        let mut buf = [0u16; 1024];
                        let mut len = buf.len() as u32;
                        let r = QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut len);
                        CloseHandle(h);
                        if r != 0 {
                            let p = PathBuf::from(String::from_utf16_lossy(&buf[..len as usize]));
                            if let Some(d) = p.parent() { CloseHandle(snap); return Some(d.to_path_buf()); }
                        }
                    }
                }
                ok = Process32NextW(snap, &mut e) != 0;
            }
            CloseHandle(snap);
        }
    }
    let pf = std::env::var("ProgramFiles").unwrap_or_else(|_| r"C:\Program Files".into());
    [format!(r"{pf}\OpenHardwareMonitor"), format!(r"{pf}\Open Hardware Monitor")].into_iter().map(PathBuf::from).find(|d| d.join("OpenHardwareMonitor.exe").is_file())
}
#[cfg(not(windows))]
pub fn find_ohm_dir() -> Option<PathBuf> { std::env::var("BT_TEST_OHM_DIR").ok().map(PathBuf::from) }

#[cfg(windows)]
fn background_priority() {
    use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN};
    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN as i32); }
}
#[cfg(not(windows))]
fn background_priority() {}

// ═══════════════════════════════ power-flow model ═══════════════════════════════

/// One plug's reading as the model needs it.
#[derive(Clone, Copy, Debug, Default)]
pub struct PlugNow { pub online: bool, pub relay: Option<bool>, pub w: Option<f32>, pub v: Option<f32>, pub ma: Option<u32> }

/// Mains → Always-On Socket → Laptop Charger → Laptop ⇄ Battery (topology "chain"), or the two plugs side by side
/// ("separate").  Every number carries its kind; nothing is invented when a reading is missing.
pub fn flow(chain: bool, eff: f64, ac: bool, charging: bool, batt_mw: Option<i32>, charger: PlugNow, socket: PlugNow, hw: Option<Latest>) -> serde_json::Value {
    use serde_json::json;
    let r1 = |x: f64| (x * 10.0).round() / 10.0;
    let charger_on = charger.online && charger.relay == Some(true);
    let socket_on = socket.online && socket.relay == Some(true);
    let bw = batt_mw.map(|m| m as f64 / 1000.0);
    // what the AC adapter delivers into the laptop (estimated from the wall reading)
    let dc_in = if ac { charger.w.filter(|_| charger_on).map(|w| w as f64 * eff) } else { Some(0.0) };
    // laptop system draw
    let (laptop, lkind) = if !ac { (bw.map(|b| (-b).max(0.0)), "reported") }
        else { (dc_in.zip(bw).map(|(i, b)| (i - b.max(0.0)).max(0.0)), "estimated") };
    let parts = hw.map(|h| (h.v[0], h.v[3], h.v[4], h.v[1], h.v[2], h.flags));
    let fin = |x: f32| x.is_finite().then_some(x as f64);
    let (cpu, dram, gpu) = parts.map(|p| (fin(p.0), fin(p.1), fin(p.2))).unwrap_or((None, None, None));
    let rest = laptop.and_then(|l| { let k = cpu.unwrap_or(0.0) + dram.unwrap_or(0.0) + gpu.unwrap_or(0.0); (cpu.is_some() || gpu.is_some()).then(|| l - k) });
    let src = |f: u16| match (f & (F_NATIVE_CPU | F_NATIVE_GPU) != 0, f & F_OHM != 0) { (true, true) => "native + Open Hardware Monitor", (true, false) => "native", (false, true) => "Open Hardware Monitor", _ => "" };
    let others = if chain { socket.w.zip(charger.w).map(|(s, c)| s as f64 - if charger_on { c as f64 } else { 0.0 }) } else { socket.w.map(|s| s as f64) };
    json!({
        "topology": if chain { "chain" } else { "separate" },
        "mains_v": socket.v.or(charger.v),
        "socket": { "on": socket_on, "online": socket.online, "w": socket.w, "v": socket.v, "ma": socket.ma, "kind": "reported" },
        "charger": { "on": charger_on, "online": charger.online, "w": charger.w, "v": charger.v, "ma": charger.ma, "kind": "reported" },
        "others": { "w": others.map(|x| r1(x.max(0.0))), "kind": "derived", "inconsistent": others.map_or(false, |x| x < -3.0),
                    "detail": if chain { "Always-On Socket reading minus the charger plug reading (the charger is plugged into the socket)" } else { "Always-On Socket reading" } },
        "adapter_out_w": dc_in.map(r1), "adapter_kind": "estimated", "efficiency": eff,
        "laptop": { "w": laptop.map(r1), "kind": lkind, "on_battery": !ac,
                    "detail": if !ac { "battery discharge power reported by the battery" } else { "adapter output (charger plug × efficiency) minus battery charging power" } },
        "battery": { "w": bw.map(r1), "charging": charging, "kind": "reported" },
        "parts": {
            "cpu_w": cpu.map(r1), "cores_w": parts.and_then(|p| fin(p.3)).map(r1), "igpu_w": parts.and_then(|p| fin(p.4)).map(r1), "dram_w": dram.map(r1), "gpu_w": gpu.map(r1),
            "rest_w": rest.map(|x| r1(x.max(0.0))), "rest_negative": rest.map_or(false, |x| x < -2.0),
            "cpu_load": hw.and_then(|h| fin(h.v[7])).map(r1), "gpu_load": hw.and_then(|h| fin(h.v[8])).map(r1), "cpu_temp": hw.and_then(|h| fin(h.v[9])).map(r1), "gpu_temp": hw.and_then(|h| fin(h.v[10])).map(r1),
            "source": parts.map(|p| src(p.5)), "age_s": hw.map(|h| crate::timeutil::now_unix().saturating_sub(h.ts)),
            // v2.6: where each value came from (native first, Open Hardware Monitor fills gaps)
            "src": hw.map(|h| { let n = |i: usize| match h.src[i] { 1 => "native", 2 => "ohm", _ => "" }; json!({"cpu_w": n(0), "cores_w": n(1), "igpu_w": n(2), "dram_w": n(3), "gpu_w": n(4), "cpu_load": n(7), "gpu_load": n(8), "cpu_temp": n(9), "gpu_temp": n(10)}) }),
        },
    })
}

// ═══════════════════════════════ tests ═══════════════════════════════

#[cfg(test)]
mod tests {
    use super::*;
    pub const IDS: &str = ",/intelcpu/0/load/1,/intelcpu/0/load/0,/intelcpu/0/temperature/0,/intelcpu/0/temperature/1,/intelcpu/0/clock/1,/intelcpu/0/clock/2,/intelcpu/0/power/0,/intelcpu/0/power/1,/intelcpu/0/power/2,/intelcpu/0/power/3,/intelcpu/0/clock/0,/nvidiagpu/0/temperature/0,/nvidiagpu/0/load/0,/nvidiagpu/0/power/0";
    pub const NAMES_: &str = "Time,\"CPU Core #1\",\"CPU Total\",\"CPU Core #1\",\"CPU Package\",\"CPU Core #1\",\"CPU Core #2\",\"CPU Package\",\"CPU Cores\",\"CPU Graphics\",\"CPU DRAM\",\"Bus Speed\",\"GPU Core\",\"GPU Core\",\"GPU Power\"";
    pub fn row(t: &str, pkg: f32, gpu: f32) -> String { format!("{t},50,40,70,75,2400,2600,{pkg},{},0.5,2.5,99.7,56,11,{gpu}", pkg * 0.8) }

    #[test]
    fn native_first_ohm_fills_gaps() {
        let mut nv = [f32::NAN; NF]; nv[0] = 18.0; nv[4] = 6.0;
        let mut ov = [f32::NAN; NF]; ov[0] = 22.0; ov[1] = 17.0; ov[4] = 9.0; ov[7] = 40.0;
        let l = merge_latest(Some(Latest { ts: 5, v: nv, flags: F_NATIVE_CPU | F_NATIVE_GPU, src: [1; NF] }), Some(Latest { ts: 4, v: ov, flags: F_OHM, src: [2; NF] })).unwrap();
        assert_eq!((l.v[0], l.v[4], l.v[1], l.v[7]), (18.0, 6.0, 17.0, 40.0));
        assert_eq!((l.src[0], l.src[4], l.src[1], l.src[7], l.src[2]), (1, 1, 2, 2, 0));
        assert!(l.flags & F_OHM != 0 && l.flags & F_NATIVE_CPU != 0);
        assert!(merge_latest(None, None).is_none());
        let only_ohm = merge_latest(None, Some(Latest { ts: 4, v: ov, flags: F_OHM, src: [2; NF] })).unwrap();
        assert_eq!((only_ohm.v[0], only_ohm.src[0]), (22.0, 2));
        // minutes: native value wins, peaks keep the higher one, OHM fills the rest
        let mut a = CompRec::empty(60); a.v[0] = 18.0; a.v[5] = 25.0; a.flags = F_NATIVE_CPU;
        let mut b = CompRec::empty(60); b.v[0] = 22.0; b.v[5] = 31.0; b.v[9] = 70.0; b.flags = F_OHM;
        let m = merge_minute(Some(&a), Some(&b)).unwrap();
        assert_eq!((m.v[0], m.v[5], m.v[9]), (18.0, 31.0, 70.0));
        assert_eq!(m.flags, F_NATIVE_CPU | F_OHM);
        assert_eq!(merge_minute(None, Some(&b)).unwrap().v[0], 22.0);
    }

    #[test]
    fn colmap_and_row() {
        std::env::set_var("BT_TZ_OFFSET_SECS", "0");
        let m = ColMap::build(IDS, NAMES_).unwrap();
        let (ts, v) = m.row(&row("12/12/2026 00:00:47", 45.1, 7.9), (2026, 12, 12)).unwrap();
        assert_eq!(ts, crate::timeutil::local_to_unix(2026, 12, 12, 0, 0, 47).unwrap());
        assert_eq!(v[0], 45.1); assert!((v[1] - 36.08).abs() < 0.01); assert_eq!(v[2], 0.5); assert_eq!(v[3], 2.5); assert_eq!(v[4], 7.9);
        assert_eq!(v[7], 40.0); assert_eq!(v[8], 11.0); assert_eq!(v[9], 75.0); assert_eq!(v[10], 56.0); assert_eq!(v[11], 2500.0);
        // dd/MM disambiguated by the file date
        assert_eq!(parse_time("13/05/2025 10:00:00", (2025, 5, 13)), crate::timeutil::local_to_unix(2025, 5, 13, 10, 0, 0));
        assert_eq!(parse_time("05/06/2025 10:00:00", (2025, 6, 5)), crate::timeutil::local_to_unix(2025, 6, 5, 10, 0, 0));
        assert_eq!(parse_time("06/05/2025 10:00:00", (2025, 6, 5)), crate::timeutil::local_to_unix(2025, 6, 5, 10, 0, 0));
        assert_eq!(parse_time("6/5/2025 1:00:00 PM", (2025, 6, 5)), crate::timeutil::local_to_unix(2025, 6, 5, 13, 0, 0));
        assert!(m.row("garbage", (2026, 1, 1)).is_none());
        // glitch values dropped
        let (_, g) = m.row(&row("12/12/2026 00:00:48", 9999.0, 7.9), (2026, 12, 12)).unwrap();
        assert!(g[0].is_nan());
        assert_eq!(file_date("x/OpenHardwareMonitorLog-2025-04-06.csv"), Some((2025, 4, 6)));
        assert!(ColMap::build("a,b", "c").is_none());
    }

    fn csv(day: u32, secs: u32) -> String {
        let mut s = format!("{IDS}\r\n{NAMES_}\r\n");
        for i in 0..secs { s.push_str(&row(&format!("12/{day:02}/2026 {:02}:{:02}:{:02}", i / 3600, (i / 60) % 60, i % 60), 10.0 + (i % 60) as f32, 5.0)); s.push_str("\r\n"); }
        s
    }

    #[test]
    fn parser_minutes_chunked() {
        std::env::set_var("BT_TZ_OFFSET_SECS", "0");
        let text = csv(1, 180);
        let mut p = Parser::new((2026, 12, 1), F_OHM);
        for ch in text.as_bytes().chunks(77) { p.feed(ch); }
        let r = p.finish();
        assert_eq!(r.len(), 3);
        assert!((r[0].v[0] - 39.5).abs() < 0.01, "{}", r[0].v[0]);
        assert_eq!(r[0].v[5], 69.0);
        assert_eq!(p.rows, 180);
    }

    #[test]
    fn store_roundtrip_merge_downsample() {
        std::env::set_var("BT_TZ_OFFSET_SECS", "0");
        let d = std::env::temp_dir().join(format!("bt_hw_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d); std::fs::create_dir_all(&d).unwrap();
        let t0 = crate::timeutil::local_to_unix(2026, 11, 30, 23, 58, 0).unwrap();
        let mk = |k: u32, w: f32| { let mut r = CompRec::empty(t0 + k * 60); r.v[0] = w; r.v[4] = 3.21; r.flags = F_OHM; r };
        append(&d, &[mk(0, 10.0), mk(1, 11.0), mk(2, 12.0), mk(3, 13.0)]).unwrap(); // spans two months
        assert!(d.join("hw_2026_11.bin").exists() && d.join("hw_2026_12.bin").exists());
        assert_eq!(merge(&d, &[mk(1, 99.0), mk(4, 14.0)]).unwrap(), 1);
        let all = read_range(&d, 0, u32::MAX);
        assert_eq!(all.len(), 5);
        assert_eq!(all[1].v[0], 11.0, "existing minute wins");
        assert!((all[0].v[4] - 3.21).abs() < 0.006);
        assert!(all[0].v[8].is_nan());
        let ds = downsample(&all, 3600);
        assert_eq!(ds.len(), 2);
        let j = to_json(&all);
        assert!(j.starts_with("{\"fields\":[\"cpu_w\"") && j.contains("null"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn zip_read_large_deflated_member() {
        // regression for v2.6.0 "inflate error Buf": a member that decompresses to several output buffers after its
        // compressed bytes were all read in one go (typical OHM day: 3-30 MB of very repetitive CSV)
        let d = std::env::temp_dir().join(format!("bt_zbig_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d); std::fs::create_dir_all(&d).unwrap();
        let text = csv(1, 60_000);
        assert!(text.len() > 3 * 512 * 1024);
        let data = miniz_oxide::deflate::compress_to_vec(text.as_bytes(), 6);
        assert!(data.len() < 256 * 1024, "test needs the whole member in one input chunk");
        let name = "OpenHardwareMonitorLog-2026-12-01.csv";
        let mut z = vec![0x50, 0x4b, 3, 4, 20, 0, 0, 0]; z.extend(8u16.to_le_bytes()); z.extend([0u8; 8]);
        z.extend((data.len() as u32).to_le_bytes()); z.extend((text.len() as u32).to_le_bytes()); z.extend((name.len() as u16).to_le_bytes()); z.extend(0u16.to_le_bytes());
        z.extend(name.as_bytes()); z.extend(&data);
        let p = d.join("x.zip"); std::fs::write(&p, &z).unwrap();
        let e = ZipEntry { name: name.into(), offset: 0, csize: data.len() as u64, usize_: text.len() as u64, method: 8 };
        let mut out = Vec::new();
        zip_read(&p, &e, |b| { out.extend_from_slice(b); true }).unwrap();
        assert_eq!(out.len(), text.len());
        assert!(out == text.as_bytes());
        // truncated member: an error, not a silent partial read
        let cut = ZipEntry { csize: data.len() as u64 / 2, ..e.clone() };
        std::fs::write(&p, &z[..30 + name.len() + data.len() / 2]).unwrap();
        assert!(zip_read(&p, &cut, |_| true).is_err());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn zip_stream_and_import_resume_dedupe() {
        std::env::set_var("BT_TZ_OFFSET_SECS", "0");
        let d = std::env::temp_dir().join(format!("bt_hwi_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let (logs, ohm) = (d.join("logs"), d.join("ohm"));
        std::fs::create_dir_all(logs.join("control")).unwrap(); std::fs::create_dir_all(&ohm).unwrap();
        // a zip with one deflated and one stored member, written by hand
        let members = [("OpenHardwareMonitorLog-2026-12-01.csv", csv(1, 600), true), ("OpenHardwareMonitorLog-2026-12-02.csv", csv(2, 120), false)];
        let mut z = vec![]; let mut cdir = vec![];
        for (name, text, deflate) in &members {
            let data = if *deflate { miniz_oxide::deflate::compress_to_vec(text.as_bytes(), 6) } else { text.as_bytes().to_vec() };
            let off = z.len() as u32;
            let mut h = vec![0x50, 0x4b, 3, 4, 20, 0, 0, 0]; h.extend((if *deflate { 8u16 } else { 0 }).to_le_bytes()); h.extend([0u8; 8]);
            h.extend((data.len() as u32).to_le_bytes()); h.extend((text.len() as u32).to_le_bytes()); h.extend((name.len() as u16).to_le_bytes()); h.extend(0u16.to_le_bytes());
            z.extend(&h); z.extend(name.as_bytes()); z.extend(&data);
            let mut c = vec![0x50, 0x4b, 1, 2, 20, 0, 20, 0, 0, 0]; c.extend((if *deflate { 8u16 } else { 0 }).to_le_bytes()); c.extend([0u8; 8]);
            c.extend((data.len() as u32).to_le_bytes()); c.extend((text.len() as u32).to_le_bytes()); c.extend((name.len() as u16).to_le_bytes()); c.extend([0u8; 12]); c.extend(off.to_le_bytes());
            c.extend(name.as_bytes()); cdir.extend(c);
        }
        let cd_off = z.len() as u32; z.extend(&cdir);
        let mut e = vec![0x50, 0x4b, 5, 6, 0, 0, 0, 0]; e.extend(2u16.to_le_bytes()); e.extend(2u16.to_le_bytes()); e.extend((cdir.len() as u32).to_le_bytes()); e.extend(cd_off.to_le_bytes()); e.extend(0u16.to_le_bytes());
        z.extend(e);
        std::fs::write(ohm.join("OpenHardwareMonitor.zip"), &z).unwrap();
        std::fs::write(ohm.join("OpenHardwareMonitorLog-2026-12-03.csv"), csv(3, 60)).unwrap();
        let l = zip_list(&ohm.join("OpenHardwareMonitor.zip")).unwrap();
        assert_eq!(l.len(), 2);
        let mut got = 0; zip_read(&ohm.join("OpenHardwareMonitor.zip"), &l[0], |b| { got += b.len(); true }).unwrap();
        assert_eq!(got, members[0].1.len());
        let now = crate::timeutil::local_to_unix(2026, 12, 12, 12, 0, 0).unwrap();
        let no = std::sync::atomic::AtomicBool::new(false);
        let j = import(&logs, &ohm, now, &no);
        assert_eq!(j.total, 3, "{:?}", j);
        assert_eq!(j.minutes_added, 10 + 2 + 1, "{}", j.summary);
        assert!(j.errors.is_empty(), "{:?}", j.errors);
        let j2 = import(&logs, &ohm, now, &no);
        assert_eq!((j2.total, j2.minutes_added), (0, 0));
        assert!(j2.summary.contains("already imported"));
        let recs = read_range(&logs, 0, u32::MAX);
        assert_eq!(recs.len(), 13);
        assert!(recs.iter().all(|r| r.flags & F_IMPORTED != 0));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn flow_scenarios() {
        let p = |on: bool, w: f32| PlugNow { online: true, relay: Some(on), w: Some(w), v: Some(250.0), ma: Some(300) };
        let hw = Some(Latest { ts: crate::timeutil::now_unix(), v: { let mut v = [f32::NAN; NF]; v[0] = 20.0; v[3] = 2.0; v[4] = 8.0; v }, flags: F_OHM, src: [2; NF] });
        // both ON, charging at 23 W, charger wall 85 W, socket 145 W
        let f = flow(true, 0.88, true, true, Some(23_000), p(true, 85.0), p(true, 145.0), hw);
        assert_eq!(f["others"]["w"], 60.0);
        assert_eq!(f["laptop"]["kind"], "estimated");
        assert!((f["laptop"]["w"].as_f64().unwrap() - (85.0 * 0.88 - 23.0)).abs() < 0.11);
        assert!((f["parts"]["rest_w"].as_f64().unwrap() - (85.0 * 0.88 - 23.0 - 30.0)).abs() < 0.2);
        // charger OFF → laptop on battery, socket = others
        let f = flow(true, 0.88, false, false, Some(-44_100), p(false, 0.0), p(true, 60.2), hw);
        assert_eq!(f["laptop"]["on_battery"], true);
        assert_eq!(f["laptop"]["w"], 44.1);
        assert_eq!(f["laptop"]["kind"], "reported");
        assert!((f["others"]["w"].as_f64().unwrap() - 60.2).abs() < 0.05);
        assert_eq!(f["charger"]["on"], false);
        // socket OFF (manual) → nothing downstream gets mains
        let f = flow(true, 0.88, false, false, Some(-30_000), p(false, 0.0), p(false, 0.0), None);
        assert_eq!(f["socket"]["on"], false);
        assert!(f["parts"]["rest_w"].is_null());
        // separate topology: others = socket reading
        let f = flow(false, 0.9, true, false, Some(0), p(true, 40.0), p(true, 70.0), None);
        assert_eq!(f["others"]["w"], 70.0);
    }

    #[test]
    fn tail_reads_only_new_rows() {
        std::env::set_var("BT_TZ_OFFSET_SECS", "0");
        let d = std::env::temp_dir().join(format!("bt_hwt_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d); std::fs::create_dir_all(&d).unwrap();
        let f = d.join("OpenHardwareMonitorLog-2026-12-12.csv");
        let mut text = format!("{IDS}\r\n{NAMES_}\r\n");
        for i in 0..90 { text.push_str(&row(&format!("12/12/2026 10:{:02}:{:02}", i / 60, i % 60), 20.0, 4.0)); text.push_str("\r\n"); }
        std::fs::write(&f, &text).unwrap();
        let now = crate::timeutil::local_to_unix(2026, 12, 12, 10, 1, 35).unwrap();
        let mut t = Tail::default();
        let (lat, recs) = t.poll(&d, now);
        let lat = lat.expect("fresh latest");
        assert_eq!(lat.v[0], 20.0);
        assert_eq!(recs.len(), 1, "minute 10:00 complete");
        use std::io::Write;
        let mut fh = std::fs::OpenOptions::new().append(true).open(&f).unwrap();
        for i in 90..125 { write!(fh, "{}\r\n", row(&format!("12/12/2026 10:{:02}:{:02}", i / 60, i % 60), 30.0, 4.0)).unwrap(); }
        let (lat2, recs2) = t.poll(&d, now + 40);
        assert_eq!(lat2.unwrap().v[0], 30.0);
        assert_eq!(recs2.len(), 1, "minute 10:01 complete");
        // stale: nothing new for minutes
        let (lat3, _) = t.poll(&d, now + 400);
        assert!(lat3.is_none());
        let _ = std::fs::remove_dir_all(&d);
    }
}

#[cfg(test)]
mod real_sample {
    /// `BT_OHM_SAMPLE=<path to a real OHM csv> cargo test hw::real_sample -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn parse_real_file() {
        let p = std::path::PathBuf::from(std::env::var("BT_OHM_SAMPLE").unwrap());
        let d = super::file_date(&p.to_string_lossy()).unwrap();
        let mut ps = super::Parser::new(d, super::F_OHM);
        ps.feed(&std::fs::read(&p).unwrap());
        let r = ps.finish();
        println!("rows {} bad {} minutes {}", ps.rows, ps.bad, r.len());
        for x in r.iter().step_by(r.len().max(1) / 4 + 1) { println!("{} {:?}", x.ts, x.v); }
    }
}
