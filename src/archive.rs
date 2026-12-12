//! Quarterly archival of CLOSED monthly partitions (replaces compress_logs.py).
//!
//! * The month currently being written is never touched.
//! * Closed months are grouped by calendar quarter → `telemetry_YYYY_Qn.7z`.
//!   By default only *completed* quarters are archived; `--all-closed`
//!   archives every closed month now.
//! * Compression: `7z a -t7z -mx=9 -md=64m -mfb=273 -ms=on` (LZMA2 ultra, solid).
//!   If 7-Zip is not installed it falls back to the `tar.exe` that ships with
//!   Windows 10 (1803+) → `telemetry_YYYY_Qn.tar.xz`.
//! * Integrity: `7z t` (or `tar -tJf`) must exit 0 before anything else happens.
//! * Originals are deleted only when `delete_after_archive = true` AND the test passed.

use crate::config::Config;
use crate::storage::Stream;
use crate::timeutil::{local_civil, now_unix};
use crate::{log_error, log_info, log_warn};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[cfg(windows)]
fn hide(cmd: &mut Command) -> &mut Command {
    use std::os::windows::process::CommandExt;
    cmd.creation_flags(0x0800_0000) // CREATE_NO_WINDOW
}
#[cfg(not(windows))]
fn hide(cmd: &mut Command) -> &mut Command {
    cmd
}

pub fn quarter_of(ym: &str) -> Option<(i32, u32)> {
    let year: i32 = ym.get(0..4)?.parse().ok()?;
    let month: u32 = ym.get(5..7)?.parse().ok()?;
    if !(1..=12).contains(&month) {
        return None;
    }
    Some((year, (month - 1) / 3 + 1))
}

fn candidate_7z(configured: &str) -> Vec<PathBuf> {
    let mut v = Vec::new();
    if !configured.trim().is_empty() {
        v.push(PathBuf::from(configured.trim()));
    }
    for base in ["ProgramFiles", "ProgramFiles(x86)", "ProgramW6432"] {
        if let Ok(p) = std::env::var(base) {
            v.push(Path::new(&p).join("7-Zip").join("7z.exe"));
        }
    }
    v.push(PathBuf::from(r"C:\Program Files\7-Zip\7z.exe"));
    v.push(PathBuf::from(r"C:\Program Files (x86)\7-Zip\7z.exe"));
    // SECURITY: on Windows never run a 7z found via PATH / the current folder (planting risk).
    // Only the configured path and the standard Program Files locations above are trusted.
    #[cfg(not(windows))]
    if let Ok(path) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path) {
            for n in ["7z", "7zz", "7za"] {
                v.push(dir.join(n));
            }
        }
    }
    v
}

pub fn find_7z(configured: &str) -> Option<PathBuf> {
    candidate_7z(configured).into_iter().find(|p| p.is_file())
}

pub struct Group {
    pub label: String, // "2026_Q3"
    pub files: Vec<String>, // bare file names inside log_dir
    pub last_month: (i32, u32),
}

/// Closed-month files grouped by quarter.  `current` = (year, month) in progress.
pub fn plan(dir: &Path, current: (i32, u32), all_closed: bool) -> Vec<Group> {
    let mut groups: std::collections::BTreeMap<(i32, u32), Group> = Default::default();
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            let Some((_, ym)) = Stream::from_filename(&name) else { continue };
            let Some((y, q)) = quarter_of(&ym) else { continue };
            let m: u32 = ym[5..7].parse().unwrap_or(0);
            if (y, m) >= current {
                continue; // active (or future) month: never archive
            }
            let g = groups.entry((y, q)).or_insert_with(|| Group { label: format!("{y:04}_Q{q}"), files: vec![], last_month: (y, 0) });
            g.files.push(name);
            if m > g.last_month.1 {
                g.last_month = (y, m);
            }
        }
    }
    let mut out: Vec<Group> = groups
        .into_values()
        .filter(|g| {
            if all_closed {
                return true;
            }
            // completed quarter: current month is after the quarter's final month
            let (y, q) = quarter_of(&format!("{:04}_{:02}", g.last_month.0, g.last_month.1.max(1))).unwrap();
            let last_month_of_q = q * 3;
            (current.0, current.1) > (y, last_month_of_q)
        })
        .collect();
    for g in &mut out {
        g.files.sort();
    }
    out
}

pub fn run_ok(cmd: &mut Command) -> bool {
    hide(cmd).stdout(Stdio::null()).stderr(Stdio::null()).status().map(|s| s.success()).unwrap_or(false)
}

/// Returns number of groups successfully archived.
pub fn run(cfg: &Config, verbose: bool) -> usize {
    let c = local_civil(now_unix());
    let groups = plan(&cfg.log_dir, (c.year, c.month), false);
    run_groups(cfg, &groups, verbose)
}

