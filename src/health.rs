//! v2.5 BATTERY HEALTH — persistence, statistics, analysis, Windows battery-report import, passive diagnostics.
//!
//! Honesty rules (they are visible in every output this module produces):
//!   * reported  — a number the battery's fuel gauge / driver hands us (design & full-charge capacity, cycles,
//!                 voltage, rate).  We read it; we did not compute it.  The gauge's full-charge figure is itself the
//!                 gauge's own learned estimate, which is why it can jump after a recalibration.
//!   * derived   — plain arithmetic on reported numbers (health % = full ÷ design).
//!   * estimated — a statistic computed by this app from many observations (degradation rate, capacity from energy
//!                 counting, internal resistance, standby drain).  Always shipped with n / range / confidence.
//!   * predicted — an extrapolation into the future (threshold dates).  Always shipped with an approximate 95 % range
//!                 and a reliability grade, never as a single date alone.
//!
//! Storage: one append-only `logs/battery_health.jsonl` (a few hundred bytes per day).  It is compacted in place once it
//! passes MAX_BYTES, so it cannot grow without bound.  Nothing here stresses the battery: every diagnostic only
//! *observes* what the laptop is doing anyway.

use crate::status::BattDetail;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

pub const FILE: &str = "battery_health.jsonl";
pub const REPORT_JS: &str = "health.js";
pub const REQUEST: &str = "health_test.req";
const MAX_BYTES: u64 = 3 * 1024 * 1024;
const DAY: f64 = 86_400.0;
const YEAR_DAYS: f64 = 365.25;

/// The diagnostics a user can start (dashboard, tray menu, CLI).  None of them loads the battery.
pub const TESTS: &[(&str, &str)] = &[
    ("snapshot", "Quick check: read the battery now and refresh the analysis"),
    ("import", "Import the Windows battery report (capacity history kept by Windows)"),
    ("capacity", "Capacity check: measure the energy of your next normal discharge (≥ 15 %)"),
    ("resistance", "Internal-resistance check: 10 min of 2-second samples while on battery"),
    ("cancel", "Cancel a running capacity / resistance check"),
];
pub fn valid_test(name: &str) -> bool { TESTS.iter().any(|(n, _)| *n == name) }

// ═══════════════════════════════ records ═══════════════════════════════

#[derive(Clone, Debug, PartialEq)]
pub enum Rec {
    /// reported by the battery driver
    Snap { ts: u32, full: u32, design: u32, cyc: Option<u32>, mv: Option<u32> },
    /// one History entry of the Windows battery report (period ts..te)
    Win { ts: u32, te: u32, full: u32, design: u32, cyc: Option<u32>, changed: bool },
    /// a continuous discharge (dis=true) or charge session; e = integrated energy (mWh) from the gauge's rate
    Sess { ts: u32, te: u32, dis: bool, p0: f32, p1: f32, c0: Option<u32>, c1: Option<u32>, full: Option<u32>, design: Option<u32>, e: f32, mw: f32, gap: u32 },
    /// the laptop was asleep / off / not observed between ts and te, on battery at both ends
    Rest { ts: u32, te: u32, p0: f32, p1: f32 },
    /// internal-resistance estimate (milliohm) from n load steps
    Ir { ts: u32, mohm: f32, iqr: f32, n: u32, active: bool },
    /// a diagnostic result
    Test { ts: u32, name: String, ok: bool, summary: String, data: Value },
}

fn u(v: &Value, k: &str) -> Option<u32> { v.get(k)?.as_u64().filter(|x| *x <= u32::MAX as u64).map(|x| x as u32) }
fn fl(v: &Value, k: &str) -> Option<f32> { v.get(k)?.as_f64().filter(|x| x.is_finite()).map(|x| x as f32) }
fn r1(x: f64) -> f64 { (x * 10.0).round() / 10.0 }
fn r2(x: f64) -> f64 { (x * 100.0).round() / 100.0 }

impl Rec {
    pub fn ts(&self) -> u32 {
        match self { Rec::Snap { ts, .. } | Rec::Win { ts, .. } | Rec::Sess { ts, .. } | Rec::Rest { ts, .. } | Rec::Ir { ts, .. } | Rec::Test { ts, .. } => *ts }
    }
    pub fn to_json(&self) -> String {
        let v = match self {
            Rec::Snap { ts, full, design, cyc, mv } => json!({"t":"snap","ts":ts,"full":full,"design":design,"cyc":cyc,"mv":mv}),
            Rec::Win { ts, te, full, design, cyc, changed } => json!({"t":"win","ts":ts,"te":te,"full":full,"design":design,"cyc":cyc,"chg":changed}),
            Rec::Sess { ts, te, dis, p0, p1, c0, c1, full, design, e, mw, gap } =>
                json!({"t":"sess","ts":ts,"te":te,"dis":dis,"p0":r1(*p0 as f64),"p1":r1(*p1 as f64),"c0":c0,"c1":c1,"full":full,"design":design,"e":r1(*e as f64),"mw":r1(*mw as f64),"gap":gap}),
            Rec::Rest { ts, te, p0, p1 } => json!({"t":"rest","ts":ts,"te":te,"p0":r1(*p0 as f64),"p1":r1(*p1 as f64)}),
            Rec::Ir { ts, mohm, iqr, n, active } => json!({"t":"ir","ts":ts,"mohm":r1(*mohm as f64),"iqr":r1(*iqr as f64),"n":n,"act":active}),
            Rec::Test { ts, name, ok, summary, data } => json!({"t":"test","ts":ts,"name":name,"ok":ok,"sum":summary,"data":data}),
        };
        v.to_string()
    }
    /// Tolerant parser: anything malformed or physically impossible yields None (counted as a bad line).
    pub fn parse(line: &str) -> Option<Rec> {
        let v: Value = serde_json::from_str(line.trim()).ok()?;
        let ts = u(&v, "ts").filter(|t| *t > 946_684_800)?; // after 2000-01-01
        let cap_ok = |x: u32| x > 0 && x < 2_000_000;
        Some(match v.get("t")?.as_str()? {
            "snap" => Rec::Snap { ts, full: u(&v, "full").filter(|x| cap_ok(*x))?, design: u(&v, "design").filter(|x| cap_ok(*x))?, cyc: u(&v, "cyc"), mv: u(&v, "mv") },
            "win" => {
                let te = u(&v, "te").filter(|t| *t >= ts)?;
                Rec::Win { ts, te, full: u(&v, "full").filter(|x| cap_ok(*x))?, design: u(&v, "design").filter(|x| cap_ok(*x))?, cyc: u(&v, "cyc"), changed: v.get("chg").and_then(|x| x.as_bool()).unwrap_or(false) }
            }
            "sess" => Rec::Sess {
                ts, te: u(&v, "te").filter(|t| *t >= ts)?, dis: v.get("dis")?.as_bool()?,
                p0: fl(&v, "p0").filter(|p| (0.0..=100.0).contains(p))?, p1: fl(&v, "p1").filter(|p| (0.0..=100.0).contains(p))?,
                c0: u(&v, "c0"), c1: u(&v, "c1"), full: u(&v, "full"), design: u(&v, "design"),
                e: fl(&v, "e").filter(|e| *e >= 0.0)?, mw: fl(&v, "mw").unwrap_or(0.0), gap: u(&v, "gap").unwrap_or(0),
            },
            "rest" => Rec::Rest { ts, te: u(&v, "te").filter(|t| *t > ts)?, p0: fl(&v, "p0")?, p1: fl(&v, "p1")? },
            "ir" => Rec::Ir { ts, mohm: fl(&v, "mohm").filter(|r| *r > 0.0 && *r < 5000.0)?, iqr: fl(&v, "iqr").unwrap_or(0.0), n: u(&v, "n").unwrap_or(0), active: v.get("act").and_then(|x| x.as_bool()).unwrap_or(false) },
            "test" => Rec::Test {
                ts, name: v.get("name")?.as_str()?.chars().take(32).collect(), ok: v.get("ok").and_then(|x| x.as_bool()).unwrap_or(false),
                summary: v.get("sum").and_then(|x| x.as_str()).unwrap_or("").chars().take(400).collect(), data: v.get("data").cloned().unwrap_or(Value::Null),
            },
            _ => return None,
        })
    }
}

// ═══════════════════════════════ store ═══════════════════════════════

pub struct Db {
    pub recs: Vec<Rec>,
    /// lines that could not be parsed at load (corruption indicator for the data-quality score)
    pub bad_lines: u32,
    /// bumps on every change; the dashboard refetches health.js when it changes
    pub version: u64,
    path: PathBuf,
    bytes: u64,
    /// the file ends mid-line (crash during a write): the next append starts with a newline
    torn: bool,
}

impl Db {
    pub fn path(log_dir: &Path) -> PathBuf { log_dir.join(FILE) }
    pub fn empty(path: PathBuf) -> Db { Db { recs: vec![], bad_lines: 0, version: 0, path, bytes: 0, torn: false } }
    pub fn load(log_dir: &Path) -> Db {
        let path = Db::path(log_dir);
        let mut db = Db::empty(path.clone());
        let Ok(bytes) = std::fs::read(&path) else { return db };
        db.bytes = bytes.len() as u64;
        db.torn = bytes.last().map_or(false, |b| *b != b'\n');
        for line in String::from_utf8_lossy(&bytes).lines() {
            if line.trim().is_empty() { continue; }
            match Rec::parse(line) { Some(r) => db.recs.push(r), None => db.bad_lines += 1 }
        }
        db.recs.sort_by_key(|r| r.ts());
        db.version = 1;
        db
    }
    /// Append records (Windows-report duplicates are dropped).  Returns how many were written.
    pub fn append(&mut self, new: Vec<Rec>) -> std::io::Result<usize> {
        use std::io::Write;
        let mut out = String::new();
        if self.torn || (self.bytes > 0 && std::fs::metadata(&self.path).map_or(false, |m| m.len() < self.bytes)) {
            out.push('\n'); // the stored file ends mid-line, or was replaced by a shorter one
        }
        let mut added = 0;
        for r in new {
            if let Rec::Win { ts, te, .. } = &r {
                if self.recs.iter().any(|x| matches!(x, Rec::Win { ts: a, te: b, .. } if a == ts && b == te)) { continue; }
            }
            out.push_str(&r.to_json());
            out.push('\n');
            self.recs.push(r);
            added += 1;
        }
        if added == 0 { return Ok(0); }
        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(&self.path)?;
        f.write_all(out.as_bytes())?;
        self.torn = false;
        self.bytes = f.metadata().map(|m| m.len()).unwrap_or(self.bytes + out.len() as u64);
        if self.recs.windows(2).any(|w| w[0].ts() > w[1].ts()) { self.recs.sort_by_key(|r| r.ts()); }
        self.version += 1;
        if self.bytes > MAX_BYTES { self.compact()?; }
        Ok(added)
    }
    /// Thin old detail so the file stays small: one driver snapshot per day after 60 days, bounded session / rest /
    /// resistance / test lists.  Windows-report history is kept whole (it is already per day or per week).
    pub fn compact(&mut self) -> std::io::Result<()> {
        let newest = self.recs.last().map(|r| r.ts()).unwrap_or(0);
        let mut keep: Vec<Rec> = Vec::with_capacity(self.recs.len());
        let mut last_day = u32::MAX;
        for r in self.recs.iter().rev() {
            if let Rec::Snap { ts, .. } = r {
                if newest.saturating_sub(*ts) > 60 * 86_400 {
                    let d = ts / 86_400;
                    if d == last_day { continue; }
                    last_day = d;
                }
            }
            keep.push(r.clone());
        }
        keep.reverse();
        let limit = |keep: &mut Vec<Rec>, f: &dyn Fn(&Rec) -> bool, max: usize| {
            let n = keep.iter().filter(|r| f(r)).count();
            if n > max { let mut drop = n - max; keep.retain(|r| if drop > 0 && f(r) { drop -= 1; false } else { true }); }
        };
        limit(&mut keep, &|r| matches!(r, Rec::Sess { .. }), 3000);
        limit(&mut keep, &|r| matches!(r, Rec::Rest { .. }), 1000);
        limit(&mut keep, &|r| matches!(r, Rec::Ir { .. }), 1000);
        limit(&mut keep, &|r| matches!(r, Rec::Test { .. }), 300);
        let mut text = String::with_capacity(keep.len() * 120);
        for r in &keep { text.push_str(&r.to_json()); text.push('\n'); }
        let tmp = self.path.with_extension("jsonl.tmp");
        std::fs::write(&tmp, &text)?;
        std::fs::rename(&tmp, &self.path)?;
        self.bytes = text.len() as u64;
        self.recs = keep;
        self.bad_lines = 0;
        self.version += 1;
        Ok(())
    }
}

// ═══════════════════════════════ statistics ═══════════════════════════════

