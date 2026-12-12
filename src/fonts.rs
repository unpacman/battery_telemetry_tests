//! v2.6.1 installed font families, for the dashboard's font pickers (Settings → Appearance & fonts).
//!
//! Windows: the font registrations under HKLM and HKCU `SOFTWARE\Microsoft\Windows NT\CurrentVersion\Fonts` (HKCU holds
//! fonts installed "for me only").  Value names look like `Arial Bold Italic (TrueType)` or `Cambria & Cambria Math
//! (TrueType)`; they are reduced to family names.  Elsewhere (tests): `fc-list : family` when available.
//! Read only; nothing is installed or changed.

const STYLE_WORDS: &[&str] = &["bold", "italic", "oblique", "light", "extralight", "ultralight", "semilight", "demilight", "thin", "hairline",
    "regular", "normal", "book", "medium", "semibold", "demibold", "extrabold", "ultrabold", "heavy", "black", "condensed", "semicondensed",
    "extracondensed", "narrow", "wide", "expanded", "extended", "variable", "roman"];

/// `Arial Bold Italic (TrueType)` → `Arial`; `Cambria & Cambria Math (TrueType)` → [`Cambria`, `Cambria Math`].
pub fn families_from_value(name: &str) -> Vec<String> {
    let base = match name.rfind(" (") { Some(i) if name.ends_with(')') => &name[..i], _ => name };
    base.split(" & ").filter_map(|part| {
        let mut words: Vec<&str> = part.split_whitespace().collect();
        while words.len() > 1 && STYLE_WORDS.contains(&words[words.len() - 1].to_ascii_lowercase().as_str()) { words.pop(); }
        let f = words.join(" ");
        let ok = !f.is_empty() && f.len() <= 64 && f.chars().all(|c| c.is_alphanumeric() || " -_.'&+()".contains(c));
        ok.then_some(f)
    }).collect()
}

pub fn installed() -> Vec<String> {
    let mut v = raw();
    v.sort_by_key(|s| s.to_lowercase());
    v.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
    v.truncate(2000);
    v
}

#[cfg(windows)]
fn raw() -> Vec<String> {
    use windows_sys::Win32::System::Registry::*;
    let mut out = vec![];
    let path: Vec<u16> = "SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion\\Fonts\0".encode_utf16().collect();
    for root in [HKEY_LOCAL_MACHINE, HKEY_CURRENT_USER] {
        unsafe {
            let mut h: HKEY = std::ptr::null_mut();
            if RegOpenKeyExW(root, path.as_ptr(), 0, KEY_READ, &mut h) != 0 { continue; }
            let mut i = 0u32;
            loop {
                let mut buf = [0u16; 512];
                let mut len = buf.len() as u32;
                let r = RegEnumValueW(h, i, buf.as_mut_ptr(), &mut len, std::ptr::null(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut());
                if r != 0 { break; }
                out.extend(families_from_value(&String::from_utf16_lossy(&buf[..len as usize])));
                i += 1;
                if i > 5000 { break; }
            }
            RegCloseKey(h);
        }
    }
    out
}

#[cfg(not(windows))]
fn raw() -> Vec<String> {
    std::process::Command::new("fc-list").args([":", "family"]).output().ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).lines().flat_map(|l| l.split(',').next().map(|s| s.trim().to_string())).filter(|s| !s.is_empty()).collect())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn registry_names_become_families() {
        assert_eq!(families_from_value("Arial Bold Italic (TrueType)"), vec!["Arial"]);
        assert_eq!(families_from_value("Cambria & Cambria Math (TrueType)"), vec!["Cambria", "Cambria Math"]);
        assert_eq!(families_from_value("Segoe UI Semibold (TrueType)"), vec!["Segoe UI"]);
        assert_eq!(families_from_value("Bahnschrift (TrueType)"), vec!["Bahnschrift"]);
        assert_eq!(families_from_value("Nerdgoku Regular (OpenType)"), vec!["Nerdgoku"]);
        assert_eq!(families_from_value("Cascadia Code"), vec!["Cascadia Code"]);
        assert!(families_from_value("bad\"name<script> (TrueType)").is_empty());
    }
}
