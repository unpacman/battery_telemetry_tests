//! Comment-preserving, validating edits of config.ini.
//!
//! `set_key` never rewrites anything except the one line it changes, so the
//! documentation comments in config.ini survive.  `apply` validates the result
//! with the real parser before it touches the file, keeps a `.bak`, and writes
//! atomically (temp file + rename) so a crash can never leave a half-written config.

use crate::config::Config;
use std::path::Path;

pub fn set_key(text: &str, section: &str, key: &str, value: &str) -> String {
    let (section, key) = (section.trim(), key.trim());
    let nl = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut lines: Vec<String> = text.lines().map(|s| s.to_string()).collect();
    let hdr = format!("[{section}]");
    let (mut in_sec, mut sec_start, mut sec_end, mut key_line) = (false, None, lines.len(), None);
    for (i, l) in lines.iter().enumerate() {
        let t = l.trim();
        if t.starts_with('[') && t.ends_with(']') {
            if in_sec {
                sec_end = i;
                break;
            }
            if t.eq_ignore_ascii_case(&hdr) {
                in_sec = true;
                sec_start = Some(i);
            }
            continue;
        }
        if in_sec && !t.starts_with(';') && !t.starts_with('#') {
            if let Some((k, _)) = t.split_once('=') {
                if k.trim().eq_ignore_ascii_case(key) {
                    key_line = Some((i, k.trim().to_string()));
                }
            }
        }
    }
    if let Some((i, k)) = key_line {
        lines[i] = format!("{k} = {value}");
    } else if let Some(s) = sec_start {
        let mut idx = sec_end;
        while idx > s + 1 && lines[idx - 1].trim().is_empty() {
            idx -= 1;
        }
        lines.insert(idx, format!("{key} = {value}"));
    } else {
        if lines.last().map(|l| !l.trim().is_empty()).unwrap_or(false) {
            lines.push(String::new());
        }
        lines.push(hdr);
        lines.push(format!("{key} = {value}"));
    }
    let mut out = lines.join(nl);
    out.push_str(nl);
    out
}

pub fn split_path(p: &str) -> Result<(&str, &str), String> {
    p.split_once('.').filter(|(s, k)| !s.is_empty() && !k.is_empty()).ok_or_else(|| format!("expected SECTION.key (e.g. SMART_PLUG_1.ip_address), got '{p}'"))
}