pub mod stats {
    pub fn sort(v: &mut [f64]) { v.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal)); }
    pub fn quantile(sorted: &[f64], q: f64) -> f64 {
        if sorted.is_empty() { return f64::NAN; }
        let p = q.clamp(0.0, 1.0) * (sorted.len() - 1) as f64;
        let (i, f) = (p.floor() as usize, p - p.floor());
        if i + 1 < sorted.len() { sorted[i] * (1.0 - f) + sorted[i + 1] * f } else { sorted[i] }
    }
    pub fn median(v: &[f64]) -> f64 { let mut s = v.to_vec(); sort(&mut s); quantile(&s, 0.5) }
    /// Median absolute deviation scaled to σ for normal data.
    pub fn mad(v: &[f64]) -> f64 {
        if v.is_empty() { return f64::NAN; }
        let m = median(v);
        1.4826 * median(&v.iter().map(|x| (x - m).abs()).collect::<Vec<_>>())
    }

    #[derive(Clone, Copy, Debug)]
    pub struct Fit { pub slope: f64, pub intercept: f64, pub lo: f64, pub hi: f64, pub sigma: f64, pub n: usize, pub xc: f64, pub yc: f64 }
    impl Fit { pub fn at(&self, x: f64) -> f64 { self.intercept + self.slope * x } }

    /// Theil–Sen slope with Sen's (1968) distribution-free 95 % confidence interval.  Robust to ~29 % outliers.
    pub fn theil_sen(x: &[f64], y: &[f64]) -> Option<Fit> {
        let n = x.len().min(y.len());
        if n < 3 { return None; }
        let mut s = Vec::with_capacity(n * (n - 1) / 2);
        for i in 0..n { for j in i + 1..n { let dx = x[j] - x[i]; if dx.abs() > 1e-9 { s.push((y[j] - y[i]) / dx); } } }
        if s.len() < 2 { return None; }
        // O(N) selections instead of a full sort of the N = n(n-1)/2 pairwise slopes
        let kth = |v: &mut Vec<f64>, k: usize| -> f64 { let k = k.min(v.len() - 1); *v.select_nth_unstable_by(k, |a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal)).1 };
        let len = s.len();
        let slope = if len % 2 == 1 { kth(&mut s, len / 2) } else { (kth(&mut s, len / 2 - 1) + kth(&mut s, len / 2)) / 2.0 };
        let nf = n as f64;
        let var_s = nf * (nf - 1.0) * (2.0 * nf + 5.0) / 18.0;
        let c = 1.96 * var_s.sqrt();
        let big_n = s.len() as f64;
        let m1 = ((big_n - c) / 2.0).floor().max(0.0) as usize;
        let m2 = ((big_n + c) / 2.0).ceil().min(big_n - 1.0) as usize;
        let intercept = median(&(0..n).map(|i| y[i] - slope * x[i]).collect::<Vec<_>>());
        let res: Vec<f64> = (0..n).map(|i| y[i] - intercept - slope * x[i]).collect();
        let mut sigma = mad(&res);
        if !(sigma > 1e-6) { // MAD collapses on quantised data; fall back to the RMS of the residuals
            sigma = (res.iter().map(|r| r * r).sum::<f64>() / nf).sqrt();
        }
        let xc = median(x);
        let (lo, hi) = (kth(&mut s, m1), kth(&mut s, m2));
        Some(Fit { slope, intercept, lo, hi, sigma, n, xc, yc: intercept + slope * xc })
    }

    /// Bin a long series to at most `max` points (median of consecutive points per bin) so the O(n²) Theil–Sen stays
    /// cheap on years of daily data; fewer points also widens the confidence interval honestly rather than narrowing it.
    pub fn thin(x: &[f64], y: &[f64], max: usize) -> (Vec<f64>, Vec<f64>) {
        if x.len() <= max { return (x.to_vec(), y.to_vec()); }
        let k = x.len().div_ceil(max);
        x.chunks(k).zip(y.chunks(k)).map(|(a, b)| (median(a), median(b))).unzip()
    }

    /// Ordinary least squares: (intercept, slope, sse).
    pub fn ols(x: &[f64], y: &[f64]) -> Option<(f64, f64, f64)> {
        let n = x.len().min(y.len());
        if n < 2 { return None; }
        let nf = n as f64;
        let (mx, my) = (x.iter().sum::<f64>() / nf, y.iter().sum::<f64>() / nf);
        let sxx: f64 = x.iter().map(|v| (v - mx).powi(2)).sum();
        if sxx < 1e-12 { return None; }
        let sxy: f64 = (0..n).map(|i| (x[i] - mx) * (y[i] - my)).sum();
        let b = sxy / sxx;
        let a = my - b * mx;
        let sse = (0..n).map(|i| (y[i] - a - b * x[i]).powi(2)).sum();
        Some((a, b, sse))
    }

    #[derive(Clone, Copy, Debug)]
    pub struct Break { pub idx: usize, pub x: f64, pub s1: f64, pub s2: f64, pub dbic: f64 }
    /// Best single breakpoint (two independent OLS lines).  dbic = BIC(one line) − BIC(two lines); > 6 is strong
    /// evidence for a change of slope (Kass & Raftery).  Segments have at least `min_seg` points.
    pub fn breakpoint(x: &[f64], y: &[f64], min_seg: usize) -> Option<Break> {
        let n = x.len();
        if n < 2 * min_seg.max(3) { return None; }
        let (_, _, sse1) = ols(x, y)?;
        let nf = n as f64;
        let bic = |sse: f64, k: f64| nf * (sse.max(1e-9) / nf).ln() + k * nf.ln();
        let mut best: Option<Break> = None;
        let mut best_sse = f64::INFINITY;
        for k in min_seg..=n - min_seg {
            let (Some((_, b1, e1)), Some((_, b2, e2))) = (ols(&x[..k], &y[..k]), ols(&x[k..], &y[k..])) else { continue };
            if e1 + e2 < best_sse { best_sse = e1 + e2; best = Some(Break { idx: k, x: x[k], s1: b1, s2: b2, dbic: 0.0 }); }
        }
        let mut b = best?;
        b.dbic = bic(sse1, 2.0) - bic(best_sse, 5.0);
        Some(b)
    }

    /// Hampel filter: true where |y − rolling median| > k · rolling MAD (and > `floor` absolute).
    pub fn hampel(y: &[f64], half: usize, k: f64, floor: f64) -> Vec<bool> {
        (0..y.len()).map(|i| {
            let (a, b) = (i.saturating_sub(half), (i + half + 1).min(y.len()));
            if b - a < 5 { return false; }
            let w = &y[a..b];
            let m = median(w);
            let d = (y[i] - m).abs();
            d > floor && d > k * mad(w).max(0.15)
        }).collect()
    }
}

// ═══════════════════════════════ Windows battery report ═══════════════════════════════

pub struct WinReport { pub history: Vec<Rec>, pub battery: Value, pub scan_ts: Option<u32> }

/// "2024-03-05T10:20:30", optional fraction and 'Z' / offset (ignored: Windows writes UTC in StartDate and local time
/// in LocalStartDate; we read the UTC ones first).
pub fn parse_iso(s: &str) -> Option<u32> {
    let s = s.trim();
    let b = s.as_bytes();
    if b.len() < 10 || b[4] != b'-' || b[7] != b'-' { return None; }
    let num = |a: usize, z: usize| s.get(a..z)?.parse::<u32>().ok();
    let (y, mo, d) = (num(0, 4)? as i32, num(5, 7)?, num(8, 10)?);
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) { return None; }
    let (mut h, mut mi, mut se) = (0, 0, 0);
    if b.len() >= 19 && (b[10] == b'T' || b[10] == b' ') { h = num(11, 13)?; mi = num(14, 16)?; se = num(17, 19)?; }
    let t = crate::timeutil::days_from_civil(y, mo, d) * 86_400 + (h * 3600 + mi * 60 + se) as i64;
    (0..=u32::MAX as i64).contains(&t).then_some(t as u32)
}

/// Each `<tag …>…</tag>` or `<tag …/>` element (opening tag + body).  Matches the exact tag name only
/// (`<Battery` does not match `<Batteries>`).
fn elements<'a>(xml: &'a str, tag: &str) -> Vec<&'a str> {
    let mut out = vec![];
    let open = format!("<{tag}");
    let close = format!("</{tag}>");
    let mut pos = 0;
    while let Some(i) = xml[pos..].find(&open) {
        let s = pos + i;
        let after = xml[s + open.len()..].chars().next();
        if !matches!(after, Some(' ' | '>' | '/' | '\t' | '\r' | '\n')) { pos = s + open.len(); continue; }
        let Some(gt) = xml[s..].find('>') else { break };
        let end = if xml[s..s + gt].ends_with('/') { s + gt + 1 } else { match xml[s..].find(&close) { Some(c) => s + c + close.len(), None => s + gt + 1 } };
        out.push(&xml[s..end]);
        pos = end;
    }
    out
}

/// A field as an attribute of the opening tag (`Name="v"`) or as a child element (`<Name>v</Name>`).
fn field(el: &str, name: &str) -> Option<String> {
    let head_end = el.find('>').unwrap_or(el.len());
    let head = &el[..head_end];
    let pat = format!(" {name}=\"");
    if let Some(i) = head.find(&pat) {
        let rest = &head[i + pat.len()..];
        return rest.find('"').map(|j| rest[..j].trim().to_string());
    }
    let (o, c) = (format!("<{name}>"), format!("</{name}>"));
    let i = el.find(&o)? + o.len();
    let j = el[i..].find(&c)?;
    Some(el[i..i + j].trim().to_string())
}

pub fn parse_windows_report(xml: &str) -> Result<WinReport, String> {
    if !xml.contains("BatteryReport") && !xml.contains("HistoryEntry") { return Err("this is not a Windows battery report (powercfg /batteryreport /xml)".into()); }
    let num = |el: &str, k: &str| field(el, k).and_then(|v| v.parse::<f64>().ok()).filter(|v| v.is_finite() && *v >= 0.0).map(|v| v as u32);
    let mut history = vec![];
    for el in elements(xml, "HistoryEntry") {
        let ts = field(el, "StartDate").or_else(|| field(el, "LocalStartDate")).and_then(|v| parse_iso(&v));
        let te = field(el, "EndDate").or_else(|| field(el, "LocalEndDate")).and_then(|v| parse_iso(&v));
        let (Some(ts), Some(full), Some(design)) = (ts, num(el, "FullChargeCapacity"), num(el, "DesignCapacity")) else { continue };
        if full == 0 || design == 0 { continue; }
        let changed = matches!(field(el, "BatteryChanged").as_deref().map(|s| s.to_ascii_lowercase()), Some(ref s) if s == "1" || s == "true");
        history.push(Rec::Win { ts, te: te.unwrap_or(ts).max(ts), full, design, cyc: num(el, "CycleCount").filter(|c| *c > 0), changed });
    }
    let battery = elements(xml, "Battery").first().map(|el| json!({
        "id": field(el, "Id"), "manufacturer": field(el, "Manufacturer"), "chemistry": field(el, "Chemistry"),
        "design_mwh": num(el, "DesignCapacity"), "full_mwh": num(el, "FullChargeCapacity"), "cycles": num(el, "CycleCount").filter(|c| *c > 0),
        "manufacture_date": field(el, "ManufactureDate").filter(|s| !s.is_empty()),
    })).unwrap_or(Value::Null);
    let scan_ts = elements(xml, "ReportInformation").first().and_then(|el| field(el, "ScanTime")).and_then(|v| parse_iso(&v));
    if history.is_empty() && battery.is_null() { return Err("the report contains no battery history".into()); }
    Ok(WinReport { history, battery, scan_ts })
}

// ═══════════════════════════════ passive tracker (engine side, no I/O) ═══════════════════════════════

#[derive(Clone, Copy, Debug, Default)]
pub struct Sample { pub ts: u32, pub pct: f32, pub ac: bool, pub charging: bool, pub d: BattDetail }

#[derive(Clone, Debug)]
struct Acc { dis: bool, ts: u32, te: u32, p0: f32, p1: f32, c0: Option<u32>, c1: Option<u32>, full: Option<u32>, design: Option<u32>, e: f64, active: f64, gap: u32 }

/// Turns the engine's per-cycle battery readings into health records.  Pure: the engine sends the returned records to
/// the disk thread.
#[derive(Default)]
pub struct Tracker {
    last_snap: Option<(u32, u32, u32, Option<u32>)>,
    prev: Option<Sample>,
    acc: Option<Acc>,
    ir: Vec<f64>,
    ir_day: u32,
    /// unix time a capacity check was started (armed until the next qualifying discharge or 14 days)
    pub capacity_armed: Option<u32>,
}

pub const MIN_SESSION_DROP: f32 = 5.0;
pub const CAPACITY_MIN_DROP: f32 = 15.0;

