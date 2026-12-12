//! Time helpers: Unix time, local civil time, month partition names.
//!
//! No chrono dependency.  On Windows the local time zone (including DST) is
//! resolved with `SystemTimeToTzSpecificLocalTime`; on other platforms (used
//! only for the Linux test-suite) a fixed offset from `BT_TZ_OFFSET_SECS`
//! (default 0 = UTC) is used so tests are deterministic.

use std::time::{SystemTime, UNIX_EPOCH};

/// Broken-down civil time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Civil {
    pub year: i32,
    pub month: u32, // 1..=12
    pub day: u32,   // 1..=31
    pub hour: u32,
    pub min: u32,
    pub sec: u32,
}

impl Civil {
    /// `YYYY-MM-DD HH:MM:SS`
    pub fn stamp(&self) -> String {
        format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
            self.year, self.month, self.day, self.hour, self.min, self.sec
        )
    }
    /// `YYYY_MM` — the monthly partition suffix used in file names.
    pub fn ym(&self) -> String {
        format!("{:04}_{:02}", self.year, self.month)
    }
}

/// Current Unix time in seconds (UTC).  Saturates at u32::MAX (year 2106).
pub fn now_unix() -> u32 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs().min(u32::MAX as u64) as u32)
        .unwrap_or(0)
}

/// Days since 1970-01-01 -> (year, month, day).  Howard Hinnant's algorithm.
pub fn civil_from_days(z: i64) -> (i32, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64; // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    ((y + if m <= 2 { 1 } else { 0 }) as i32, m, d)
}

/// (year, month, day) -> days since 1970-01-01.
pub fn days_from_civil(y: i32, m: u32, d: u32) -> i64 {
    let y = y as i64 - if m <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let mp = if m > 2 { m - 3 } else { m + 9 } as u64;
    let doy = (153 * mp + 2) / 5 + d as u64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe as i64 - 719_468
}

/// Civil time for an arbitrary UTC offset in seconds.
pub fn civil_with_offset(ts: u32, offset: i64) -> Civil {
    let t = ts as i64 + offset;
    let days = t.div_euclid(86_400);
    let sod = t.rem_euclid(86_400) as u32;
    let (year, month, day) = civil_from_days(days);
    Civil { year, month, day, hour: sod / 3600, min: (sod % 3600) / 60, sec: sod % 60 }
}

#[cfg(windows)]
pub fn local_civil(ts: u32) -> Civil {
    use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows_sys::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
    // FILETIME = 100 ns ticks since 1601-01-01.  Unix epoch is 11_644_473_600 s later.
    let ticks: u64 = (ts as u64 + 11_644_473_600) * 10_000_000;
    let ft = FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 };
    let mut utc: SYSTEMTIME = unsafe { std::mem::zeroed() };
    let mut loc: SYSTEMTIME = unsafe { std::mem::zeroed() };
    unsafe {
        if FileTimeToSystemTime(&ft, &mut utc) == 0
            || SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc, &mut loc) == 0
        {
            return civil_with_offset(ts, 0);
        }
    }
    Civil {
        year: loc.wYear as i32,
        month: loc.wMonth as u32,
        day: loc.wDay as u32,
        hour: loc.wHour as u32,
        min: loc.wMinute as u32,
        sec: loc.wSecond as u32,
    }
}

#[cfg(not(windows))]
pub fn local_civil(ts: u32) -> Civil {
    let off = std::env::var("BT_TZ_OFFSET_SECS").ok().and_then(|s| s.parse::<i64>().ok()).unwrap_or(0);
    civil_with_offset(ts, off)
}

/// Local wall-clock time → unix seconds (uses the system time zone, including DST, via `local_civil`).
pub fn local_to_unix(y: i32, mo: u32, d: u32, h: u32, mi: u32, se: u32) -> Option<u32> {
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || se > 60 { return None; }
    let naive = days_from_civil(y, mo, d) * 86_400 + (h * 3600 + mi * 60 + se) as i64;
    if !(0..=u32::MAX as i64).contains(&naive) { return None; }
    let mut t = naive;
    for _ in 0..2 {
        let c = local_civil(t.clamp(0, u32::MAX as i64) as u32);
        let shown = days_from_civil(c.year, c.month, c.day) * 86_400 + (c.hour * 3600 + c.min * 60 + c.sec) as i64;
        t += naive - shown;
    }
    (0..=u32::MAX as i64).contains(&t).then_some(t as u32)
}

/// `YYYY_MM` partition suffix for a timestamp (local time).
pub fn month_key(ts: u32) -> String {
    local_civil(ts).ym()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn civil_roundtrip() {
        for &(y, m, d) in &[(1970, 1, 1), (2000, 2, 29), (2026, 11, 7), (2038, 1, 19), (2100, 3, 1)] {
            let days = days_from_civil(y, m, d);
            assert_eq!(civil_from_days(days), (y, m, d));
        }
    }
    #[test]
    fn known_timestamp() {
        // 2026-11-07 00:00:00 UTC = 1_794_009_600
        let c = civil_with_offset(1_794_009_600, 0);
        assert_eq!((c.year, c.month, c.day, c.hour), (2026, 11, 7, 0));
        // +05:30 (IST) rolls the clock but not the date here
        let c = civil_with_offset(1_794_009_600, 19_800);
        assert_eq!((c.hour, c.min), (5, 30));
        // month boundary in local time: 2026-10-31 19:00 UTC is already Nov 1 in IST
        let c = civil_with_offset(1_793_473_200, 19_800);
        assert_eq!(c.ym(), "2026_11");
    }
}
