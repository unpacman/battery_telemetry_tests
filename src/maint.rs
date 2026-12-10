//! Data-maintenance helpers: free-space probe, `verify` (integrity check / optional repair) and `merge-logs`
//! (fold a fallback or copied log folder into the real one).  Nothing here ever deletes data: every rewrite
//! keeps the original as `<file>.pre-repair` / `<file>.pre-merge` (first one wins, never overwritten) and the
//! merge source folder is left untouched.

use crate::records::{BATT_LEN, PLUG_LEN};
use crate::storage::{path_for, Stream, MAX_VALID_TS, MIN_VALID_TS};
use std::collections::BTreeMap;
use std::path::Path;

/// Free bytes available to the current user on the drive holding `dir` (None when it cannot be determined).
pub fn free_bytes(dir: &Path) -> Option<u64> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
        let w: Vec<u16> = dir.as_os_str().to_string_lossy().encode_utf16().chain(std::iter::once(0)).collect();
        let (mut avail, mut total, mut free) = (0u64, 0u64, 0u64);
        let ok = unsafe { GetDiskFreeSpaceExW(w.as_ptr(), &mut avail, &mut total, &mut free) };
        if ok != 0 { Some(avail) } else { None }
    }
    #[cfg(not(windows))]
    {
        if let Ok(v) = std::env::var("BT_TEST_FREE_BYTES") { return v.parse().ok(); }
        let out = std::process::Command::new("df").args(["-Pk"]).arg(dir).output().ok()?;
        let t = String::from_utf8_lossy(&out.stdout).to_string();
        t.lines().nth(1)?.split_whitespace().nth(3)?.parse::<u64>().ok().map(|k| k * 1024)
    }
}

#[derive(Default, Debug)]
pub struct Verify {
    pub files: usize,
    pub records: u64,
    pub issues: Vec<String>,
    pub repaired: Vec<String>,
}

fn read_map(path: &Path, rec_len: usize) -> Result<(BTreeMap<u32, Vec<u8>>, u64, u64, u64, u64), String> {
    let data = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let (mut map, mut bad_ts, mut dup, mut ooo, mut prev) = (BTreeMap::new(), 0u64, 0u64, 0u64, 0u32);
    let tail = (data.len() % rec_len) as u64;
    for c in data.chunks_exact(rec_len) {
        let ts = u32::from_le_bytes([c[0], c[1], c[2], c[3]]);
        if !(MIN_VALID_TS..=MAX_VALID_TS).contains(&ts) { bad_ts += 1; continue; }
        if ts < prev { ooo += 1; }
        prev = prev.max(ts);
        if map.insert(ts, c.to_vec()).is_some() { dup += 1; }
    }
    Ok((map, bad_ts, dup, ooo, tail))
}

fn write_map(path: &Path, map: &BTreeMap<u32, Vec<u8>>, backup_ext: &str) -> Result<(), String> {
    if path.exists() {
        let bak = path.with_extension(backup_ext);
        if !bak.exists() { std::fs::copy(path, &bak).map_err(|e| format!("backup {}: {e}", bak.display()))?; }
    }
    let mut buf = Vec::new();
    for v in map.values() { buf.extend_from_slice(v); }
    let tmp = path.with_extension("bin.tmp");
    std::fs::write(&tmp, &buf).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, path).map_err(|e| e.to_string())
}

fn bin_files(dir: &Path) -> Vec<(std::path::PathBuf, Stream, String)> {
    let mut v: Vec<_> = std::fs::read_dir(dir).into_iter().flatten().flatten().filter_map(|e| {
        let n = e.file_name().to_string_lossy().to_string();
        Stream::from_filename(&n).map(|(s, ym)| (e.path(), s, ym))
    }).collect();
    v.sort_by(|a, b| a.0.cmp(&b.0));
    v
}

/// Read-only integrity check; with `repair` the offending files are rewritten sorted, de-duplicated, without
/// out-of-range timestamps and without a torn tail (original kept as `.pre-repair`).
pub fn verify(dir: &Path, repair: bool) -> Verify {
    let mut r = Verify::default();
    for (path, s, ym) in bin_files(dir) {
        let name = path.file_name().unwrap().to_string_lossy().to_string();
        let rl = s.rec_len();
        debug_assert!(rl == BATT_LEN || rl == PLUG_LEN);
        r.files += 1;
        match read_map(&path, rl) {
            Err(e) => r.issues.push(e),
            Ok((map, bad_ts, dup, ooo, tail)) => {
                r.records += map.len() as u64;
                let wrong_month = map.keys().filter(|t| crate::timeutil::month_key(**t) != ym).count();
                let mut problems = vec![];
                if tail > 0 { problems.push(format!("{tail} stray byte(s) at the end (torn record; repaired automatically when the service starts)")); }
                if bad_ts > 0 { problems.push(format!("{bad_ts} record(s) with an impossible timestamp")); }
                if dup > 0 { problems.push(format!("{dup} duplicate timestamp(s)")); }
                if ooo > 0 { problems.push(format!("{ooo} out-of-order record(s)")); }
                if wrong_month > 0 { problems.push(format!("{wrong_month} record(s) belonging to another month (clock change?)")); }
                for p in &problems { r.issues.push(format!("{name}: {p}")); }
                if repair && !problems.is_empty() {
                    match write_map(&path, &map, "bin.pre-repair") { Ok(()) => r.repaired.push(name), Err(e) => r.issues.push(format!("repair failed: {e}")) }
                }
            }
        }
    }
    r
}