impl Tracker {
    pub fn force_snapshot(&mut self) { self.last_snap = None; }
    /// Progress of the current session (for the live view / a running capacity check): (discharging, Δ%, mWh, secs).
    pub fn session(&self) -> Option<(bool, f32, f32, u32)> {
        self.acc.as_ref().map(|a| (a.dis, (a.p0 - a.p1).abs(), a.e as f32, a.te.saturating_sub(a.ts)))
    }
    pub fn feed(&mut self, s: Sample, poll_secs: u32) -> Vec<Rec> {
        let mut out = vec![];
        let d = s.d;
        // ── snapshot of the gauge's own numbers
        if let (Some(full), Some(design)) = (d.full_mwh.filter(|x| *x > 0), d.design_mwh.filter(|x| *x > 0)) {
            let cyc = d.cycles.filter(|c| *c > 0);
            let due = match self.last_snap {
                None => true,
                Some((t, f, de, c)) => s.ts.saturating_sub(t) >= 86_400 || ((f, de, c) != (full, design, cyc) && s.ts.saturating_sub(t) >= 600),
            };
            if due { self.last_snap = Some((s.ts, full, design, cyc)); out.push(Rec::Snap { ts: s.ts, full, design, cyc, mv: d.voltage_mv }); }
        }
        let mode = if !s.ac { Some(true) } else if s.charging { Some(false) } else { None };
        let max_step = (poll_secs.max(5) * 3).max(600);
        if let Some(p) = self.prev {
            let dt = s.ts.saturating_sub(p.ts);
            // ── rest: unobserved stretch, on battery at both ends, charge did not rise
            if dt > 1200 && !p.ac && !s.ac && s.pct <= p.pct {
                out.push(Rec::Rest { ts: p.ts, te: s.ts, p0: p.pct, p1: s.pct });
            }
            // ── passive internal resistance from natural load steps between consecutive samples
            if dt > 0 && dt as f64 <= poll_secs.max(5) as f64 * 1.6 && !p.ac && !s.ac {
                if let (Some(i1), Some(i2), Some(v1), Some(v2)) = (p.d.rate_mah(), d.rate_mah(), p.d.voltage_mv, d.voltage_mv) {
                    let di = (i2 - i1) as f64;
                    if di.abs() >= 300.0 { let r = (v2 as f64 - v1 as f64) / di * 1000.0; if (10.0..2000.0).contains(&r) { self.ir.push(r); } }
                }
            }
            // ── sessions
            let cont = self.acc.as_ref().map_or(false, |a| Some(a.dis) == mode && dt <= 1800);
            if cont {
                let a = self.acc.as_mut().unwrap();
                if dt <= max_step {
                    if let (Some(r1), Some(r2)) = (p.d.rate_mw, d.rate_mw) { a.e += (r1.unsigned_abs() as f64 + r2.unsigned_abs() as f64) / 2.0 * dt as f64 / 3600.0; a.active += dt as f64; }
                    else { a.gap += dt; }
                } else { a.gap += dt; }
                a.te = s.ts; a.p1 = s.pct; a.c1 = d.cap_mwh;
            } else if let Some(r) = self.finish() { out.push(r); }
        }
        if self.acc.is_none() {
            if let Some(dis) = mode { self.acc = Some(Acc { dis, ts: s.ts, te: s.ts, p0: s.pct, p1: s.pct, c0: d.cap_mwh, c1: d.cap_mwh, full: d.full_mwh, design: d.design_mwh, e: 0.0, active: 0.0, gap: 0 }); }
        }
        // ── daily resistance summary
        let day = s.ts / 86_400;
        if day != self.ir_day {
            if self.ir.len() >= 5 { let (m, iqr) = med_iqr(&self.ir); out.push(Rec::Ir { ts: s.ts, mohm: m as f32, iqr: iqr as f32, n: self.ir.len() as u32, active: false }); }
            self.ir.clear();
            self.ir_day = day;
        }
        // ── a capacity check completes on the first qualifying discharge
        if let Some(t0) = self.capacity_armed {
            for r in out.clone() {
                if let Rec::Sess { dis: true, p0, p1, e, gap, ts, te, design, .. } = r {
                    if ts >= t0 && p0 - p1 >= CAPACITY_MIN_DROP && (gap as f32) < 0.2 * (te - ts) as f32 {
                        let est = e as f64 * 100.0 / (p0 - p1) as f64;
                        let hp = design.map(|d| est / d as f64 * 100.0);
                        let unc = 100.0 / (p0 - p1) as f64 * 100.0 / 100.0; // ±1 % quantisation at each end, in % of the estimate
                        out.push(Rec::Test { ts: s.ts, name: "capacity".into(), ok: true,
                            summary: format!("Estimated usable capacity {:.0} mWh{} from a {:.0} % discharge (±{:.0} %)", est, hp.map(|h| format!(" ≈ {h:.0} % of design")).unwrap_or_default(), p0 - p1, unc * 1.5),
                            data: json!({"kind":"estimated","cap_mwh":est.round(),"health_pct":hp.map(r1),"drop_pct":r1((p0-p1) as f64),"energy_mwh":r1(e as f64),"uncertainty_pct":r1(unc*1.5)}) });
                        self.capacity_armed = None;
                    }
                }
            }
            if self.capacity_armed.map_or(false, |t| s.ts.saturating_sub(t) > 14 * 86_400) {
                self.capacity_armed = None;
                out.push(Rec::Test { ts: s.ts, name: "capacity".into(), ok: false, summary: "No discharge of 15 % or more happened within 14 days; the check expired.".into(), data: Value::Null });
            }
        }
        self.prev = Some(s);
        out
    }
    fn finish(&mut self) -> Option<Rec> {
        let a = self.acc.take()?;
        let drop = (a.p0 - a.p1).abs();
        if drop < MIN_SESSION_DROP || a.te.saturating_sub(a.ts) < min_session_secs() { return None; }
        let mw = if a.active > 0.0 { a.e * 3600.0 / a.active } else { 0.0 };
        Some(Rec::Sess { ts: a.ts, te: a.te, dis: a.dis, p0: a.p0, p1: a.p1, c0: a.c0, c1: a.c1, full: a.full, design: a.design, e: a.e as f32, mw: mw as f32, gap: a.gap })
    }
}

/// Shortest session worth recording (10 min).  TEST HOOK (debug builds only): BT_TEST_HEALTH_MIN_SESSION=<secs>.
fn min_session_secs() -> u32 {
    #[cfg(debug_assertions)]
    if let Some(v) = std::env::var("BT_TEST_HEALTH_MIN_SESSION").ok().and_then(|v| v.parse().ok()) { return v; }
    600
}
/// Length of the active resistance check.  TEST HOOK (debug builds only): BT_TEST_IR_SECS=<secs>.
pub fn ir_test_secs() -> u32 {
    #[cfg(debug_assertions)]
    if let Some(v) = std::env::var("BT_TEST_IR_SECS").ok().and_then(|v| v.parse().ok()) { return v; }
    IR_TEST_SECS
}

pub fn med_iqr(v: &[f64]) -> (f64, f64) {
    let mut s = v.to_vec();
    stats::sort(&mut s);
    (stats::quantile(&s, 0.5), stats::quantile(&s, 0.75) - stats::quantile(&s, 0.25))
}

/// Active resistance check: samples (unix s, mV, signed mA) taken every ~2 s.  R = ΔV/ΔI over consecutive samples with a
/// load step ≥ 300 mA.  Returns (median mΩ, IQR, n pairs).
pub fn ir_from_samples(s: &[(f64, u32, i32)]) -> Option<(f64, f64, usize)> {
    let mut r = vec![];
    for w in s.windows(2) {
        let (dt, di) = (w[1].0 - w[0].0, (w[1].2 - w[0].2) as f64);
        if dt <= 0.0 || dt > 6.0 || di.abs() < 300.0 { continue; }
        let x = (w[1].1 as f64 - w[0].1 as f64) / di * 1000.0;
        if (10.0..2000.0).contains(&x) { r.push(x); }
    }
    if r.len() < 3 { return None; }
    let (m, iqr) = med_iqr(&r);
    Some((m, iqr, r.len()))
}

// ═══════════════════════════════ analysis ═══════════════════════════════

/// One day of health observations.
#[derive(Clone, Copy, Debug)]
pub struct Point { pub day: f64, pub pct: f64, pub src: u8, pub design: u32, pub full: u32, pub cover: f64, pub pack: u8 }

/// Thresholds used for the readiness verdict and projections (percent of design capacity).  80 % is the common
/// "end of first life" definition used by laptop makers and IEEE 1625-style warranties; below 60 % runtime loss is
/// usually what forces a replacement.
pub const THRESHOLDS: [f64; 3] = [80.0, 70.0, 60.0];

fn day_of(ts: u32) -> f64 { (ts as f64 / DAY).floor() }
fn date(ts_day: f64) -> String {
    let (y, m, d) = crate::timeutil::civil_from_days(ts_day.floor() as i64);
    format!("{y:04}-{m:02}-{d:02}")
}

/// Daily health series (driver snapshots preferred over Windows-report entries on the same day) for the *current*
/// battery (data before the last battery change / design-capacity change is excluded), plus battery-change days.
pub fn daily_series(recs: &[Rec]) -> (Vec<Point>, Vec<f64>) {
    let (all, changes) = daily_series_all(recs);
    let cur = all.last().map(|p| p.pack).unwrap_or(0);
    (all.into_iter().filter(|p| p.pack == cur).collect(), changes)
}

/// Every day of every battery pack (v2.6: earlier packs are kept for display; `pack` counts battery changes).
/// A change is the first entry Windows flags as "battery changed" (rising edge), or a design-capacity change.
pub fn daily_series_all(recs: &[Rec]) -> (Vec<Point>, Vec<f64>) {
    use std::collections::BTreeMap;
    let mut days: BTreeMap<(u8, i64), (Vec<(f64, u32, u32)>, Vec<(f64, u32, u32)>)> = BTreeMap::new();
    let mut pack = 0u8;
    let mut prev_changed = false;
    let mut changes = vec![];
    let mut last_design: Option<u32> = None;
    let mut obs: Vec<(u32, u32, u32, u8, bool)> = vec![];
    let mut cover: std::collections::BTreeMap<i64, f64> = BTreeMap::new();
    for r in recs {
        match r {
            Rec::Snap { ts, full, design, .. } => obs.push((*ts, *full, *design, 0, false)),
            Rec::Win { ts, te, full, design, changed, .. } => {
                obs.push((ts + (te - ts) / 2, *full, *design, 1, *changed));
                let c = cover.entry(day_of(ts + (te - ts) / 2) as i64).or_insert(1.0);
                *c = c.max(((te - ts) as f64 / DAY).clamp(1.0, 31.0));
            }
            _ => {}
        }
    }
    obs.sort_by_key(|o| o.0);
    for (ts, full, design, src, changed) in obs {
        let design_changed = last_design.map_or(false, |d| (d as f64 - design as f64).abs() / d as f64 > 0.02);
        let rising = changed && !prev_changed;
        if src == 1 { prev_changed = changed; }
        if (rising || design_changed) && last_design.is_some() { changes.push(day_of(ts)); pack = pack.saturating_add(1); }
        last_design = Some(design);
        let e = days.entry((pack, day_of(ts) as i64)).or_default();
        let h = full as f64 / design as f64 * 100.0;
        if src == 0 { e.0.push((h, full, design)) } else { e.1.push((h, full, design)) }
    }
    let pts = days.into_iter().filter_map(|((pk, d), (drv, win))| {
        let (v, src) = if !drv.is_empty() { (drv, 0) } else if !win.is_empty() { (win, 1) } else { return None };
        let m = stats::median(&v.iter().map(|x| x.0).collect::<Vec<_>>());
        let last = v.last().unwrap();
        Some(Point { day: d as f64, pct: m, src, design: last.2, full: last.1, cover: if src == 0 { 1.0 } else { cover.get(&d).copied().unwrap_or(1.0) }, pack: pk })
    }).collect();
    (pts, changes)
}

fn level(c: f64) -> &'static str { if c >= 0.75 { "high" } else if c >= 0.45 { "medium" } else if c > 0.0 { "low" } else { "insufficient" } }

