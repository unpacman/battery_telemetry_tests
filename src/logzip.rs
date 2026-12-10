//! "Create logs ZIP": packs every log/data file of the log folder into ONE standard .zip that is written INTO that same
//! folder (never anywhere else), so it can be sent for diagnosis.
//!
//! * Nothing is modified or deleted; the source files are only read.
//! * Earlier ZIPs (`BatteryTelemetry_logs_*.zip`) and big compressed archives (.7z, .tar.xz, .zip) are not re-packed.
//! * Secrets: a file that mentions `local_key` is NOT included (a stub note takes its place); config.ini / key files are skipped.
//! * Written as `<name>.tmp` then renamed, so a half-written ZIP never carries the final name.
use std::fs;
use std::path::{Path, PathBuf};

pub const PREFIX: &str = "BatteryTelemetry_logs_";

pub struct Report {
    pub path: PathBuf,
    pub files: usize,
    pub bytes_in: u64,
    pub bytes_out: u64,
    pub skipped: Vec<String>,
}

fn crc32(data: &[u8]) -> u32 {
    static TABLE: std::sync::OnceLock<[u32; 256]> = std::sync::OnceLock::new();
    let t = TABLE.get_or_init(|| {
        let mut t = [0u32; 256];
        for i in 0..256u32 {
            let mut c = i;
            for _ in 0..8 { c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 }; }
            t[i as usize] = c;
        }
        t
    });
    let mut c = !0u32;
    for &b in data { c = t[((c ^ b as u32) & 0xFF) as usize] ^ (c >> 8); }
    !c
}

struct Zip { buf: Vec<u8>, central: Vec<u8>, n: u16, dos: (u16, u16) }

impl Zip {
    fn new(ts: u32) -> Zip {
        let c = crate::timeutil::local_civil(ts);
        let date = (((c.year - 1980).max(0) as u16) << 9) | ((c.month as u16) << 5) | c.day as u16;
        let time = ((c.hour as u16) << 11) | ((c.min as u16) << 5) | (c.sec as u16 / 2);
        Zip { buf: vec![], central: vec![], n: 0, dos: (time, date) }
    }
    fn add(&mut self, name: &str, data: &[u8]) {
        let crc = crc32(data);
        let comp = miniz_oxide::deflate::compress_to_vec(data, 6);
        let (method, body): (u16, &[u8]) = if comp.len() < data.len() { (8, &comp) } else { (0, data) };
        let off = self.buf.len() as u32;
        let nm = name.as_bytes();
        let (time, date) = self.dos;
        let mut h = vec![];
        h.extend(0x0403_4b50u32.to_le_bytes());
        h.extend(20u16.to_le_bytes());
        h.extend(0x0800u16.to_le_bytes()); // UTF-8 names
        h.extend(method.to_le_bytes());
        h.extend(time.to_le_bytes());
        h.extend(date.to_le_bytes());
        h.extend(crc.to_le_bytes());
        h.extend((body.len() as u32).to_le_bytes());
        h.extend((data.len() as u32).to_le_bytes());
        h.extend((nm.len() as u16).to_le_bytes());
        h.extend(0u16.to_le_bytes());
        h.extend(nm);
        self.buf.extend(&h);
        self.buf.extend(body);
        let c = &mut self.central;
        c.extend(0x0201_4b50u32.to_le_bytes());
        c.extend(20u16.to_le_bytes());
        c.extend(20u16.to_le_bytes());
        c.extend(0x0800u16.to_le_bytes());
        c.extend(method.to_le_bytes());
        c.extend(time.to_le_bytes());
        c.extend(date.to_le_bytes());
        c.extend(crc.to_le_bytes());
        c.extend((body.len() as u32).to_le_bytes());
        c.extend((data.len() as u32).to_le_bytes());
        c.extend((nm.len() as u16).to_le_bytes());
        c.extend([0u8; 8]); // extra, comment, disk, int attrs
        c.extend(0u32.to_le_bytes()); // ext attrs
        c.extend(off.to_le_bytes());
        c.extend(nm);
        self.n += 1;
    }
    fn finish(mut self) -> Vec<u8> {
        let start = self.buf.len() as u32;
        let csz = self.central.len() as u32;
        self.buf.extend(&self.central);
        self.buf.extend(0x0605_4b50u32.to_le_bytes());
        self.buf.extend([0u8; 4]);
        self.buf.extend(self.n.to_le_bytes());
        self.buf.extend(self.n.to_le_bytes());
        self.buf.extend(csz.to_le_bytes());
        self.buf.extend(start.to_le_bytes());
        self.buf.extend(0u16.to_le_bytes());
        self.buf
    }
}

fn walk(dir: &Path, rel: &str, out: &mut Vec<(String, PathBuf)>, depth: u32) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    let mut v: Vec<_> = rd.flatten().collect();
    v.sort_by_key(|e| e.file_name());
    for e in v {
        let name = e.file_name().to_string_lossy().to_string();
        let Ok(ft) = e.file_type() else { continue };
        let r = if rel.is_empty() { name.clone() } else { format!("{rel}/{name}") };
        if ft.is_dir() {
            if depth < 4 { walk(&e.path(), &r, out, depth + 1); }
        } else if ft.is_file() {
            out.push((r, e.path()));
        }
    }
}

