//! Append-only monthly binary partitions with crash self-healing.
//!
//! Files: `<logdir>/battery_YYYY_MM.bin`, `plug1_YYYY_MM.bin`, `plug2_YYYY_MM.bin`.
//!
//! * Records are written with a single `write_all` per record on a file opened
//!   in append mode — a power cut can only ever leave one truncated tail record.
//! * Before the first append to any file (and at daemon start for every file)
//!   the size is checked against the record length; a partial tail is cut off.
//! * `sync_all()` (FlushFileBuffers) runs every `flush_interval` (default 5 min)
//!   rather than per record: SSD-friendly, bounded loss window.
//! * Month rollover is decided from the *record timestamp* in local time, so a
//!   record never lands in the wrong file even if a poll straddles midnight.

use crate::records::{BATT_LEN, PLUG_LEN};
use crate::timeutil::month_key;
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// Records stamped outside this window are refused (see `Storage::append`).
pub const MIN_VALID_TS: u32 = 1_577_836_800; // 2020-01-01
pub const MAX_VALID_TS: u32 = 4_102_444_800; // 2100-01-01

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stream {
    Battery,
    Plug1,
    Plug2,
}

impl Stream {
    pub const ALL: [Stream; 3] = [Stream::Battery, Stream::Plug1, Stream::Plug2];
    pub fn prefix(self) -> &'static str {
        match self {
            Stream::Battery => "battery",
            Stream::Plug1 => "plug1",
            Stream::Plug2 => "plug2",
        }
    }
    pub fn rec_len(self) -> usize {
        match self {
            Stream::Battery => BATT_LEN,
            _ => PLUG_LEN,
        }
    }
    fn idx(self) -> usize {
        match self {
            Stream::Battery => 0,
            Stream::Plug1 => 1,
            Stream::Plug2 => 2,
        }
    }
    pub fn plug(n: u8) -> Stream {
        if n == 2 { Stream::Plug2 } else { Stream::Plug1 }
    }
    pub fn from_filename(name: &str) -> Option<(Stream, String)> {
        // battery_2026_11.bin
        let stem = name.strip_suffix(".bin")?;
        for s in Stream::ALL {
            if let Some(rest) = stem.strip_prefix(s.prefix()).and_then(|r| r.strip_prefix('_')) {
                let b = rest.as_bytes();
                if b.len() == 7 && b[4] == b'_' && rest.chars().enumerate().all(|(i, c)| i == 4 || c.is_ascii_digit()) {
                    return Some((s, rest.to_string()));
                }
            }
        }
        None
    }
}

pub fn path_for(dir: &Path, s: Stream, ym: &str) -> PathBuf {
    dir.join(format!("{}_{}.bin", s.prefix(), ym))
}

struct Open {
    ym: String,
    file: File,
}

pub struct Storage {
    dir: PathBuf,
    open: [Option<Open>; 3],
    dirty: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Healed {
    pub file: String,
    pub dropped_bytes: u64,
}

/// Truncate `path` down to a whole number of records.  Returns bytes dropped.
pub fn heal_file(path: &Path, rec_len: usize) -> io::Result<u64> {
    let len = std::fs::metadata(path)?.len();
    let rem = len % rec_len as u64;
    if rem != 0 {
        let f = OpenOptions::new().write(true).open(path)?;
        f.set_len(len - rem)?;
        f.sync_all()?;
    }
    Ok(rem)
}

impl Storage {
    pub fn new(dir: &Path) -> io::Result<Storage> {
        std::fs::create_dir_all(dir)?;
        Ok(Storage { dir: dir.to_path_buf(), open: [None, None, None], dirty: false })
    }