/// Full analysis.  `now` = unix seconds; `current` = the latest driver reading if the caller has one.
pub fn analyse(db: &Db, now: u32, current: Option<&BattDetail>) -> Value {
    let recs = &db.recs;
    let today = day_of(now);
    // every pack once; the trend uses the current pack only
    let (every, changes) = daily_series_all(recs);
    let cur_pack0 = every.last().map(|p| p.pack).unwrap_or(0);
    let all_pts: Vec<Point> = every.iter().filter(|p| p.pack == cur_pack0).cloned().collect();
    let mut notes: Vec<String> = vec![];

    // ── reported / derived "now"
    let latest_snap = recs.iter().rev().find_map(|r| if let Rec::Snap { ts, full, design, cyc, mv } = r { Some((*ts, *full, *design, *cyc, *mv)) } else { None });
    let (now_full, now_design, now_cyc, now_mv, now_ts) = match current.and_then(|d| Some((d.full_mwh.filter(|x| *x > 0)?, d.design_mwh.filter(|x| *x > 0)?, d))) {
        Some((f, de, d)) => (Some(f), Some(de), d.cycles.filter(|c| *c > 0), d.voltage_mv, Some(now)),
        None => match latest_snap { Some((t, f, de, c, mv)) => (Some(f), Some(de), c, mv, Some(t)), None => match all_pts.last() { Some(p) => (Some(p.full), Some(p.design), None, None, Some((p.day * DAY) as u32)), None => (None, None, None, None, None) } },
    };
    let health_now = match (now_full, now_design) { (Some(f), Some(d)) => Some(f as f64 / d as f64 * 100.0), _ => None };
    let cyc_hist: Vec<u32> = recs.iter().filter_map(|r| match r { Rec::Snap { cyc, .. } | Rec::Win { cyc, .. } => *cyc, _ => None }).collect();

    // ── clean the series: outliers (Hampel) and steps (gauge recalibrations / sudden drops)
    let ys: Vec<f64> = all_pts.iter().map(|p| p.pct).collect();
    let out_mask = stats::hampel(&ys, 3, 3.5, 1.0);
    let mut anomalies: Vec<Value> = vec![];
    let mut events: Vec<Value> = vec![];
    for (i, p) in all_pts.iter().enumerate() {
        if out_mask[i] { anomalies.push(json!({"day":date(p.day),"ts":(p.day*DAY) as u64,"kind":"outlier","detail":format!("{:.1} % is far from the surrounding days (excluded from the trend)", p.pct),"value":r1(p.pct)})); }
    }
    let pts: Vec<Point> = all_pts.iter().enumerate().filter(|(i, _)| !out_mask[*i]).map(|(_, p)| *p).collect();
    let x_all: Vec<f64> = pts.iter().map(|p| p.day).collect();
    let y_all: Vec<f64> = pts.iter().map(|p| p.pct).collect();
    // day-to-day scatter from first differences: unaffected by the trend and by isolated steps
    let noise_all = if y_all.len() >= 6 {
        let d: Vec<f64> = y_all.windows(2).map(|w| w[1] - w[0]).collect();
        let m = stats::mad(&d) / std::f64::consts::SQRT_2;
        if m > 1e-6 { m } else { (d.iter().map(|v| v * v).sum::<f64>() / d.len() as f64).sqrt() / std::f64::consts::SQRT_2 }
    } else { f64::NAN };
    let mut steps = vec![];
    for i in 3..pts.len().saturating_sub(2) {
        if pts[i].day - pts[i - 1].day > 14.0 { continue; }
        let pre = stats::median(&y_all[i - 3..i]);
        let post = stats::median(&y_all[i..(i + 3).min(y_all.len())]);
        let jump = post - pre;
        let thr = (4.0 * if noise_all.is_finite() { noise_all } else { 0.5 }).max(2.0);
        if jump.abs() >= thr && (y_all[i] - y_all[i - 1]).abs() >= thr * 0.6 && steps.last().map_or(true, |&j: &usize| i - j > 3) {
            steps.push(i);
            let kind = if jump > 0.0 { "recalibration" } else { "step_drop" };
            let detail = if jump > 0.0 { format!("+{jump:.1} points overnight: the gauge re-learned its capacity (common after a full charge/discharge); not a real gain") }
                         else { format!("{jump:.1} points in a day: a gauge recalibration or a genuine sudden loss") };
            events.push(json!({"day":date(pts[i].day),"ts":(pts[i].day*DAY) as u64,"kind":kind,"detail":detail,"value":r1(jump)}));
        }
    }
    for d in &changes { events.push(json!({"day":date(*d),"ts":(*d*DAY) as u64,"kind":"battery_changed","detail":"Battery replaced (or its design capacity changed): earlier data is excluded from the analysis"})); }

    // ── data quality
    let n = pts.len();
    let span = if n >= 2 { pts[n - 1].day - pts[0].day } else { 0.0 };
    // share of days in the span that some reading describes (a weekly Windows-report entry covers its week)
    let coverage = if span > 0.0 { (pts.iter().map(|p| p.cover).sum::<f64>() / (span + 1.0)).min(1.0) } else { 0.0 };
    let drv_n = pts.iter().filter(|p| p.src == 0).count();
    let win_n = n - drv_n;
    let mut q_factors = vec![];
    let mut score: f64 = 0.0;
    let mut add = |name: &str, pts_: f64, max: f64, ok: bool, detail: String| { score += pts_.clamp(0.0, max); q_factors.push(json!({"name":name,"ok":ok,"detail":detail,"points":r1(pts_.clamp(0.0,max)),"max":max})); };
    add("Observation days", n as f64 / 60.0 * 25.0, 25.0, n >= 30, format!("{n} days with a capacity reading ({drv_n} from the battery driver, {win_n} from the Windows report)"));
    add("Time span", span / 180.0 * 25.0, 25.0, span >= 90.0, format!("{:.0} days from first to last reading (≥ 90 for a rate, ≥ 180 for projections)", span));
    add("Coverage", coverage * 15.0 * (span / 30.0).min(1.0), 15.0, coverage >= 0.5, format!("{:.0} % of days in the span have data", (coverage * 100.0).min(100.0)));
    let noise_pts = if noise_all.is_finite() { (1.5 - noise_all).max(0.0) / 1.2 * 20.0 } else { 0.0 };
    add("Noise", noise_pts * (n as f64 / 30.0).min(1.0), 20.0, noise_all.is_finite() && noise_all < 1.0, if noise_all.is_finite() { format!("typical day-to-day scatter ±{noise_all:.2} points") } else { "not enough data".into() });
    let step_pen = 15.0 - steps.len() as f64 * 5.0 - (db.bad_lines.min(10) as f64) - (anomalies.len().min(5) as f64);
    add("Consistency", step_pen * (n as f64 / 30.0).min(1.0), 15.0, steps.is_empty() && db.bad_lines == 0, format!("{} gauge jump(s), {} outlier day(s), {} unreadable stored line(s)", steps.len(), anomalies.len(), db.bad_lines));
    let score = score.round().clamp(0.0, 100.0);
    let grade = if score >= 75.0 { "good" } else if score >= 50.0 { "fair" } else if score >= 25.0 { "limited" } else { "insufficient" };
    if now_cyc.is_none() && cyc_hist.is_empty() { notes.push("This battery does not report a cycle count, so cycle-based figures are unavailable.".into()); }
    if let Some(d) = now_design { if d < 4400 { notes.push("The design capacity is small enough that the driver may be reporting mAh instead of mWh; percentages are unaffected.".into()); } }

    // fits use at most 400 points (weekly medians beyond that): same answer within noise, a fraction of the work
    let (x, y) = stats::thin(&x_all, &y_all, 400);
    let n_fit = x.len();
    // ── trend (whole series) and per-window rates
    let per_year = |f: &stats::Fit| (r2(f.slope * YEAR_DAYS), r2(f.lo * YEAR_DAYS), r2(f.hi * YEAR_DAYS));
    let fit_all = if n >= 8 && span >= 14.0 { stats::theil_sen(&x, &y) } else { None };
    let trend = match fit_all {
        Some(f) => {
            let (s, lo, hi) = per_year(&f);
            let conf = ((n as f64 / 60.0).min(1.0) * 0.4 + (span / 180.0).min(1.0) * 0.4 + if (hi - lo).abs() < s.abs().max(0.5) { 0.2 } else { 0.0 }) * if noise_all < 1.5 { 1.0 } else { 0.7 };
            json!({"kind":"estimated","method":"Theil–Sen median slope, Sen 95 % interval","pct_per_year":s,"ci":[lo,hi],"n":n,"span_days":span,"noise":r2(f.sigma),"confidence":level(conf),
                   "significant": hi < 0.0 || lo > 0.0})
        }
        None => json!({"kind":"estimated","confidence":"insufficient","detail":"Needs at least 8 days of readings over 14+ days.","n":n,"span_days":span}),
    };
    let mut rates = vec![];
    for (label, w) in [("30 days", 30.0), ("90 days", 90.0), ("180 days", 180.0), ("1 year", 365.0), ("all data", f64::INFINITY)] {
        let idx: Vec<usize> = (0..n_fit).filter(|&i| today - x[i] <= w).collect();
        let days_in = x_all.iter().filter(|d| today - **d <= w).count();
        let sp = idx.last().zip(idx.first()).map(|(l, f)| x[*l] - x[*f]).unwrap_or(0.0);
        let enough = idx.len() >= 8.min(n_fit) && days_in >= 8 && sp >= (w.min(span.max(1.0)) * 0.5).max(14.0);
        let v = if enough { stats::theil_sen(&idx.iter().map(|&i| x[i]).collect::<Vec<_>>(), &idx.iter().map(|&i| y[i]).collect::<Vec<_>>()) } else { None };
        rates.push(match v {
            Some(f) => { let (s, lo, hi) = per_year(&f); json!({"window":label,"pct_per_year":s,"ci":[lo,hi],"n":days_in,"kind":"estimated"}) }
            None => json!({"window":label,"n":days_in,"kind":"estimated","detail":"not enough data in this window"}),
        });
    }

    // ── onset and acceleration
    let mut onset = Value::Null;
    if n >= 8 {
        let first_max = stats::median(&y[..n_fit.min(5)]);
        let w = 5usize;
        let mut found = None;
        for i in w..n_fit { let m = stats::median(&y[i + 1 - w..=i]); if first_max - m >= 1.5 { found = Some(i + 1 - w); break; } }
        onset = match found {
            Some(i) => json!({"kind":"estimated","day":date(x[i]),"ts":(x[i]*DAY) as u64,"detail":format!("Health first stayed ≥ 1.5 points below its starting level ({:.1} %) around this date", first_max)}),
            None if first_max < 97.0 => json!({"kind":"estimated","day":Value::Null,"detail":format!("Already at {:.1} % when records begin ({}): degradation started before the data.", first_max, date(x[0]))}),
            None => json!({"kind":"estimated","day":Value::Null,"detail":"No sustained decline from the starting level yet."}),
        };
        if let (Some(f), true) = (fit_all, first_max < 97.0) {
            if f.hi < 0.0 && (f.yc < 100.0) {
                let d100 = f.xc + (100.0 - f.yc) / f.slope;
                if d100 > x[0] - 3.0 * 365.0 && d100 < x[0] {
                    onset["back_extrapolated"] = json!({"kind":"predicted","day":date(d100),"detail":"date the current trend line would have been at 100 % (back-extrapolation, very uncertain)"});
                }
            }
        }
    }
    let mut accel = Value::Null;
    let mut recent_from = 0usize;
    if n_fit >= 24 && span >= 60.0 {
        if let Some(b) = stats::breakpoint(&x, &y, (n_fit / 8).max(8)) {
            let (s1, s2) = (b.s1 * YEAR_DAYS, b.s2 * YEAR_DAYS);
            let sig = b.dbic > 6.0;
            let kind = if sig && s2 < s1 - 1.0 && s2 < -1.0 && s2 < s1 * 1.5 { "accelerating" } else if sig && s2 > s1 + 1.0 && s1 < -1.0 { "slowing" } else { "steady" };
            if kind != "steady" { recent_from = b.idx; }
            accel = json!({"kind":"estimated","verdict":kind,"since":date(b.x),"ts":(b.x*DAY) as u64,"before_pct_per_year":r2(s1),"after_pct_per_year":r2(s2),"evidence_dbic":r1(b.dbic),
                "detail": match kind { "accelerating" => format!("Degradation sped up around {}: {:.1} → {:.1} %/year", date(b.x), s1, s2), "slowing" => format!("Degradation slowed around {}: {:.1} → {:.1} %/year", date(b.x), s1, s2), _ => "No significant change in the rate of degradation.".into() }});
            if kind != "steady" { events.push(json!({"day":date(b.x),"ts":(b.x*DAY) as u64,"kind":kind,"detail":accel["detail"].clone()})); }
        }
    }
    // a recalibration step after the breakpoint resets the reference level too
    if let Some(&s) = steps.last() { if n - s >= 12 && pts[n - 1].day - pts[s].day >= 30.0 { let k = x.iter().position(|d| *d >= pts[s].day).unwrap_or(0); recent_from = recent_from.max(k); } }

    // ── projections
    let (xr, yr) = (&x[recent_from..], &y[recent_from..]);
    let span_r = if xr.len() >= 2 { xr[xr.len() - 1] - xr[0] } else { 0.0 };
    let proj = match stats::theil_sen(xr, yr).filter(|_| xr.len() >= 10 && span_r >= 30.0) {
        None => json!({"kind":"predicted","available":false,"reliability":"insufficient","detail":"Needs ≥ 10 days of readings spread over ≥ 30 days (of the current trend segment)."}),
        Some(f) if f.hi >= 0.0 => json!({"kind":"predicted","available":false,"reliability":"low","detail":format!("No measurable decline yet in this data (rate {:.1} %/year, 95 % range {:.1} … {:.1}); a projection would be meaningless.", f.slope*YEAR_DAYS, f.lo*YEAR_DAYS, f.hi*YEAR_DAYS)}),
        Some(f) => {
            let level_now = f.at(today);
            let sig_level = 1.96 * f.sigma / (xr.len() as f64).sqrt();
            let cross = |t: f64, slope: f64, lvl: f64| -> Option<f64> { if slope >= 0.0 { None } else { Some(today + (t - lvl) / slope) } };
            let mut ths = vec![];
            for t in THRESHOLDS {
                if level_now <= t { ths.push(json!({"pct":t,"reached":true})); continue; }
                let mid = cross(t, f.slope, level_now);
                let early = cross(t, f.lo, level_now - sig_level);
                let late = cross(t, f.hi, level_now + sig_level);
                let far = mid.map_or(true, |m| m - today > 3.0 * span_r.max(30.0) + 365.0);
                ths.push(json!({"pct":t,"reached":false,"mid":mid.map(date),"early":early.map(date),"late":late.map(date),"late_open": late.is_none(),
                    "mid_months":mid.map(|m| r1((m-today)/30.44)),"extrapolation_far":far}));
            }
            let horizons: Vec<Value> = [6.0, 12.0, 24.0].iter().map(|&m| {
                let dx = m * 30.44;
                let mid = level_now + f.slope * dx;
                let sp = ((f.hi - f.lo) / 2.0 * dx).abs();
                let pi = (sp * sp + (1.96 * f.sigma).powi(2) / 2.0 + sig_level * sig_level).sqrt();
                json!({"months":m,"mid":r1(mid),"lo":r1(mid-pi),"hi":r1(mid+pi)})
            }).collect();
            let width = (f.hi - f.lo).abs() / f.slope.abs();
            let rel = if xr.len() >= 60 && span_r >= 180.0 && f.sigma < 0.8 && width < 0.6 { "high" } else if xr.len() >= 20 && span_r >= 60.0 && width < 1.5 { "medium" } else { "low" };
            // alternative calendar-ageing model: health = a + c·√t  (capacity fade often follows √time)
            let sq: Vec<f64> = xr.iter().map(|d| (d - x[0] + 1.0).sqrt()).collect();
            let alt = match (stats::ols(&sq, yr), stats::ols(xr, yr)) {
                (Some((a, c, e_sq)), Some((_, _, e_lin))) if c < 0.0 => {
                    let d80 = ((80.0 - a) / c).powi(2) + x[0] - 1.0;
                    json!({"model":"square-root of time","better_fit": e_sq < e_lin * 0.95, "date_80": (level_now > 80.0 && d80 > today && d80 - today < 30.0 * 365.0).then(|| date(d80))})
                }
                _ => Value::Null,
            };
            json!({"kind":"predicted","available":true,"model":"straight line through the recent trend (Theil–Sen)","basis_from":date(xr[0]),"basis_days":r1(span_r),
                   "level_now":r1(level_now),"pct_per_year":r2(f.slope*YEAR_DAYS),"thresholds":ths,"horizons":horizons,"reliability":rel,"alternative":alt,
                   "caveats":["A straight line assumes the next months look like the recent ones (temperature, charge habits, load).","Lithium-ion fade often speeds up late in life; dates past the data span are increasingly uncertain.","The gauge's full-charge figure can jump after a recalibration, which shifts these dates."]})
        }
    };

    // ── estimates from sessions, resistance, standby drain
    let sess_dis: Vec<(u32, f64, f64, Option<u32>, Option<f64>)> = recs.iter().filter_map(|r| match r {
        Rec::Sess { ts, te, dis: true, p0, p1, e, mw, gap, design, c0, c1, .. } if p0 - p1 >= CAPACITY_MIN_DROP && (*gap as f32) < 0.2 * (te - ts) as f32 && *e > 0.0 => {
            let gr = match (c0, c1) { (Some(a), Some(b)) if a > b && a - b > 500 => Some(*e as f64 / (a - b) as f64), _ => None };
            Some((*ts, *e as f64 * 100.0 / (p0 - p1) as f64, *mw as f64, *design, gr))
        }
        _ => None,
    }).collect();
    let cap_est = if sess_dis.len() >= 1 {
        let caps: Vec<f64> = sess_dis.iter().rev().take(20).map(|s| s.1).collect();
        let (m, iqr) = med_iqr(&caps);
        let d = now_design.or(sess_dis.last().and_then(|s| s.3));
        json!({"kind":"estimated","method":"energy counted from the gauge's power readings over ≥ 15 % discharges","cap_mwh":m.round(),"iqr_mwh":iqr.round(),"n":caps.len(),
               "health_pct":d.map(|d| r1(m / d as f64 * 100.0)),"confidence":level((caps.len() as f64/6.0).min(1.0) * if iqr < m*0.08 {1.0} else {0.6}),
               "vs_gauge_pct": now_full.map(|f| r1((m / f as f64 - 1.0) * 100.0))})
    } else { json!({"kind":"estimated","n":0,"detail":"No discharge of ≥ 15 % recorded yet (records start with v2.5)."}) };
    let gauge: Vec<f64> = sess_dis.iter().filter_map(|s| s.4).collect();
    let gauge_v = if gauge.len() >= 2 { let (m, iqr) = med_iqr(&gauge); json!({"kind":"estimated","ratio":r2(m),"iqr":r2(iqr),"n":gauge.len(),
        "detail":format!("Energy counted ÷ drop in the gauge's remaining capacity: {:.2} (1.00 = consistent)", m)}) } else { Value::Null };
    if let Some(g) = gauge_v.get("ratio").and_then(|g| g.as_f64()) {
        if !(0.85..=1.15).contains(&g) { anomalies.push(json!({"kind":"gauge_mismatch","detail":format!("The gauge's remaining-capacity readings and the measured energy disagree by {:.0} %: its percentage may be off until it recalibrates.", (g-1.0)*100.0)})); }
    }
    let typical_mw = { let v: Vec<f64> = sess_dis.iter().rev().take(30).map(|s| s.2).filter(|m| *m > 500.0).collect(); if v.is_empty() { None } else { Some(stats::median(&v)) } };
    let runtime = match (typical_mw, now_full) {
        (Some(mw), Some(f)) => json!({"kind":"estimated","typical_draw_w":r1(mw/1000.0),"full_h":r1(f as f64/mw),"design_h":now_design.map(|d| r1(d as f64/mw)),
            "detail":"Hours from full to empty at your typical on-battery power draw (median of recorded sessions)."}),
        _ => Value::Null,
    };
    let irs: Vec<(u32, f64, bool)> = recs.iter().filter_map(|r| if let Rec::Ir { ts, mohm, active, .. } = r { Some((*ts, *mohm as f64, *active)) } else { None }).collect();
    let ir_v = if !irs.is_empty() {
        let recent: Vec<f64> = irs.iter().filter(|r| now.saturating_sub(r.0) < 90 * 86_400).map(|r| r.1).collect();
        let base = if recent.is_empty() { irs.iter().map(|r| r.1).collect() } else { recent };
        let (m, iqr) = med_iqr(&base);
        let tr = if irs.len() >= 6 && irs.last().unwrap().0 - irs[0].0 > 30 * 86_400 {
            stats::theil_sen(&irs.iter().map(|r| r.0 as f64 / DAY).collect::<Vec<_>>(), &irs.iter().map(|r| r.1).collect::<Vec<_>>()).map(|f| r1(f.slope * 30.44))
        } else { None };
        json!({"kind":"estimated","mohm":r1(m),"iqr":r1(iqr),"n":base.len(),"trend_mohm_per_month":tr,"last_active": irs.iter().rev().find(|r| r.2).map(|r| r.0),
               "detail":"Pack resistance from voltage changes at load steps (includes wiring and contacts; compare with itself over time, not with datasheets)."})
    } else { Value::Null };
    let rests: Vec<(f64, f64)> = recs.iter().filter_map(|r| if let Rec::Rest { ts, te, p0, p1 } = r { let h = (te - ts) as f64 / 3600.0; (h >= 2.0).then(|| (h, (p0 - p1) as f64 / h * 24.0)) } else { None }).collect();
    let drain_v = if !rests.is_empty() {
        let v: Vec<f64> = rests.iter().rev().take(30).map(|r| r.1).collect();
        let (m, iqr) = med_iqr(&v);
        if m > 5.0 { anomalies.push(json!({"kind":"standby_drain","detail":format!("High drain while asleep/off: about {m:.1} % per day (typical modern-standby laptops: 1–4 %/day; hibernate/off: < 1 %/day).")})); }
        json!({"kind":"estimated","pct_per_day":r1(m),"iqr":r1(iqr),"n":v.len(),"detail":"Charge lost while the laptop was asleep or off on battery (assumes it was not charged in between)."})
    } else { Value::Null };

    // ── reported-value sanity checks
    if let (Some(f), Some(d)) = (now_full, now_design) {
        if f as f64 > d as f64 * 1.10 { anomalies.push(json!({"kind":"above_design","detail":format!("The gauge reports {f} mWh, {:.0} % above design. Usual for new packs or a gauge that has not calibrated; health is shown capped at 100 % in the verdict.", (f as f64/d as f64-1.0)*100.0)})); }
    }
    if cyc_hist.windows(2).any(|w| w[1] + 2 < w[0]) { anomalies.push(json!({"kind":"cycles_decreased","detail":"The reported cycle count went down at some point (battery swapped or gauge reset)."})); }
    if let Some(r) = rates.first().and_then(|r| r["pct_per_year"].as_f64()) { if r < -15.0 && n >= 20 { anomalies.push(json!({"kind":"rapid_decline","detail":format!("Last 30 days: {r:.1} %/year, much faster than typical (2–8 %/year in normal use).")})); } }

    // ── comparisons and milestones
    let at = |ago: f64| -> Option<&Point> { let t = today - ago; pts.iter().filter(|p| (p.day - t).abs() <= (ago * 0.15).max(2.0)).min_by(|a, b| (a.day - t).abs().partial_cmp(&(b.day - t).abs()).unwrap()) };
    let mut comparisons = vec![];
    if let Some(h) = health_now {
        for (label, ago) in [("1 week ago", 7.0), ("1 month ago", 30.0), ("3 months ago", 91.0), ("6 months ago", 182.0), ("1 year ago", 365.0)] {
            comparisons.push(match at(ago) { Some(p) => json!({"label":label,"then":r1(p.pct),"day":date(p.day),"delta":r1(h - p.pct)}), None => json!({"label":label,"then":Value::Null}) });
        }
        if let Some(p) = pts.first() { comparisons.push(json!({"label":"first record","then":r1(p.pct),"day":date(p.day),"delta":r1(h - p.pct)})); }
    }
    let mut milestones = vec![];
    for t in [95.0, 90.0, 85.0, 80.0, 75.0, 70.0, 65.0, 60.0] {
        if pts.first().map_or(false, |p| p.pct < t) { continue; }
        if let Some(i) = (2..n).find(|&i| y_all[i] < t && y_all[i - 1] < t && y_all[i - 2] < t) { milestones.push(json!({"pct":t,"day":date(x_all[i-2]),"ts":(x_all[i-2]*DAY) as u64})); }
    }

    // ── replacement readiness (a judgement built from the numbers above; the reasons are listed)
    let mut reasons = vec![];
    let mut lvl = 0;
    if let Some(h) = health_now {
        let h = h.min(100.0);
        if h < 60.0 { lvl = 3; reasons.push(format!("Health {h:.0} % is below 60 %: most of the original runtime is gone.")); }
        else if h < 70.0 { lvl = lvl.max(2); reasons.push(format!("Health {h:.0} % is below 70 %.")); }
        else if h < 80.0 { lvl = lvl.max(1); reasons.push(format!("Health {h:.0} % is below the common 80 % end-of-first-life mark.")); }
        else { reasons.push(format!("Health {h:.0} % is above 80 %.")); }
    }
    if let Some(m) = proj["thresholds"].as_array().and_then(|a| a.iter().find(|t| t["pct"] == 80.0 && t["reached"] == false)).and_then(|t| t["mid_months"].as_f64()) {
        if m < 6.0 { lvl = lvl.max(1); reasons.push(format!("80 % is projected in about {m:.0} months.")); }
    }
    // v2.6: a short runtime with a healthy battery is the load, not wear: it is reported, but it does not ask for a new battery
    if let Some(h) = runtime["full_h"].as_f64() { if h < 1.5 {
        if health_now.map_or(true, |x| x < 80.0) { lvl = lvl.max(2); reasons.push(format!("Estimated runtime at your typical load is only {h:.1} h.")); }
        else { reasons.push(format!("Runtime at your typical load is about {h:.1} h — that comes from the load, not from wear (a new battery would add at most {:.0} %).", (100.0 / health_now.unwrap_or(100.0).max(1.0) - 1.0).max(0.0) * 100.0)); }
    } }
    if accel["verdict"] == "accelerating" { lvl = lvl.max(1); reasons.push("Degradation has accelerated.".into()); }
    if anomalies.iter().any(|a| a["kind"] == "standby_drain") { reasons.push("High standby drain can also indicate a weak cell.".into()); }
    const LABELS: [&str; 4] = ["Healthy", "Plan ahead", "Prepare a replacement", "Replace soon"];
    let readiness = json!({"kind":"assessment","level":lvl,"label":LABELS[lvl],
        "reasons":reasons,"detail":"A judgement from the figures above, not a measurement."});

    // v2.6: earlier battery packs stay visible (their own summary; never mixed into the current pack's trend)
    let cur_pack = cur_pack0;
    let previous: Vec<Value> = every.iter().filter(|p| p.pack != cur_pack).map(|p| json!([(p.day*DAY) as u64, r2(p.pct), p.src, p.pack])).collect();
    let packs: Vec<Value> = (0..=cur_pack).filter_map(|k| {
        let v: Vec<&Point> = every.iter().filter(|p| p.pack == k).collect();
        let (f, l) = (v.first()?, v.last()?);
        let fit = if v.len() >= 8 && l.day - f.day >= 30.0 { stats::theil_sen(&v.iter().map(|p| p.day).collect::<Vec<_>>(), &v.iter().map(|p| p.pct).collect::<Vec<_>>()) } else { None };
        Some(json!({"pack": k, "current": k == cur_pack, "from": date(f.day), "to": date(l.day), "days": v.len(), "design_mwh": l.design,
            "first_pct": r1(f.pct), "last_pct": r1(l.pct), "first_full_mwh": f.full, "last_full_mwh": l.full,
            "pct_per_year": fit.map(|f| r2(f.slope * YEAR_DAYS)), "ci": fit.map(|f| json!([r2(f.lo * YEAR_DAYS), r2(f.hi * YEAR_DAYS)])), "kind": "estimated"}))
    }).collect();
    let series: Vec<Value> = all_pts.iter().enumerate().map(|(i, p)| json!([(p.day*DAY) as u64, r2(p.pct), p.src, out_mask[i] as u8])).collect();
    let est_series: Vec<Value> = sess_dis.iter().filter_map(|s| s.3.or(now_design).map(|d| json!([s.0, r2(s.1 / d as f64 * 100.0)]))).collect();
    let tests: Vec<Value> = recs.iter().rev().filter_map(|r| if let Rec::Test { ts, name, ok, summary, data } = r { Some(json!({"ts":ts,"name":name,"ok":ok,"summary":summary,"data":data})) } else { None }).take(40).collect();
    let conf_overall = (score / 100.0).min(trend["confidence"].as_str().map(|c| match c { "high" => 1.0, "medium" => 0.6, "low" => 0.35, _ => 0.1 }).unwrap_or(0.1) + 0.3);

    json!({
        "schema": 1, "generated": now, "version": db.version,
        "reported": {
            "full_mwh": now_full, "design_mwh": now_design, "cycles": now_cyc, "voltage_mv": now_mv, "at": now_ts,
            "source": "battery driver (fuel gauge)",
            "detail": "Read from the battery's fuel gauge. Its full-charge capacity is the gauge's own learned value."
        },
        "derived": { "health_pct": health_now.map(r1), "detail": "full-charge ÷ design capacity" },
        "series": series, "estimate_series": est_series, "previous_series": previous, "packs": packs,
        "trend": trend, "rates": rates, "onset": onset, "acceleration": accel,
        "projection": proj, "readiness": readiness,
        "estimates": { "capacity": cap_est, "gauge": gauge_v, "runtime": runtime, "resistance": ir_v, "standby_drain": drain_v },
        "events": events, "anomalies": anomalies, "comparisons": comparisons, "milestones": milestones,
        "quality": {"score": score, "grade": grade, "factors": q_factors, "confidence": level(conf_overall), "bad_lines": db.bad_lines,
                    "records": recs.len(), "notes": notes},
        "tests": tests, "test_catalog": TESTS.iter().map(|(n, d)| json!({"name":n,"label":d})).collect::<Vec<_>>(),
    })
}