pub fn run_groups(cfg: &Config, groups: &[Group], verbose: bool) -> usize {
    if groups.is_empty() {
        if verbose {
            log_info!("Archive: nothing to do (current month is never archived; quarters archive once complete).");
        }
        return 0;
    }
    let _ = std::fs::create_dir_all(&cfg.archive.archive_dir);
    let seven = find_7z(&cfg.archive.seven_zip_path);
    let mut done = 0;
    for g in groups {
        let (ext, label) = if seven.is_some() { ("7z", "7-Zip LZMA2") } else { ("tar.xz", "tar.exe xz (7-Zip not found)") };
        // Absolute: the compressor runs with the log dir as its working directory.
        let archive = std::path::absolute(cfg.archive.archive_dir.join(format!("telemetry_{}.{ext}", g.label)))
            .unwrap_or_else(|_| cfg.archive.archive_dir.join(format!("telemetry_{}.{ext}", g.label)));
        if archive.exists() {
            if verbose {
                log_info!("Archive: {} already exists — skipping {}", archive.display(), g.label);
            }
            continue;
        }
        let orig: u64 = g.files.iter().filter_map(|f| std::fs::metadata(cfg.log_dir.join(f)).ok()).map(|m| m.len()).sum();
        log_info!("Archive: compressing {} file(s) of {} with {label} …", g.files.len(), g.label);
        let ok = match &seven {
            Some(z) => {
                let mut c = Command::new(z);
                c.current_dir(&cfg.log_dir).args(["a", "-t7z", "-mx=9", "-md=64m", "-mfb=273", "-ms=on", "-bso0", "-bsp0", "-y"]);
                c.arg(&archive).args(&g.files);
                run_ok(&mut c) && run_ok(Command::new(z).arg("t").arg(&archive))
            }
            None => {
                let mut c = Command::new(crate::ops::sys_tool("tar"));
                c.current_dir(&cfg.log_dir).arg("-cJf").arg(&archive).args(&g.files);
                run_ok(&mut c) && run_ok(Command::new(crate::ops::sys_tool("tar")).arg("-tJf").arg(&archive))
            }
        };
        if !ok {
            log_error!("[BT-A501] Archive: compression or integrity test FAILED for {} — originals kept", g.label);
            let _ = std::fs::remove_file(&archive);
            continue;
        }
        let size = std::fs::metadata(&archive).map(|m| m.len()).unwrap_or(0);
        log_info!("Archive: {} verified OK — {} KB → {} KB ({:.1}% saved)", archive.display(), orig / 1024, size / 1024,
            100.0 * (1.0 - size as f64 / orig.max(1) as f64));
        if cfg.archive.delete_after_archive {
            for f in &g.files {
                if let Err(e) = std::fs::remove_file(cfg.log_dir.join(f)) {
                    log_warn!("Archive: could not delete {f}: {e}");
                }
            }
            log_info!("Archive: removed {} original file(s) (delete_after_archive = true)", g.files.len());
        }
        done += 1;
    }
    done
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quarters() {
        assert_eq!(quarter_of("2026_01"), Some((2026, 1)));
        assert_eq!(quarter_of("2026_03"), Some((2026, 1)));
        assert_eq!(quarter_of("2026_04"), Some((2026, 2)));
        assert_eq!(quarter_of("2026_12"), Some((2026, 4)));
        assert_eq!(quarter_of("2026_13"), None);
    }

    #[test]
    fn plan_excludes_active_month_and_incomplete_quarters() {
        let d = std::env::temp_dir().join(format!("bt_arch_plan_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        for f in ["battery_2026_07.bin", "plug1_2026_08.bin", "battery_2026_09.bin", "battery_2026_10.bin", "battery_2026_11.bin", "junk.txt"] {
            std::fs::write(d.join(f), b"x").unwrap();
        }
        // It is November 2026: Q3 complete, Q4 (Oct closed, Nov active) not complete.
        let g = plan(&d, (2026, 11), false);
        assert_eq!(g.len(), 1);
        assert_eq!(g[0].label, "2026_Q3");
        assert_eq!(g[0].files, vec!["battery_2026_07.bin", "battery_2026_09.bin", "plug1_2026_08.bin"]);
        // all-closed: Q4's October file is included, November never is
        let g = plan(&d, (2026, 11), true);
        assert_eq!(g.len(), 2);
        assert!(g.iter().all(|x| !x.files.iter().any(|f| f.contains("2026_11"))));
        // in January 2027 Q4 is complete, and includes November
        let g = plan(&d, (2027, 1), false);
        assert_eq!(g.len(), 2);
        assert!(g[1].files.contains(&"battery_2026_11.bin".to_string()));
    }
}