    /// Startup self-healing over every partition in the directory.
    pub fn heal_all(&self) -> Vec<Healed> {
        let mut out = Vec::new();
        if let Ok(rd) = std::fs::read_dir(&self.dir) {
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().to_string();
                if let Some((s, _)) = Stream::from_filename(&name) {
                    if let Ok(d) = heal_file(&e.path(), s.rec_len()) {
                        if d != 0 {
                            out.push(Healed { file: name, dropped_bytes: d });
                        }
                    }
                }
            }
        }
        out
    }

    fn ensure_open(&mut self, s: Stream, ym: &str) -> io::Result<&mut File> {
        let i = s.idx();
        let need_open = match &self.open[i] {
            Some(o) => o.ym != ym,
            None => true,
        };
        if need_open {
            if let Some(old) = self.open[i].take() {
                let _ = old.file.sync_all(); // finish the previous month durably
            }
            let path = path_for(&self.dir, s, ym);
            if path.exists() {
                let _ = heal_file(&path, s.rec_len());
            }
            let file = OpenOptions::new().create(true).append(true).open(&path)?;
            self.open[i] = Some(Open { ym: ym.to_string(), file });
        }
        Ok(&mut self.open[i].as_mut().unwrap().file)
    }

    /// Append one encoded record whose timestamp is `ts`.
    pub fn append(&mut self, s: Stream, ts: u32, rec: &[u8]) -> io::Result<()> {
        debug_assert_eq!(rec.len(), s.rec_len());
        // FAILSAFE (dead RTC battery → clock says 2000-01-01 until NTP syncs; or a wild clock jump):
        // never create bogus month files like battery_1970_01.bin.  The caller logs [BT-W703] (rate-limited).
        if !(MIN_VALID_TS..=MAX_VALID_TS).contains(&ts) {
            return Err(io::Error::new(io::ErrorKind::InvalidData, format!("[BT-W703] system clock reads {ts} (outside 2020–2100) — record skipped")));
        }
        let ym = month_key(ts);
        let i = s.idx();
        let f = self.ensure_open(s, &ym)?;
        if let Err(e) = f.write_all(rec) {
            // A failed/partial write (disk full, quota) may leave a torn record.  Drop the handle so the
            // next append re-opens the file and `heal_file` truncates to a whole record — otherwise one
            // short write would misalign every later record.
            if let Some(o) = self.open[i].take() {
                let p = path_for(&self.dir, s, &o.ym);
                drop(o);
                let _ = heal_file(&p, s.rec_len());
            }
            return Err(e);
        }
        self.dirty = true;
        Ok(())
    }

    /// fsync every open file (no-op if nothing was written since last sync).
    pub fn sync_all(&mut self) {
        if !self.dirty {
            return;
        }
        for o in self.open.iter().flatten() {
            let _ = o.file.sync_data();
        }
        self.dirty = false;
    }

    pub fn close(&mut self) {
        self.sync_all();
        self.open = [None, None, None];
    }
}

impl Drop for Storage {
    fn drop(&mut self) {
        self.sync_all();
    }
}

/// Read every whole record from a partition file.
pub fn read_records(path: &Path, rec_len: usize) -> io::Result<Vec<Vec<u8>>> {
    let data = std::fs::read(path)?;
    Ok(data.chunks_exact(rec_len).map(|c| c.to_vec()).collect())
}