/// Plain-text report for `battery_telemetry health`.
pub fn render_text(r: &Value) -> String {
    let mut o = String::new();
    let f = |v: &Value| v.as_f64().map(|x| format!("{x:.1}")).unwrap_or_else(|| "—".into());
    o.push_str("BATTERY HEALTH\n══════════════\n");
    o.push_str("Legend: [reported] read from the battery · [derived] arithmetic on reported values · [estimated] computed from observations · [predicted] extrapolated\n\n");
    let rp = &r["reported"];
    o.push_str(&format!("[reported]  design {} mWh · full charge {} mWh · cycles {} · {} V\n", rp["design_mwh"], rp["full_mwh"],
        if rp["cycles"].is_null() { "not reported by this battery".to_string() } else { rp["cycles"].to_string() }, rp["voltage_mv"].as_f64().map(|v| format!("{:.2}", v / 1000.0)).unwrap_or("—".into())));
    o.push_str(&format!("[derived]   health {} % of design\n", f(&r["derived"]["health_pct"])));
    let t = &r["trend"];
    if t["pct_per_year"].is_number() {
        o.push_str(&format!("[estimated] degradation {} %/year (95 % range {} … {}), {} days over {} days, confidence {}\n", f(&t["pct_per_year"]), f(&t["ci"][0]), f(&t["ci"][1]), t["n"], f(&t["span_days"]), t["confidence"].as_str().unwrap_or("")));
    } else { o.push_str(&format!("[estimated] degradation rate: {}\n", t["detail"].as_str().unwrap_or(""))); }
    for w in r["rates"].as_array().into_iter().flatten() {
        if w["pct_per_year"].is_number() { o.push_str(&format!("              {:>9}: {} %/year ({} … {})\n", w["window"].as_str().unwrap_or(""), f(&w["pct_per_year"]), f(&w["ci"][0]), f(&w["ci"][1]))); }
    }
    if let Some(d) = r["acceleration"]["detail"].as_str() { o.push_str(&format!("[estimated] {d}\n")); }
    if let Some(d) = r["onset"]["detail"].as_str() { o.push_str(&format!("[estimated] onset: {}{d}\n", r["onset"]["day"].as_str().map(|s| format!("{s} — ")).unwrap_or_default())); }
    let p = &r["projection"];
    if p["available"] == true {
        o.push_str(&format!("[predicted] reliability {} — {}\n", p["reliability"].as_str().unwrap_or(""), p["model"].as_str().unwrap_or("")));
        for th in p["thresholds"].as_array().into_iter().flatten() {
            if th["reached"] == true { o.push_str(&format!("              {} %: already reached\n", th["pct"])); continue; }
            o.push_str(&format!("              {} %: around {} (≈95 % range {} … {})\n", th["pct"], th["mid"].as_str().unwrap_or("—"), th["early"].as_str().unwrap_or("—"),
                if th["late_open"] == true { "not determinable".into() } else { th["late"].as_str().unwrap_or("—").to_string() }));
        }
    } else { o.push_str(&format!("[predicted] {}\n", p["detail"].as_str().unwrap_or(""))); }
    let e = &r["estimates"];
    if e["capacity"]["cap_mwh"].is_number() { o.push_str(&format!("[estimated] capacity from energy counting: {} mWh (IQR {}, n={})\n", e["capacity"]["cap_mwh"], e["capacity"]["iqr_mwh"], e["capacity"]["n"])); }
    if e["runtime"]["full_h"].is_number() { o.push_str(&format!("[estimated] runtime at your typical {} W: {} h (new: {} h)\n", f(&e["runtime"]["typical_draw_w"]), f(&e["runtime"]["full_h"]), f(&e["runtime"]["design_h"]))); }
    if e["resistance"]["mohm"].is_number() { o.push_str(&format!("[estimated] pack resistance ≈ {} mΩ (IQR {}, n={})\n", f(&e["resistance"]["mohm"]), f(&e["resistance"]["iqr"]), e["resistance"]["n"])); }
    if e["standby_drain"]["pct_per_day"].is_number() { o.push_str(&format!("[estimated] standby drain ≈ {} %/day (n={})\n", f(&e["standby_drain"]["pct_per_day"]), e["standby_drain"]["n"])); }
    let rd = &r["readiness"];
    o.push_str(&format!("\nReadiness: {}\n", rd["label"].as_str().unwrap_or("")));
    for x in rd["reasons"].as_array().into_iter().flatten() { o.push_str(&format!("  · {}\n", x.as_str().unwrap_or(""))); }
    let q = &r["quality"];
    o.push_str(&format!("\nData quality: {} / 100 ({})\n", q["score"], q["grade"].as_str().unwrap_or("")));
    for x in q["factors"].as_array().into_iter().flatten() { o.push_str(&format!("  {} {}: {}\n", if x["ok"] == true { "✓" } else { "·" }, x["name"].as_str().unwrap_or(""), x["detail"].as_str().unwrap_or(""))); }
    for x in q["notes"].as_array().into_iter().flatten() { o.push_str(&format!("  note: {}\n", x.as_str().unwrap_or(""))); }
    let ev: Vec<&Value> = r["events"].as_array().into_iter().flatten().chain(r["anomalies"].as_array().into_iter().flatten()).collect();
    if !ev.is_empty() { o.push_str("\nEvents & anomalies:\n"); for x in ev { o.push_str(&format!("  {} {}: {}\n", x["day"].as_str().unwrap_or("          "), x["kind"].as_str().unwrap_or(""), x["detail"].as_str().unwrap_or(""))); } }
    o
}