/// Fold every `.bin` partition of `src` into `dst` (records keyed by timestamp; the record already in `dst` wins).
/// Returns one line per file touched.  `src` is never modified.
pub fn merge_logs(src: &Path, dst: &Path, dry: bool) -> Result<Vec<String>, String> {
    if !src.is_dir() { return Err(format!("{} is not a folder", src.display())); }
    if std::fs::canonicalize(src).ok() == std::fs::canonicalize(dst).ok() { return Err("source and destination are the same folder".into()); }
    let mut out = vec![];
    for (spath, s, ym) in bin_files(src) {
        let rl = s.rec_len();
        let (smap, ..) = read_map(&spath, rl)?;
        let dpath = path_for(dst, s, &ym);
        let mut dmap = if dpath.exists() { read_map(&dpath, rl)?.0 } else { BTreeMap::new() };
        let before = dmap.len();
        for (t, rec) in smap { dmap.entry(t).or_insert(rec); }
        let added = dmap.len() - before;
        out.push(format!("{}: +{} record(s){}", spath.file_name().unwrap().to_string_lossy(), added, if dry { " (dry run)" } else { "" }));
        if added > 0 && !dry {
            std::fs::create_dir_all(dst).map_err(|e| e.to_string())?;
            write_map(&dpath, &dmap, "bin.pre-merge")?;
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn tmp(tag: &str) -> std::path::PathBuf { let d = std::env::temp_dir().join(format!("bt_maint_{tag}_{}", std::process::id())); let _ = std::fs::remove_dir_all(&d); std::fs::create_dir_all(&d).unwrap(); d }
    fn batt(ts: u32) -> [u8; BATT_LEN] { crate::records::BatteryRec { ts, pct: 50, flags: 0 }.encode() }
    fn write(dir: &Path, name: &str, ts: &[u32]) { let mut b = vec![]; for t in ts { b.extend_from_slice(&batt(*t)); } std::fs::write(dir.join(name), b).unwrap(); }

    #[test]
    fn verify_finds_and_repairs() {
        let d = tmp("v");
        let t0 = 1_793_000_000u32; // 2026-10
        let ym = crate::timeutil::month_key(t0);
        let name = format!("battery_{ym}.bin");
        write(&d, &name, &[t0 + 10, t0 + 5, t0 + 5, t0 + 20, 5]);
        let r = verify(&d, false);
        assert!(r.issues.iter().any(|i| i.contains("duplicate")) && r.issues.iter().any(|i| i.contains("out-of-order")) && r.issues.iter().any(|i| i.contains("impossible")));
        let r = verify(&d, true);
        assert_eq!(r.repaired.len(), 1);
        assert!(d.join(format!("battery_{ym}.pre-repair")).exists() || std::fs::read_dir(&d).unwrap().flatten().any(|e| e.file_name().to_string_lossy().contains("pre-repair")));
        assert!(verify(&d, false).issues.is_empty());
    }
    #[test]
    fn merge_keeps_dst_and_never_touches_src() {
        let (s, d) = (tmp("ms"), tmp("md"));
        let t0 = 1_793_000_000u32;
        let ym = crate::timeutil::month_key(t0);
        let name = format!("battery_{ym}.bin");
        write(&s, &name, &[t0 + 1, t0 + 2, t0 + 3]);
        write(&d, &name, &[t0 + 2]);
        let before = std::fs::read(s.join(&name)).unwrap();
        let rep = merge_logs(&s, &d, false).unwrap();
        assert!(rep[0].contains("+2"));
        assert_eq!(std::fs::read(s.join(&name)).unwrap(), before);
        assert_eq!(std::fs::read(d.join(&name)).unwrap().len(), 3 * BATT_LEN);
        assert!(merge_logs(&s, &d, false).unwrap()[0].contains("+0"), "second merge is a no-op");
        assert!(merge_logs(&s, &s, false).is_err());
    }
}