/// All months (sorted) that have a file for the given stream.
pub fn list_months(dir: &Path, s: Stream) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| Stream::from_filename(&e.file_name().to_string_lossy()))
        .filter(|(st, _)| *st == s)
        .map(|(_, m)| m)
        .collect();
    v.sort();
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::records::*;

    fn tmpdir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("bt_storage_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn filename_parsing() {
        assert_eq!(Stream::from_filename("battery_2026_11.bin"), Some((Stream::Battery, "2026_11".into())));
        assert_eq!(Stream::from_filename("plug2_2025_01.bin"), Some((Stream::Plug2, "2025_01".into())));
        assert_eq!(Stream::from_filename("plug3_2025_01.bin"), None);
        assert_eq!(Stream::from_filename("battery_2026_1.bin"), None);
        assert_eq!(Stream::from_filename("battery_2026_11.bin.bak"), None);
    }

    #[test]
    fn append_and_read_back() {
        let d = tmpdir("rw");
        let mut st = Storage::new(&d).unwrap();
        let ts = 1_794_009_600; // 2026-11-07 UTC
        for i in 0..5u32 {
            let r = BatteryRec { ts: ts + i * 30, pct: 50 + i as u8, flags: BF_AC };
            st.append(Stream::Battery, r.ts, &r.encode()).unwrap();
        }
        st.sync_all();
        let p = path_for(&d, Stream::Battery, "2026_11");
        let recs = read_records(&p, BATT_LEN).unwrap();
        assert_eq!(recs.len(), 5);
        assert_eq!(BatteryRec::decode(&recs[4]).unwrap().pct, 54);
        assert_eq!(std::fs::metadata(&p).unwrap().len(), 30);
    }

    #[test]
    fn month_rollover_uses_record_timestamp() {
        let d = tmpdir("roll");
        let mut st = Storage::new(&d).unwrap();
        let oct = 1_793_404_800; // 2026-10-31 00:00:00 UTC
        let nov = 1_793_491_200 + 3600; // 2026-11-01 01:00:00 UTC
        let a = BatteryRec { ts: oct, pct: 1, flags: 0 };
        let b = BatteryRec { ts: nov, pct: 2, flags: 0 };
        st.append(Stream::Battery, a.ts, &a.encode()).unwrap();
        st.append(Stream::Battery, b.ts, &b.encode()).unwrap();
        st.close();
        assert_eq!(std::fs::metadata(path_for(&d, Stream::Battery, "2026_10")).unwrap().len(), 6);
        assert_eq!(std::fs::metadata(path_for(&d, Stream::Battery, "2026_11")).unwrap().len(), 6);
        assert_eq!(list_months(&d, Stream::Battery), vec!["2026_10", "2026_11"]);
    }

    #[test]
    fn self_heal_truncates_partial_tail() {
        let d = tmpdir("heal");
        let bp = path_for(&d, Stream::Battery, "2026_11");
        let pp = path_for(&d, Stream::Plug1, "2026_11");
        std::fs::write(&bp, vec![1u8; 6 * 10 + 4]).unwrap(); // 4 stray bytes
        std::fs::write(&pp, vec![2u8; 16 * 5 + 7]).unwrap(); // 7 stray bytes
        let st = Storage::new(&d).unwrap();
        let mut healed = st.heal_all();
        healed.sort_by(|a, b| a.file.cmp(&b.file));
        assert_eq!(healed, vec![
            Healed { file: "battery_2026_11.bin".into(), dropped_bytes: 4 },
            Healed { file: "plug1_2026_11.bin".into(), dropped_bytes: 7 },
        ]);
        assert_eq!(std::fs::metadata(&bp).unwrap().len(), 60);
        assert_eq!(std::fs::metadata(&pp).unwrap().len(), 80);
        assert!(st.heal_all().is_empty());
    }

    #[test]
    fn append_after_partial_tail_realigns() {
        // A crash left 3 stray bytes; the next daemon run must not append after them.
        let d = tmpdir("realign");
        let p = path_for(&d, Stream::Battery, "2026_11");
        std::fs::write(&p, vec![9u8; 6 * 2 + 3]).unwrap();
        let mut st = Storage::new(&d).unwrap();
        let r = BatteryRec { ts: 1_794_009_600, pct: 77, flags: 1 };
        st.append(Stream::Battery, r.ts, &r.encode()).unwrap();
        st.close();
        let recs = read_records(&p, 6).unwrap();
        assert_eq!(recs.len(), 3);
        assert_eq!(BatteryRec::decode(&recs[2]).unwrap().pct, 77);
        assert_eq!(std::fs::metadata(&p).unwrap().len() % 6, 0);
    }
}