/// health.js for the dashboard (`window.BT_HEALTH = {...}`), escaped for safe embedding.
pub fn to_js(report: &Value) -> String {
    format!("window.BT_HEALTH={};\n", report.to_string().replace('<', "\\u003c").replace('\u{2028}', "\\u2028").replace('\u{2029}', "\\u2029"))
}

// ═══════════════════════════════ diagnostics that need the OS (service side) ═══════════════════════════════

/// Bumped every time health.js is rewritten; published in live_now.js so the dashboard refetches only on change.
pub static VERSION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub const IR_TEST_SECS: u32 = 600;
const IR_SAMPLE_SECS: u64 = 2;
const IR_WAIT_FOR_BATTERY_SECS: u32 = 1800;

/// "Quick check": what the gauge reports right now, recorded as a test result.
pub fn snapshot_test(ts: u32, pct: u8, ac: bool, d: &BattDetail) -> Rec {
    let h = d.health_pct();
    let ok = d.full_mwh.is_some() && d.design_mwh.is_some();
    let summary = if ok {
        format!("Reported now: full charge {} mWh of {} mWh design ({}% health){}, {} V, {}.", d.full_mwh.unwrap(), d.design_mwh.unwrap(), h.unwrap_or(0),
            d.cycles.filter(|c| *c > 0).map(|c| format!(", {c} cycles")).unwrap_or_default(),
            d.voltage_mv.map(|v| format!("{:.2}", v as f64 / 1000.0)).unwrap_or("—".into()), if ac { "on AC" } else { "on battery" })
    } else { "The battery driver did not report capacity values (only the percentage is available on this laptop).".into() };
    Rec::Test { ts, name: "snapshot".into(), ok, summary, data: json!({"kind":"reported","pct":pct,"ac":ac,"full_mwh":d.full_mwh,"design_mwh":d.design_mwh,"cycles":d.cycles,"voltage_mv":d.voltage_mv,"rate_mw":d.rate_mw,"remaining_mwh":d.cap_mwh}) }
}

/// Internal-resistance check: waits (≤ 30 min) until the laptop runs on battery, then samples voltage and current
/// every 2 s for 10 minutes and estimates R from the natural load steps.  One cheap driver query per sample; it adds
/// no load of its own.  Stops early (and says why) if the charger is connected.
pub fn spawn_resistance_test(cfg: std::sync::Arc<crate::config::Config>, disk: crate::workers::Disk, stop: std::sync::Arc<std::sync::atomic::AtomicBool>) {
    use std::sync::atomic::Ordering;
    let _ = std::thread::Builder::new().name("health-ir".into()).stack_size(256 * 1024).spawn(move || {
        let t0 = crate::timeutil::now_unix();
        let result = |ok: bool, summary: String, data: Value| Rec::Test { ts: crate::timeutil::now_unix(), name: "resistance".into(), ok, summary, data };
        let on_battery = || crate::battery::read().map_or(false, |b| !b.ac && !b.unknown());
        let mut waited = 0;
        while !on_battery() {
            if stop.load(Ordering::Relaxed) { return; }
            if waited >= IR_WAIT_FOR_BATTERY_SECS {
                let r = result(false, "The laptop stayed on AC power for 30 minutes; the check needs battery power. Unplug the charger and start it again.".into(), Value::Null);
                disk.run(move |x| x.health_add(vec![r], &cfg, None, true));
                stop.store(true, Ordering::Relaxed);
                return;
            }
            std::thread::sleep(std::time::Duration::from_secs(5));
            waited += 5;
        }
        let mut samples = vec![];
        let start = std::time::Instant::now();
        let mut aborted = None;
        while start.elapsed().as_secs() < ir_test_secs() as u64 {
            if stop.load(Ordering::Relaxed) { return; }
            if !on_battery() { aborted = Some("the charger was connected"); break; }
            if let Some(d) = crate::battery::read_detail() {
                if let (Some(v), Some(i)) = (d.voltage_mv, d.rate_mah()) { samples.push((start.elapsed().as_secs_f64(), v, i)); }
            }
            std::thread::sleep(std::time::Duration::from_secs(IR_SAMPLE_SECS));
        }
        let now = crate::timeutil::now_unix();
        let mut recs = vec![];
        match ir_from_samples(&samples) {
            Some((m, iqr, n)) => {
                recs.push(Rec::Ir { ts: now, mohm: m as f32, iqr: iqr as f32, n: n as u32, active: true });
                recs.push(result(true, format!("Estimated pack resistance ≈ {m:.0} mΩ (spread {iqr:.0} mΩ) from {n} load changes over {} s{}.", now - t0, aborted.map(|a| format!("; stopped early because {a}")).unwrap_or_default()),
                    json!({"kind":"estimated","mohm":r1(m),"iqr":r1(iqr),"n":n,"samples":samples.len()})));
            }
            None => recs.push(result(false, format!("Not enough load changes to estimate resistance ({} samples{}). The load stayed too steady; try again while using the laptop normally.", samples.len(), aborted.map(|a| format!("; stopped because {a}")).unwrap_or_default()),
                json!({"samples":samples.len()}))),
        }
        stop.store(true, Ordering::Relaxed);
        disk.run(move |x| x.health_add(recs, &cfg, None, true));
    });
}