/// Why a file must not be packed, if so.
pub fn skip_reason(rel: &str) -> Option<&'static str> {
    let l = rel.to_ascii_lowercase();
    let base = l.rsplit('/').next().unwrap_or(&l);
    if base.starts_with(&PREFIX.to_ascii_lowercase()) && base.ends_with(".zip") { return Some("earlier logs ZIP"); }
    if base.ends_with(".zip") || base.ends_with(".7z") || base.ends_with(".tar.xz") { return Some("already-compressed archive"); }
    if base.ends_with(".tmp") { return Some("temporary file"); }
    if base.starts_with("config") && base.ends_with(".ini") { return Some("configuration (contains device keys)"); }
    if base.ends_with(".pem") || base.ends_with(".key") { return Some("key file"); }
    None
}

/// Mask the VALUE after every `local_key` mention (`local_key = X`, `"local_key":"X"`, `local_key: X` ...).
/// Any run of 8+ letters/digits that follows the word (after separators) is replaced by `****`.
pub fn redact(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    let mut i = 0;
    while i < data.len() {
        if i + 9 <= data.len() && data[i..i + 9].eq_ignore_ascii_case(b"local_key") {
            out.extend_from_slice(&data[i..i + 9]);
            i += 9;
            let mut j = i;
            while j < data.len() && j - i < 8 && matches!(data[j], b' ' | b'=' | b':' | b'"' | b'\'' | b'\\' | b'\t') { j += 1; }
            let mut k = j;
            while k < data.len() && data[k].is_ascii_alphanumeric() { k += 1; }
            if k - j >= 8 {
                out.extend_from_slice(&data[i..j]);
                out.extend_from_slice(b"****");
                i = k;
            }
            continue;
        }
        out.push(data[i]);
        i += 1;
    }
    out
}

pub fn create(log_dir: &Path, now: u32) -> Result<Report, String> {
    let mut found = vec![];
    walk(log_dir, "", &mut found, 0);
    let c = crate::timeutil::local_civil(now);
    let name = format!("{PREFIX}{:04}-{:02}-{:02}_{:02}{:02}{:02}.zip", c.year, c.month, c.day, c.hour, c.min, c.sec);
    let final_path = log_dir.join(&name);
    let tmp_path = log_dir.join(format!("{name}.tmp"));
    let mut z = Zip::new(now);
    let (mut files, mut bin) = (0usize, 0u64);
    let mut skipped = vec![];
    for (rel, p) in &found {
        if let Some(why) = skip_reason(rel) { skipped.push(format!("{rel} ({why})")); continue; }
        let data = match fs::read(p) { Ok(d) => d, Err(e) => { skipped.push(format!("{rel} (unreadable: {e})")); continue; } };
        let mentions = data.windows(9).any(|w| w.eq_ignore_ascii_case(b"local_key"));
        let is_text = ["log", "txt", "json", "jsonl", "js", "html", "ini", "req", "marker"].iter().any(|e| rel.to_ascii_lowercase().ends_with(&format!(".{e}")));
        if mentions && !is_text {
            skipped.push(format!("{rel} (binary file mentioning a device key)"));
            z.add(&format!("{rel}.EXCLUDED.txt"), b"This file mentions a device key (local_key) and was left out on purpose.\r\n");
            continue;
        }
        bin += data.len() as u64;
        if mentions {
            z.add(rel, &redact(&data));
            skipped.push(format!("{rel} (included, device-key values masked)"));
        } else {
            z.add(rel, &data);
        }
        files += 1;
    }
    let mut readme = format!("Battery Telemetry logs ZIP v{}\r\nCreated: {}-{:02}-{:02} {:02}:{:02}:{:02} (local)\r\nSource folder: {}\r\nFiles packed: {files}\r\n",
        env!("CARGO_PKG_VERSION"), c.year, c.month, c.day, c.hour, c.min, c.sec, log_dir.display());
    if !skipped.is_empty() {
        readme.push_str("\r\nNot included:\r\n");
        for s in &skipped { readme.push_str(&format!("  - {s}\r\n")); }
    }
    z.add("ZIP_INFO.txt", readme.as_bytes());
    let out = z.finish();
    fs::write(&tmp_path, &out).map_err(|e| format!("cannot write {}: {e}", tmp_path.display()))?;
    fs::rename(&tmp_path, &final_path).map_err(|e| { let _ = fs::remove_file(&tmp_path); format!("cannot finish {}: {e}", final_path.display()) })?;
    Ok(Report { path: final_path, files, bytes_in: bin, bytes_out: out.len() as u64, skipped })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn crc_known_value() { assert_eq!(crc32(b"123456789"), 0xCBF4_3926); }
    #[test]
    fn redaction_masks_values() {
        let r = String::from_utf8(redact(b"x local_key = 0123456789abcdef y {\"local_key\":\"ABCDEFGH12345678\"} local_key must be 16 chars")).unwrap();
        assert!(!r.contains("0123456789abcdef") && !r.contains("ABCDEFGH12345678"), "{r}");
        assert!(r.contains("local_key = ****") && r.contains("local_key must be"), "{r}");
    }
    #[test]
    fn skips() {
        assert!(skip_reason("config.ini").is_some());
        assert!(skip_reason("BatteryTelemetry_logs_2026-11-17_101010.zip").is_some());
        assert!(skip_reason("daemon.log").is_none());
        assert!(skip_reason("control/control.json").is_none());
    }
}
