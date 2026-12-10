//! Robustness ("fuzz") tests for every parser that touches untrusted or user-edited input:
//! config.ini, the config editor, binary records, month files, the logger and the icon renderer.
//! Deterministic (seeded) so failures are reproducible.  Run: `cargo test fuzz`.

use crate::{cfgedit, config::Config, logger, records::*, storage::*};
// The tray icon renderer now belongs to the applet binary; it is compiled into the tests so it stays fuzzed.
#[path = "icon.rs"]
#[allow(dead_code)]
mod icon;
use std::path::Path;

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
    fn text(&mut self, n: usize) -> String {
        const A: &[&str] = &["[", "]", "=", ";", "#", "\n", "\r\n", " ", "enabled", "true", "SMART_PLUG_1", "ip_address", "192.168.1.1", "local_key", "turn_on_below", "75", "-1", "999999999999999999999", "x", "é", "\0", "<", "SMART_CHARGING_AUTOMATION", "polling_interval_seconds", "0", "log_directory", "../../..", "C:\\", "\u{202e}"];
        (0..n).map(|_| A[self.below(A.len() as u64) as usize]).collect()
    }
}

#[test]
fn config_parser_never_panics_on_junk() {
    let mut r = Rng(0xC0FFEE);
    for _ in 0..20_000 {
        let n = r.below(60) as usize;
        let t = r.text(n);
        let _ = Config::from_text(&t, Path::new("c.ini"));
    }
    // raw bytes lossily decoded, as read_to_string would reject invalid UTF-8 earlier
    for _ in 0..2_000 {
        let b: Vec<u8> = (0..r.below(200)).map(|_| r.next() as u8).collect();
        let _ = Config::from_text(&String::from_utf8_lossy(&b), Path::new("c.ini"));
    }
}

#[test]
fn config_extremes_are_clamped_not_trusted() {
    let t = "[DAEMON]\npolling_interval_seconds=0\nflush_interval_minutes=99999999\nplug_poll_budget_ms=1\n[SMART_PLUG_1]\nenabled=true\nip_address=127.0.0.1\nport=99999\ndevice_id=a\nlocal_key=0123456789abcdef\ntimeout_seconds=-5\nvoltage_scale=99\n";
    let c = Config::from_text(t, Path::new("c.ini")).unwrap();
    assert!(c.poll_secs >= 1 && c.poll_secs <= 3600);
    assert!(c.plug_poll_budget_ms >= 500);
    assert!(c.plugs[0].timeout_ms >= 200 && c.plugs[0].timeout_ms <= 30_000);
    assert!(c.plugs[0].voltage_scale <= 6);
}

#[test]
fn config_editor_never_panics_and_roundtrips() {
    let mut r = Rng(1234);
    for _ in 0..10_000 {
        let n = r.below(40) as usize;
        let t = r.text(n);
        let s = r.text(2).replace(['\n', '\r', '[', ']', '=', ';', '#'], "");
        let k = r.text(2).replace(['\n', '\r', '[', ']', '=', ';', '#'], "");
        let out = cfgedit::set_key(&t, &s, &k, "v");
        // idempotent: applying the same edit again changes nothing further
        assert_eq!(cfgedit::set_key(&out, &s, &k, "v"), out.clone().replace("\r\n\r\n", "\r\n\r\n"), "not idempotent for {t:?} {s:?} {k:?}");
    }
}

#[test]
fn record_decoders_accept_any_bytes() {
    let mut r = Rng(77);
    for _ in 0..50_000 {
        let n = r.below(40) as usize;
        let b: Vec<u8> = (0..n).map(|_| r.next() as u8).collect();
        let _ = BatteryRec::decode(&b);
        let _ = PlugRec::decode(&b);
    }
    // any 16 bytes decode and re-encode to the same bytes (no lossy fields)
    for _ in 0..10_000 {
        let b: Vec<u8> = (0..16).map(|_| r.next() as u8).collect();
        let p = PlugRec::decode(&b).unwrap();
        assert_eq!(p.encode()[..15], b[..15]); // byte 15 is reserved (always written as 0)
    }
}

#[test]
fn storage_survives_wild_timestamps_and_stays_aligned() {
    let d = std::env::temp_dir().join(format!("bt_fuzz_store_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    let mut st = Storage::new(&d).unwrap();
    let mut r = Rng(31337);
    for _ in 0..3_000 {
        // clock jumping backwards/forwards across the whole u32 range, 0 and u32::MAX included
        let ts = match r.below(6) { 0 => 0, 1 => u32::MAX, _ => r.next() as u32 };
        let in_range = (MIN_VALID_TS..=MAX_VALID_TS).contains(&ts);
        let a = st.append(Stream::Battery, ts, &BatteryRec { ts, pct: r.next() as u8, flags: r.next() as u8 }.encode());
        assert_eq!(a.is_ok(), in_range, "out-of-range clock {ts} must be refused, in-range accepted");
        let _ = st.append(Stream::Plug1, ts, &PlugRec::offline(ts, r.next() % 2 == 0).encode());
    }
    st.close();
    for e in std::fs::read_dir(&d).unwrap() {
        let p = e.unwrap().path();
        let n = std::fs::metadata(&p).unwrap().len();
        let name = p.file_name().unwrap().to_string_lossy().to_string();
        if let Some((s, _)) = Stream::from_filename(&name) {
            assert_eq!(n % s.rec_len() as u64, 0, "{name} misaligned");
        }
    }
    assert!(std::fs::read_dir(&d).unwrap().count() <= 2 * 961, "files only for months inside 2020-2100");
}

#[test]
fn heal_handles_any_tail() {
    let d = std::env::temp_dir().join(format!("bt_fuzz_heal_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    let mut r = Rng(8);
    for i in 0..200 {
        let p = d.join(format!("x{i}.bin"));
        let n = r.below(100) as usize;
        std::fs::write(&p, (0..n).map(|_| r.next() as u8).collect::<Vec<u8>>()).unwrap();
        heal_file(&p, 16).unwrap();
        assert_eq!(std::fs::metadata(&p).unwrap().len() % 16, 0);
    }
}

#[test]
fn logger_flattens_hostile_text() {
    let mut r = Rng(3);
    for _ in 0..5_000 {
        let n = r.below(50) as usize;
        let s = r.text(n);
        let out = logger::sanitize(&s);
        assert!(!out.contains('\n') && !out.contains('\r') && !out.contains('\0'));
    }
}

#[test]
fn icon_renderer_handles_all_values_and_sizes() {
    for pct in 0..=255u8 {
        for size in [16usize, 20, 24, 32, 48, 64] {
            let px = icon::render(&icon::label(pct), 0x22C55E, size);
            assert_eq!(px.len(), size * size);
        }
    }
}