/// Run `powercfg /batteryreport /xml` (Windows) into the control folder, parse it, delete the file.  On other systems
/// (tests) the XML comes from the file named by `BT_TEST_BATTERY_REPORT`.
pub fn windows_report_xml(log_dir: &Path) -> Result<String, String> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let out = log_dir.join("control").join("battery-report.xml");
        let _ = std::fs::remove_file(&out);
        let sys = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        let mut child = std::process::Command::new(format!(r"{sys}\System32\powercfg.exe"))
            .args(["/batteryreport", "/xml", "/output"]).arg(&out)
            .stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null())
            .creation_flags(0x0800_0000).spawn().map_err(|e| format!("cannot run powercfg: {e}"))?;
        let t = std::time::Instant::now();
        loop {
            match child.try_wait() {
                Ok(Some(st)) if st.success() => break,
                Ok(Some(st)) => return Err(format!("powercfg failed ({st})")),
                Ok(None) if t.elapsed().as_secs() > 120 => { let _ = child.kill(); return Err("powercfg did not finish within 2 minutes".into()); }
                Ok(None) => std::thread::sleep(std::time::Duration::from_millis(250)),
                Err(e) => return Err(e.to_string()),
            }
        }
        let xml = std::fs::read(&out).map_err(|e| format!("cannot read the report: {e}"))?;
        let _ = std::fs::remove_file(&out);
        Ok(String::from_utf8_lossy(&xml).into_owned())
    }
    #[cfg(not(windows))]
    {
        let _ = log_dir;
        let p = std::env::var("BT_TEST_BATTERY_REPORT").map_err(|_| "the Windows battery report is only available on Windows".to_string())?;
        std::fs::read_to_string(p).map_err(|e| e.to_string())
    }
}

/// Turn a parsed report into records + a test result.
/// `known` = Windows-report periods already stored (ts, te): they are reported as already present, not as new.
pub fn import_records(rep: &WinReport, now: u32, known: &std::collections::HashSet<(u32, u32)>) -> Vec<Rec> {
    let mut recs = rep.history.clone();
    let fresh = rep.history.iter().filter(|r| match r { Rec::Win { ts, te, .. } => !known.contains(&(*ts, *te)), _ => true }).count();
    let span = rep.history.first().zip(rep.history.last()).map(|(a, b)| format!(" covering {} → {}", date(day_of(a.ts())), date(day_of(b.ts())))).unwrap_or_default();
    let changed = rep.history.iter().filter(|r| matches!(r, Rec::Win { changed: true, .. })).count();
    recs.push(Rec::Test { ts: now, name: "import".into(), ok: true,
        summary: if fresh == 0 && !rep.history.is_empty() {
            format!("Windows battery report read: all {} capacity entries{span} were already imported — nothing new.", rep.history.len())
        } else {
            format!("Imported {fresh} new capacity entr{} from the Windows battery report ({} in the report{span}, {} already present){}. See Battery health → Capacity over time.",
                if fresh == 1 { "y" } else { "ies" }, rep.history.len(), rep.history.len() - fresh, if changed > 0 { "; Windows marks a battery replacement in this period".to_string() } else { String::new() })
        },
        data: json!({"kind":"reported","entries":rep.history.len(),"new":fresh,"already":rep.history.len()-fresh,"battery":rep.battery,"source":"powercfg /batteryreport"}) });
    recs
}

/// Windows-report periods already in the store (read-only scan; the disk thread is the only writer).
pub fn known_windows(log_dir: &Path) -> std::collections::HashSet<(u32, u32)> {
    Db::load(log_dir).recs.iter().filter_map(|r| if let Rec::Win { ts, te, .. } = r { Some((*ts, *te)) } else { None }).collect()
}

pub fn spawn_import(cfg: std::sync::Arc<crate::config::Config>, disk: crate::workers::Disk, running: std::sync::Arc<std::sync::atomic::AtomicBool>) {
    let _ = std::thread::Builder::new().name("health-import".into()).stack_size(512 * 1024).spawn(move || {
        let now = crate::timeutil::now_unix();
        let recs = match windows_report_xml(&cfg.log_dir).and_then(|x| parse_windows_report(&x)) {
            Ok(rep) => import_records(&rep, now, &known_windows(&cfg.log_dir)),
            Err(e) => vec![Rec::Test { ts: now, name: "import".into(), ok: false, summary: format!("Import failed: {e}"), data: Value::Null }],
        };
        running.store(false, std::sync::atomic::Ordering::Relaxed);
        disk.run(move |x| x.health_add(recs, &cfg, None, true));
    });
}

// ═══════════════════════════════ tests ═══════════════════════════════

#[cfg(test)]
mod tests {
    use super::*;