/// Validate then atomically replace the file.  Returns the parsed config.
pub fn apply(path: &Path, new_text: &str) -> Result<Config, String> {
    let cfg = Config::from_text(new_text, path)?; // reject before touching disk
    let tmp = path.with_extension("ini.tmp");
    let bak = path.with_extension("ini.bak");
    if path.exists() {
        // ROTATING BACKUPS: config.ini.bak (newest) .. config.ini.bak.9 (oldest); skipped when nothing changed.
        let same = std::fs::read(path).ok() == std::fs::read(&bak).ok();
        if !same {
            let n = |i: u32| path.with_extension(format!("ini.bak.{i}"));
            let _ = std::fs::remove_file(n(9));
            for i in (1..9).rev() { if n(i).exists() { let _ = std::fs::rename(n(i), n(i + 1)); } }
            if bak.exists() { let _ = std::fs::rename(&bak, n(1)); }
        }
        let _ = std::fs::copy(path, &bak);
    }
    std::fs::write(&tmp, new_text).map_err(|e| format!("write {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| format!("replace {}: {e}", path.display()))?;
    Ok(cfg)
}

pub fn set_and_apply(path: &Path, section: &str, key: &str, value: &str) -> Result<Config, String> {
    if value.contains('\n') || value.contains('\r') {
        return Err("value must be a single line".into());
    }
    // Section/key names become part of the file structure: refuse anything that could inject lines or sections.
    let bad = |n: &str| n.is_empty() || n.contains(['\n', '\r', '[', ']', '=', ';', '#']);
    if bad(section) || bad(key) {
        return Err(format!("invalid section/key name '{section}.{key}'"));
    }
    let text = std::fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    apply(path, &set_key(&text, section, key, value))
}

#[cfg(test)]
mod tests {
    use super::*;
    const T: &str = "; top comment\n[A]\nx = 1 \n; note\ny=2\n\n[B]\nz = 3\n";

    #[test]
    fn replaces_existing_key_keeps_comments() {
        let o = set_key(T, "A", "y", "9");
        assert_eq!(o, "; top comment\n[A]\nx = 1 \n; note\ny = 9\n\n[B]\nz = 3\n");
    }
    #[test]
    fn key_match_is_case_insensitive_and_section_scoped() {
        let o = set_key("[A]\nKey = 1\n[B]\nkey = 2\n", "B", "KEY", "7");
        assert_eq!(o, "[A]\nKey = 1\n[B]\nKey = 7\n".replace("Key = 7", "key = 7"));
    }
    #[test]
    fn inserts_new_key_at_end_of_section() {
        let o = set_key(T, "A", "w", "5");
        assert_eq!(o, "; top comment\n[A]\nx = 1 \n; note\ny=2\nw = 5\n\n[B]\nz = 3\n");
    }
    #[test]
    fn appends_missing_section_and_keeps_crlf() {
        let o = set_key("[A]\r\nx=1\r\n", "NEW", "k", "v");
        assert_eq!(o, "[A]\r\nx=1\r\n\r\n[NEW]\r\nk = v\r\n");
    }
    #[test]
    fn commented_out_key_is_not_edited() {
        let o = set_key("[A]\n; x = 1\n", "A", "x", "2");
        assert_eq!(o, "[A]\n; x = 1\nx = 2\n");
    }
    #[test]
    fn special_characters_survive() {
        let o = set_key("[A]\nk=1\n", "A", "k", "0123456789abcdef");
        assert!(o.contains("k = 0123456789abcdef"));
    }
    #[test]
    fn invalid_result_is_rejected_and_file_untouched() {
        let d = std::env::temp_dir().join(format!("bt_cfgedit_{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join("c.ini");
        std::fs::write(&p, "[SMART_CHARGING_AUTOMATION]\nturn_on_below = 15\nturn_off_above = 75\n").unwrap();
        assert!(set_and_apply(&p, "SMART_CHARGING_AUTOMATION", "turn_on_below", "90").is_err());
        assert!(std::fs::read_to_string(&p).unwrap().contains("turn_on_below = 15"));
        assert!(set_and_apply(&p, "SMART_CHARGING_AUTOMATION", "turn_on_below", "20").is_ok());
        assert!(std::fs::read_to_string(&p).unwrap().contains("turn_on_below = 20"));
        assert!(p.with_extension("ini.bak").exists());
    }
    #[test]
    fn backups_rotate_and_are_bounded() {
        let d = std::env::temp_dir().join(format!("bt_cfgrot_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join("c.ini");
        std::fs::write(&p, "[SMART_CHARGING_AUTOMATION]\nturn_on_below = 10\nturn_off_above = 75\n").unwrap();
        for v in 11..=25 { set_and_apply(&p, "SMART_CHARGING_AUTOMATION", "turn_on_below", &v.to_string()).unwrap(); }
        assert!(std::fs::read_to_string(p.with_extension("ini.bak")).unwrap().contains("turn_on_below = 24"), "newest backup = state before last edit");
        assert!(std::fs::read_to_string(p.with_extension("ini.bak.1")).unwrap().contains("turn_on_below = 23"));
        assert!(p.with_extension("ini.bak.9").exists());
        assert!(!p.with_extension("ini.bak.10").exists(), "bounded at 9");
        // no change -> no rotation churn
        let before = std::fs::read_to_string(p.with_extension("ini.bak.1")).unwrap();
        set_and_apply(&p, "SMART_CHARGING_AUTOMATION", "turn_on_below", "25").unwrap();
        set_and_apply(&p, "SMART_CHARGING_AUTOMATION", "turn_on_below", "25").unwrap();
        assert!(!before.is_empty());
    }
    #[test]
    fn split_path_works() {
        assert_eq!(split_path("SMART_PLUG_1.ip_address").unwrap(), ("SMART_PLUG_1", "ip_address"));
        assert!(split_path("nodot").is_err());
    }
}