    /// Deterministic PRNG (xorshift) + Box–Muller, so synthetic datasets are reproducible.
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> f64 { self.0 ^= self.0 << 13; self.0 ^= self.0 >> 7; self.0 ^= self.0 << 17; (self.0 >> 11) as f64 / (1u64 << 53) as f64 }
        fn normal(&mut self) -> f64 { let (a, b) = (self.next().max(1e-12), self.next()); (-2.0 * a.ln()).sqrt() * (2.0 * std::f64::consts::PI * b).cos() }
    }
    const T0: u32 = 1_700_000_000;
    const DESIGN: u32 = 50_000;

    /// Build a db of daily driver snapshots from a health(day) function.
    fn synth(days: u32, health: impl Fn(f64) -> f64, noise: f64, keep: impl Fn(u32) -> bool, seed: u64) -> Db {
        let mut rng = Rng(seed);
        let mut db = Db::empty(PathBuf::from("/nonexistent"));
        for d in 0..days {
            if !keep(d) { continue; }
            let h = health(d as f64) + noise * rng.normal();
            db.recs.push(Rec::Snap { ts: T0 + d * 86_400 + 3600, full: (h / 100.0 * DESIGN as f64) as u32, design: DESIGN, cyc: None, mv: Some(12_300) });
        }
        db
    }
    fn now(days: u32) -> u32 { T0 + days * 86_400 }
    fn rate(r: &Value) -> f64 { r["trend"]["pct_per_year"].as_f64().unwrap() }
    fn ci(r: &Value) -> (f64, f64) { (r["trend"]["ci"][0].as_f64().unwrap(), r["trend"]["ci"][1].as_f64().unwrap()) }

    #[test]
    fn linear_decline_recovered_within_ci() {
        // 6 %/year from 98 %, noise 0.4 points, 400 days
        let db = synth(400, |d| 98.0 - 6.0 * d / 365.25, 0.4, |_| true, 7);
        let r = analyse(&db, now(400), None);
        let (lo, hi) = ci(&r);
        assert!((rate(&r) + 6.0).abs() < 0.5, "rate {}", rate(&r));
        assert!(lo <= -6.0 && hi >= -6.0, "true rate inside CI {lo}..{hi}");
        assert_eq!(r["trend"]["confidence"], "high");
        assert_eq!(r["trend"]["significant"], true);
        assert_eq!(r["projection"]["available"], true);
        // 80 % at 98 - 6t = 80 → t = 3 y = 1096 days from day 0 → ~696 days after now
        let th = r["projection"]["thresholds"].as_array().unwrap().iter().find(|t| t["pct"] == 80.0).unwrap().clone();
        let m = th["mid_months"].as_f64().unwrap();
        assert!((m - 696.0 / 30.44).abs() < 2.5, "80 % in {m} months");
        assert!(th["early"].as_str().unwrap() <= th["mid"].as_str().unwrap() && th["mid"].as_str().unwrap() <= th["late"].as_str().unwrap());
        assert_eq!(r["acceleration"]["verdict"], "steady");
        assert!(r["quality"]["score"].as_f64().unwrap() >= 75.0);
    }

    #[test]
    fn ci_covers_truth_most_of_the_time() {
        // coverage check of Sen's interval over 40 seeds (expect ≈ 95 %; allow ≥ 85 %)
        let mut hit = 0;
        for seed in 1..=40 {
            let db = synth(200, |d| 95.0 - 10.0 * d / 365.25, 0.8, |_| true, seed * 7919);
            let (lo, hi) = ci(&analyse(&db, now(200), None));
            if lo <= -10.0 && hi >= -10.0 { hit += 1; }
        }
        assert!(hit >= 34, "coverage {hit}/40");
    }

    #[test]
    fn accelerating_fade_detected_with_onset_date() {
        // flat-ish 2 %/yr for 300 days, then 15 %/yr
        let h = |d: f64| if d < 300.0 { 96.0 - 2.0 * d / 365.25 } else { 96.0 - 2.0 * 300.0 / 365.25 - 15.0 * (d - 300.0) / 365.25 };
        let db = synth(500, h, 0.3, |_| true, 11);
        let r = analyse(&db, now(500), None);
        assert_eq!(r["acceleration"]["verdict"], "accelerating", "{}", r["acceleration"]);
        let since = r["acceleration"]["ts"].as_u64().unwrap() as u32;
        let day = (since - T0) / 86_400;
        assert!((270..=330).contains(&day), "breakpoint day {day}");
        // projection uses the recent (fast) segment
        assert!(r["projection"]["pct_per_year"].as_f64().unwrap() < -12.0);
        assert!(r["events"].as_array().unwrap().iter().any(|e| e["kind"] == "accelerating"));
    }

    #[test]
    fn noise_gaps_and_outliers() {
        // 40 % of days missing, a few wild outliers
        let mut db = synth(300, |d| 92.0 - 5.0 * d / 365.25, 0.5, |d| (d * 7919) % 10 >= 4, 3);
        for (i, d) in [50u32, 120, 210].iter().enumerate() {
            db.recs.push(Rec::Snap { ts: T0 + d * 86_400 + 7200, full: [30_000, 49_000, 20_000][i], design: DESIGN, cyc: None, mv: None });
        }
        db.recs.sort_by_key(|r| r.ts());
        let r = analyse(&db, now(300), None);
        assert!((rate(&r) + 5.0).abs() < 1.2, "rate {}", rate(&r));
        let outliers = r["anomalies"].as_array().unwrap().iter().filter(|a| a["kind"] == "outlier").count();
        assert!(outliers >= 2, "outliers found: {outliers}");
    }

    #[test]
    fn recalibration_step_is_an_event_not_a_gain() {
        let h = |d: f64| if d < 150.0 { 90.0 - 4.0 * d / 365.25 } else { 94.0 - 4.0 * d / 365.25 };
        let db = synth(320, h, 0.3, |_| true, 5);
        let r = analyse(&db, now(320), None);
        assert!(r["events"].as_array().unwrap().iter().any(|e| e["kind"] == "recalibration"), "{}", r["events"]);
        // the projection basis restarts after the step
        assert!(r["projection"]["basis_from"].as_str().unwrap() >= date(day_of(T0) + 140.0).as_str());
        assert!(r["projection"]["pct_per_year"].as_f64().unwrap() < -2.0);
    }

    #[test]
    fn flat_battery_no_projection() {
        let db = synth(120, |_| 99.0, 0.3, |_| true, 9);
        let r = analyse(&db, now(120), None);
        assert_eq!(r["projection"]["available"], false);
        assert_eq!(r["readiness"]["level"], 0);
    }

    #[test]
    fn insufficient_data_is_said_not_guessed() {
        let db = synth(3, |_| 88.0, 0.0, |_| true, 1);
        let r = analyse(&db, now(3), None);
        assert_eq!(r["trend"]["confidence"], "insufficient");
        assert_eq!(r["projection"]["available"], false);
        assert_eq!(r["projection"]["reliability"], "insufficient");
        assert!(r["quality"]["score"].as_f64().unwrap() < 25.0);
        assert!((r["derived"]["health_pct"].as_f64().unwrap() - 88.0).abs() < 0.2);
        let empty = analyse(&Db::empty(PathBuf::from("/x")), now(0), None);
        assert!(empty["derived"]["health_pct"].is_null());
        assert!(render_text(&empty).contains("BATTERY HEALTH"));
    }

    #[test]
    fn battery_change_excludes_old_pack() {
        let mut db = synth(200, |d| 75.0 - 8.0 * d / 365.25, 0.3, |_| true, 2);
        for d in 200..320u32 { db.recs.push(Rec::Snap { ts: T0 + d * 86_400, full: 59_000 - (d - 200) * 5, design: 60_000, cyc: None, mv: None }); }
        let r = analyse(&db, now(320), None);
        assert!(r["events"].as_array().unwrap().iter().any(|e| e["kind"] == "battery_changed"));
        assert!(r["derived"]["health_pct"].as_f64().unwrap() > 95.0);
        assert!(r["series"].as_array().unwrap().len() <= 121);
    }

    #[test]
    fn real_user_battery_numbers() {
        // the user's laptop: design 47 310, full 41 870, no cycle count
        let d = BattDetail { rate_mw: Some(-9_000), voltage_mv: Some(12_300), cap_mwh: Some(20_000), full_mwh: Some(41_870), design_mwh: Some(47_310), cycles: None };
        let r = analyse(&Db::empty(PathBuf::from("/x")), now(0), Some(&d));
        assert!((r["derived"]["health_pct"].as_f64().unwrap() - 88.5).abs() < 0.05);
        assert!(r["quality"]["notes"].as_array().unwrap().iter().any(|n| n.as_str().unwrap().contains("cycle count")));
        assert!(r["reported"]["cycles"].is_null());
    }

    #[test]
    fn rec_roundtrip_and_corrupt_lines() {
        let recs = vec![
            Rec::Snap { ts: T0, full: 41_870, design: 47_310, cyc: None, mv: Some(12_300) },
            Rec::Win { ts: T0, te: T0 + 86_400, full: 41_000, design: 47_310, cyc: Some(3), changed: false },
            Rec::Sess { ts: T0, te: T0 + 7200, dis: true, p0: 90.0, p1: 40.0, c0: Some(37_000), c1: Some(16_000), full: Some(41_870), design: Some(47_310), e: 20_900.0, mw: 10_450.0, gap: 0 },
            Rec::Rest { ts: T0, te: T0 + 36_000, p0: 80.0, p1: 78.0 },
            Rec::Ir { ts: T0, mohm: 120.5, iqr: 10.0, n: 12, active: true },
            Rec::Test { ts: T0, name: "snapshot".into(), ok: true, summary: "x".into(), data: json!({"a":1}) },
        ];
        for r in &recs { assert_eq!(Rec::parse(&r.to_json()).as_ref(), Some(r), "{}", r.to_json()); }
        for bad in ["", "{", "{\"t\":\"snap\",\"ts\":5}", "{\"t\":\"snap\",\"ts\":1700000000,\"full\":0,\"design\":1}", "{\"t\":\"sess\",\"ts\":1700000000,\"te\":1,\"dis\":true}", "null", "{\"t\":\"zzz\",\"ts\":1700000000}", "\u{0}\u{1}garbage"] {
            assert!(Rec::parse(bad).is_none(), "accepted {bad:?}");
        }
    }

    #[test]
    fn db_append_load_dedupe_and_compaction_bound() {
        let dir = std::env::temp_dir().join(format!("bt_health_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut db = Db::load(&dir);
        assert!(db.recs.is_empty());
        let w = Rec::Win { ts: T0, te: T0 + 86_400, full: 41_000, design: 47_310, cyc: None, changed: false };
        assert_eq!(db.append(vec![w.clone(), w.clone()]).unwrap(), 1);
        assert_eq!(db.append(vec![w]).unwrap(), 0);
        // corrupt line in the middle
        std::fs::OpenOptions::new().append(true).open(Db::path(&dir)).and_then(|mut f| { use std::io::Write; f.write_all(b"{broken\n") }).unwrap();
        db.append(vec![Rec::Snap { ts: T0 + 10, full: 41_870, design: 47_310, cyc: None, mv: None }]).unwrap();
        let db2 = Db::load(&dir);
        assert_eq!(db2.recs.len(), 2);
        assert_eq!(db2.bad_lines, 1);
        // a torn last line (crash mid-write) must not swallow the next record
        std::fs::OpenOptions::new().append(true).open(Db::path(&dir)).and_then(|mut f| { use std::io::Write; f.write_all(b"{\"t\":\"sn") }).unwrap();
        let mut db3 = Db::load(&dir);
        db3.append(vec![Rec::Snap { ts: T0 + 20, full: 41_800, design: 47_310, cyc: None, mv: None }]).unwrap();
        let db4 = Db::load(&dir);
        assert_eq!(db4.recs.len(), 3, "torn tail repaired");
        assert_eq!(db4.bad_lines, 2);
        // compaction: 3 years of 5-minute snapshots collapse to ≤ one per day beyond 60 days
        let mut big = Db::load(&dir);
        let mut v = vec![];
        for i in 0..(3 * 365 * 288u32) { v.push(Rec::Snap { ts: T0 + i * 300, full: 41_000 + (i % 7), design: 47_310, cyc: None, mv: None }); }
        big.append(v).unwrap();
        let len = std::fs::metadata(Db::path(&dir)).unwrap().len();
        assert_eq!(Db::load(&dir).bad_lines, 0, "compaction drops unreadable lines");
        assert!(len < MAX_BYTES, "file {len} bytes after compaction");
        let snaps = big.recs.iter().filter(|r| matches!(r, Rec::Snap { .. })).count();
        assert!(snaps < 60 * 288 + 3 * 365 + 10, "{snaps} snapshots kept");
        assert_eq!(Db::load(&dir).recs.len(), big.recs.len());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn windows_report_attributes_and_children() {
        let xml = r#"<?xml version="1.0"?><BatteryReport xmlns="http://schemas.microsoft.com/battery/2012">
          <ReportInformation><ScanTime>2026-12-01T10:00:00Z</ScanTime></ReportInformation>
          <Batteries><Battery><Id>DELL 1234</Id><Manufacturer>SMP</Manufacturer><Chemistry>LiP</Chemistry><DesignCapacity>47310</DesignCapacity><FullChargeCapacity>41870</FullChargeCapacity><CycleCount>0</CycleCount></Battery></Batteries>
          <History>
            <HistoryEntry LocalStartDate="2025-01-01T00:00:00" LocalEndDate="2025-01-08T00:00:00" StartDate="2024-12-31T18:30:00" EndDate="2025-01-07T18:30:00" FullChargeCapacity="46100" DesignCapacity="47310" CycleCount="0" BatteryChanged="0" ActiveAcTime="PT10H"/>
            <HistoryEntry><StartDate>2025-06-01T00:00:00.000Z</StartDate><EndDate>2025-06-02T00:00:00</EndDate><FullChargeCapacity>44000</FullChargeCapacity><DesignCapacity>47310</DesignCapacity><BatteryChanged>1</BatteryChanged></HistoryEntry>
            <HistoryEntry StartDate="garbage" FullChargeCapacity="1" DesignCapacity="2"/>
            <HistoryEntry StartDate="2025-07-01T00:00:00" FullChargeCapacity="0" DesignCapacity="47310"/>
          </History></BatteryReport>"#;
        let r = parse_windows_report(xml).unwrap();
        assert_eq!(r.history.len(), 2);
        assert!(matches!(r.history[0], Rec::Win { full: 46_100, design: 47_310, cyc: None, changed: false, .. }));
        assert!(matches!(r.history[1], Rec::Win { changed: true, .. }));
        assert_eq!(r.battery["manufacturer"], "SMP");
        assert_eq!(r.battery["full_mwh"], 41_870);
        assert!(r.battery["cycles"].is_null());
        assert_eq!(r.scan_ts, parse_iso("2026-12-01T10:00:00"));
        assert!(parse_windows_report("<html>nope</html>").is_err());
        assert_eq!(parse_iso("1970-01-02"), Some(86_400));
        assert_eq!(parse_iso("2024-02-30T00:00:00").is_some(), true); // lenient on day-of-month, harmless
        assert!(parse_iso("20x4-01-01").is_none());
    }

    fn sample(ts: u32, pct: f32, ac: bool, rate: i32, mv: u32, cap: u32) -> Sample {
        Sample { ts, pct, ac, charging: ac && pct < 100.0, d: BattDetail { rate_mw: Some(rate), voltage_mv: Some(mv), cap_mwh: Some(cap), full_mwh: Some(40_000), design_mwh: Some(50_000), cycles: None } }
    }

    #[test]
    fn tracker_sessions_capacity_and_test() {
        // 40 000 mWh battery discharging at 10 W for 2 h from 90 %: energy 20 000 mWh → Δ 50 %
        let mut t = Tracker::default();
        t.capacity_armed = Some(T0 - 10);
        let mut out = vec![];
        let mut ts = T0;
        for i in 0..=120 {
            let pct = 90.0 - (i as f32) * 50.0 / 120.0;
            out.extend(t.feed(sample(ts, pct.round(), false, -10_000, 11_500, (pct * 400.0) as u32), 60));
            ts += 60;
        }
        out.extend(t.feed(sample(ts, 40.0, true, 30_000, 12_400, 16_000), 60)); // charger plugged in → session ends
        let s = out.iter().find(|r| matches!(r, Rec::Sess { dis: true, .. })).expect("session");
        if let Rec::Sess { e, p0, p1, .. } = s { assert!((*e - 20_000.0).abs() < 200.0, "e={e}"); assert_eq!((*p0, *p1), (90.0, 40.0)); }
        let test = out.iter().find(|r| matches!(r, Rec::Test { .. })).expect("capacity test result");
        if let Rec::Test { data, .. } = test { assert!((data["cap_mwh"].as_f64().unwrap() - 40_000.0).abs() < 800.0, "{data}"); assert_eq!(data["kind"], "estimated"); }
        assert!(t.capacity_armed.is_none());
        assert_eq!(out.iter().filter(|r| matches!(r, Rec::Snap { .. })).count(), 1, "one snapshot, values unchanged");
    }

    #[test]
    fn tracker_sleep_gap_rest_and_no_bogus_session() {
        let mut t = Tracker::default();
        let mut out = t.feed(sample(T0, 80.0, false, -8_000, 11_800, 32_000), 60);
        out.extend(t.feed(sample(T0 + 60, 80.0, false, -8_000, 11_800, 32_000), 60));
        // 10 h asleep, lost 3 %
        out.extend(t.feed(sample(T0 + 36_060, 77.0, false, -8_000, 11_700, 30_800), 60));
        assert!(out.iter().any(|r| matches!(r, Rec::Rest { p0, p1, .. } if *p0 == 80.0 && *p1 == 77.0)));
        assert!(!out.iter().any(|r| matches!(r, Rec::Sess { .. })), "a 0 % session must not be recorded");
    }

    #[test]
    fn resistance_from_load_steps() {
        // R = 150 mΩ: V = 11 800 − 0.15·|I|
        let mut s = vec![];
        let mut rng = Rng(42);
        for i in 0..300 {
            let i_ma = if (i / 10) % 2 == 0 { -800 } else { -2_400 };
            let v = 11_800.0 + 0.15 * i_ma as f64 + rng.normal() * 3.0;
            s.push((i as f64 * 2.0, v as u32, i_ma));
        }
        let (m, _iqr, n) = ir_from_samples(&s).unwrap();
        assert!((m - 150.0).abs() < 10.0, "R={m}");
        assert!(n >= 20);
        assert!(ir_from_samples(&s[..5]).is_none());
    }

    #[test]
    fn test_names_match_the_dashboard_links() {
        let ours: Vec<&str> = TESTS.iter().map(|t| t.0).collect();
        assert_eq!(ours, crate::settings::HEALTH_TESTS.to_vec());
    }

    #[test]
    fn stats_primitives() {
        let x: Vec<f64> = (0..50).map(|i| i as f64).collect();
        let y: Vec<f64> = x.iter().map(|v| 3.0 - 0.5 * v).collect();
        let f = stats::theil_sen(&x, &y).unwrap();
        assert!((f.slope + 0.5).abs() < 1e-9 && (f.intercept - 3.0).abs() < 1e-9);
        assert!(stats::theil_sen(&[1.0, 1.0, 1.0], &[1.0, 2.0, 3.0]).is_none());
        assert!(stats::breakpoint(&x[..5], &y[..5], 3).is_none());
        assert_eq!(stats::median(&[3.0, 1.0, 2.0]), 2.0);
        assert!(stats::median(&[]).is_nan());
        let mut h = vec![1.0; 20]; h[10] = 9.0;
        assert_eq!(stats::hampel(&h, 3, 3.0, 0.5).iter().filter(|b| **b).count(), 1);
    }

    #[test]
    fn analysis_is_fast_on_years_of_data() {
        let db = synth(5 * 365, |d| 99.0 - 5.0 * d / 365.25, 0.5, |_| true, 13);
        let t = std::time::Instant::now();
        let r = analyse(&db, now(5 * 365), None);
        assert!(r["trend"]["pct_per_year"].is_number());
        // generous in debug builds / busy CI runners; the release build is ~10x faster
        assert!(t.elapsed().as_millis() < if cfg!(debug_assertions) { 6000 } else { 1500 }, "{:?}", t.elapsed());
    }
}
