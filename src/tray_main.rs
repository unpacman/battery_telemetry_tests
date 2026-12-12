//! `battery_tray.exe` — the lightweight per-user taskbar battery applet (PureBattery replacement).
//!
//! WHY A SEPARATE PROGRAM: the monitoring daemon is a Windows service (session 0, starts before
//! login, no UI).  A service cannot own a tray icon, and mixing UI into the daemon meant a UI hang or
//! crash could take monitoring down.  This applet is therefore *purely presentational*:
//!   * reads `status.json` / `alerts.jsonl` from the log directory (files the daemon publishes),
//!   * reads the battery straight from Windows (`GetSystemPowerStatus`) so the icon is fresh even if
//!     the daemon is down,
//!   * never reads `config.ini` (so it never sees a plug key), opens no socket/pipe,
//!   * asks the daemon for things only through `control\control.json` (via `battery_telemetry keepon`).
//! If it crashes nothing else is affected; if the daemon dies the icon shows a warning.
//!
//! EFFICIENCY: event driven.  Battery changes arrive as `WM_POWERBROADCAST` power-setting
//! notifications; a 30 s timer is only a safety net (reads one tiny file).  Icons are re-rendered only
//! when percentage/colour/state changed.  No polling loops, no threads.
//!
//! Per-user settings: `%APPDATA%\BatteryTelemetry\tray.ini` (no secrets) — see `logic::TrayCfg`.
//!
//! Dev helpers (any OS):  `battery_tray --png <pct> <out.png> [--charging]` renders the icon.

#![cfg_attr(windows, windows_subsystem = "windows")]
#![allow(dead_code)]

#[path = "icon.rs"]
mod icon;
#[path = "settings.rs"]
mod settings;
#[path = "status.rs"]
mod status;
#[path = "timeutil.rs"]
mod timeutil;

// ───────────────────────────── pure logic (unit-tested on every OS) ─────────────────────────────
mod logic {
    use super::status::{PlugStatus, Status};

    /// Per-user applet settings (tray.ini).  All values are clamped; unknown keys are ignored.
    #[derive(Debug, Clone, PartialEq)]
    pub struct TrayCfg {
        /// Icon turns red at/below this percentage while discharging.
        pub low_threshold: u8,
        /// Discharging: one notification each time the level falls to one of these (descending).
        pub notify_low: Vec<u8>,
        /// Charging: notify when this level is reached (0 = off).
        pub notify_full: u8,
        /// Notify when the charger is plugged in / removed.
        pub notify_power_change: bool,
        /// Show daemon alerts (plug unreachable, flapping, unclean restart …) as notifications.
        pub notify_alerts: bool,
        pub tooltip_plugs: bool,
        /// hover tooltip shows the charge/discharge rate in mAh/h and W
        pub tooltip_rate: bool,
        /// Font used for the digits in the taskbar icon (any installed font; falls back to a built-in bitmap font).
        pub font: String,
        pub font_bold: bool,
        pub charging_rgb: u32,
        pub discharging_rgb: u32,
        pub low_rgb: u32,
    }
    impl Default for TrayCfg {
        fn default() -> Self {
            TrayCfg { low_threshold: 20, notify_low: vec![20, 10, 5], notify_full: 0, notify_power_change: false, notify_alerts: true, tooltip_plugs: true, tooltip_rate: true, font: "Segoe UI".into(), font_bold: true, charging_rgb: 0x22C55E, discharging_rgb: 0xFFFFFF, low_rgb: 0xEF4444 }
        }
    }

    fn truthy(v: &str) -> Option<bool> {
        match v.trim().to_ascii_lowercase().as_str() {
            "1" | "true" | "yes" | "on" => Some(true),
            "0" | "false" | "no" | "off" => Some(false),
            _ => None,
        }
    }
    fn rgb(v: &str) -> Option<u32> {
        let h = v.trim().trim_start_matches('#');
        if h.len() == 6 { u32::from_str_radix(h, 16).ok() } else { None }
    }

    impl TrayCfg {
        pub fn parse(text: &str) -> TrayCfg {
            Self::parse_onto(TrayCfg::default(), text)
        }
        /// Parse `text` on top of an existing configuration (later lines win).
        pub fn parse_onto(mut c: TrayCfg, text: &str) -> TrayCfg {
            if text.len() > 16 * 1024 { return c; }
            for line in text.lines() {
                let line = line.trim();
                if line.starts_with(';') || line.starts_with('#') || line.starts_with('[') { continue; }
                let Some((k, v)) = line.split_once('=') else { continue };
                let v = v.split(';').next().unwrap_or("").trim();
                match k.trim().to_ascii_lowercase().as_str() {
                    "low_threshold" => if let Ok(n) = v.parse::<u8>() { c.low_threshold = n.clamp(1, 99) },
                    "notify_low" => {
                        let mut l: Vec<u8> = v.split(',').filter_map(|x| x.trim().parse::<u8>().ok()).filter(|n| (1..=99).contains(n)).collect();
                        l.sort_unstable_by(|a, b| b.cmp(a));
                        l.dedup();
                        l.truncate(8);
                        c.notify_low = l;
                    }
                    "notify_full" => if let Ok(n) = v.parse::<u8>() { c.notify_full = if n == 0 { 0 } else { n.clamp(50, 100) } },
                    "notify_power_change" => if let Some(b) = truthy(v) { c.notify_power_change = b },
                    "notify_alerts" => if let Some(b) = truthy(v) { c.notify_alerts = b },
                    "tooltip_plugs" => if let Some(b) = truthy(v) { c.tooltip_plugs = b },
                    "tooltip_rate" => if let Some(b) = truthy(v) { c.tooltip_rate = b },
                    "font" => {
                        let f: String = v.chars().filter(|c| !c.is_control()).take(60).collect();
                        if !f.trim().is_empty() { c.font = f.trim().to_string() }
                    }
                    "font_bold" => if let Some(b) = truthy(v) { c.font_bold = b },
                    "charging_color" => if let Some(x) = rgb(v) { c.charging_rgb = x },
                    "discharging_color" => if let Some(x) = rgb(v) { c.discharging_rgb = x },
                    "low_color" => if let Some(x) = rgb(v) { c.low_rgb = x },
                    _ => {}
                }
            }
            c
        }
        pub fn to_text(&self) -> String {
            let list: Vec<String> = self.notify_low.iter().map(|n| n.to_string()).collect();
            format!(
                "; Battery Telemetry tray applet — per-user settings (no secrets here). Edit and the applet picks it up within 30 s.\r\n[TRAY]\r\n\
low_threshold = {}              ; icon turns red at/below this %% while discharging\r\n\
notify_low = {}            ; notify when the battery falls to each level (comma list, empty = off)\r\n\
notify_full = {}                ; notify when charging reaches this %% (0 = off; 50-100)\r\n\
notify_power_change = {}      ; notify when the charger is plugged in / removed\r\n\
notify_alerts = {}            ; show daemon alerts (plug unreachable, unexpected restart ...)\r\n\
tooltip_plugs = {}            ; show both plugs in the hover tooltip\r\n\
tooltip_rate = {}             ; show the charge/discharge rate (mAh/h and W) in the hover tooltip\r\n\
font = {}      ; digit font: Segoe UI (matches the clock), Bahnschrift, Times New Roman, Book Antiqua, Bookman Old Style ... (any installed font)\r\n\
font_bold = {}                ; bold digits stay legible at 16 px\r\n\
charging_color = {:06X}\r\ndischarging_color = {:06X}\r\nlow_color = {:06X}\r\n",
                self.low_threshold, list.join(","), self.notify_full, self.notify_power_change, self.notify_alerts, self.tooltip_plugs, self.tooltip_rate, self.font, self.font_bold, self.charging_rgb, self.discharging_rgb, self.low_rgb
            ).replace("%%", "%")
        }
    }

    #[derive(Debug, Clone, PartialEq)]
    pub struct Notice {
        pub title: String,
        pub text: String,
        pub urgent: bool,
    }

    /// Decides which battery notifications to raise.  Edge-triggered with hysteresis so a percentage
    /// hovering around a level never spams: each level fires once per discharge and re-arms when the
    /// charge rises 3 points above it (or the charger is connected).
    #[derive(Default)]
    pub struct Notifier {
        prev: Option<(u8, bool)>,
        fired_low: Vec<u8>,
        fired_full: bool,
    }
    impl Notifier {
        pub fn step(&mut self, cfg: &TrayCfg, pct: u8, ac: bool) -> Vec<Notice> {
            let mut out = vec![];
            if pct > 100 { return out; } // unknown
            let prev = self.prev.replace((pct, ac));
            // re-arm
            self.fired_low.retain(|&l| !(ac || pct >= l.saturating_add(3)));
            if !ac || pct + 3 <= cfg.notify_full { self.fired_full = false; }
            let Some((pp, pac)) = prev else { return out }; // first sample: never notify
            if cfg.notify_power_change && pac != ac {
                out.push(Notice { title: if ac { "Charger connected" } else { "Charger removed" }.into(), text: format!("Battery at {pct}%"), urgent: false });
            }
            if !ac {
                // the lowest level crossed on this step (a big drop crossing several levels notifies once)
                let crossed = cfg.notify_low.iter().copied().filter(|&l| pp > l && pct <= l && !self.fired_low.contains(&l)).min();
                if let Some(l) = crossed {
                    for &x in &cfg.notify_low { if x >= l && pct <= x { self.fired_low.push(x); } }
                    out.push(Notice { title: format!("Battery low — {pct}%"), text: if l <= 10 { "Plug in the charger soon.".into() } else { "Consider plugging in the charger.".into() }, urgent: l <= 10 });
                }
            } else if cfg.notify_full > 0 && pct >= cfg.notify_full && pp < cfg.notify_full && !self.fired_full {
                self.fired_full = true;
                out.push(Notice { title: format!("Battery at {pct}%"), text: "Charge target reached.".into(), urgent: false });
            }
            out
        }
    }

    /// Everything the icon/tooltip depends on; equality check avoids pointless redraws.
    #[derive(Debug, Clone, PartialEq, Default)]
    pub struct View {
        pub pct: u8, // >100 = unknown
        pub ac: bool,
        pub charging: bool,
        pub minutes: Option<u32>,
        pub daemon_ok: bool,
        pub tooltip: String,
        pub rgb: u32,
        pub label: String,
        pub font: String,
        pub font_bold: bool,
    }

    fn mins_text(m: u32) -> String {
        if m >= 60 { format!("{} h {:02} min", m / 60, m % 60) } else { format!("{m} min") }
    }

    /// 1820 -> "1,820"
    pub fn thousands(n: i64) -> String {
        let s = n.unsigned_abs().to_string();
        let mut out = String::new();
        for (i, c) in s.chars().enumerate() { if i > 0 && (s.len() - i) % 3 == 0 { out.push(','); } out.push(c); }
        format!("{}{}", if n < 0 { "-" } else { "" }, out)
    }

    fn plug_line(p: &PlugStatus, compact: bool) -> String {
        let name: String = if compact && p.name.chars().count() > 14 { format!("{}…", p.name.chars().take(13).collect::<String>()) } else { p.name.clone() };
        let st = if !p.checked && !p.online { "checking…".to_string() } else if !p.online { "unreachable".to_string() } else {
            match (p.relay, p.power_w) {
                (Some(true), Some(w)) if compact => format!("ON · {w:.0} W"),
                (Some(true), Some(w)) => format!("ON · {w:.1} W"),
                (Some(true), None) => "ON".into(),
                (Some(false), _) => "OFF".into(),
                _ => "?".into(),
            }
        };
        // MANUAL HOLD marker: the user must see at a glance that automatic control is off for this plug
        let st = if p.hold.is_some() { format!("{st} · held") } else { st };
        format!("{name}: {st}")
    }

    /// "+1,820 mAh/h · 21.5 W" (charging positive, discharging negative)
    fn rate_line(d: &super::status::BattDetail, with_watts: bool) -> Option<String> {
        let (mah, mw) = (d.rate_mah()?, d.rate_mw?);
        if mw == 0 { return Some("Idle · 0 mAh/h".into()); }
        let sign = if mah >= 0 { "+" } else { "−" };
        let mut t = format!("{sign}{} mAh/h", thousands(mah.unsigned_abs() as i64));
        if with_watts { t.push_str(&format!(" · {:.1} W", mw.unsigned_abs() as f64 / 1000.0)); }
        Some(t)
    }

    /// v2.6 compact menu header: one line for the battery, one per plug (with V and A, which the 127-character
    /// tooltip cannot hold), one for the laptop draw.  Lines stay short; nothing is repeated.
    pub fn menu_lines(st: Option<&Status>, now: u64, pct: u8, ac: bool, charging: bool, minutes: Option<u32>) -> Vec<String> {
        let mut out = vec![];
        let ok = st.map(|s| !super::status::is_stale(s, now)).unwrap_or(false);
        let detail = st.filter(|_| ok).map(|s| s.detail).unwrap_or_default();
        let mut b = if pct > 100 { "Battery unknown".to_string() } else { format!("{pct} %") };
        if pct <= 100 {
            b.push_str(if charging { " · charging" } else if ac { " · plugged in" } else { " · on battery" });
            let eta = if !ac { minutes.or_else(|| detail.eta_minutes(false)) } else if charging { detail.eta_minutes(true) } else { None };
            if let Some(m) = eta { b.push_str(&format!(" · {} {}", mins_text(m), if charging { "to full" } else { "left" })); }
            if let Some(mw) = detail.rate_mw.filter(|m| *m != 0) { b.push_str(&format!(" · {}{:.1} W", if mw > 0 { "+" } else { "−" }, mw.unsigned_abs() as f64 / 1000.0)); }
        }
        out.push(b);
        let Some(s) = st.filter(|_| ok) else { out.push("Monitoring service not running".into()); return out };
        let flow = &s.flow;
        for p in &s.plugs {
            let name: String = if p.name.chars().count() > 18 { format!("{}…", p.name.chars().take(17).collect::<String>()) } else { p.name.clone() };
            let mut l = format!("{name}: ");
            if !p.checked && !p.online { l.push_str("checking…"); }
            else if !p.online { l.push_str("unreachable"); }
            else {
                l.push_str(match p.relay { Some(true) => "ON", Some(false) => "OFF", None => "?" });
                if let Some(w) = p.power_w { l.push_str(&format!(" · {w:.1} W")); }
                if let Some(v) = p.voltage_v { l.push_str(&format!(" · {v:.0} V")); }
                if let Some(ma) = p.current_ma { l.push_str(&format!(" · {:.2} A", ma as f64 / 1000.0)); }
            }
            if p.hold.is_some() { l.push_str(" · held"); }
            if p.keep_on && matches!(p.always_on.as_str(), "restoring" | "unreachable") { l.push_str(if p.always_on == "restoring" { " · ⚠ restoring" } else { " · ⚠ retrying" }); }
            if p.keep_on { if let Some(o) = flow["others"]["w"].as_f64() { if flow["topology"] == "chain" { l.push_str(&format!(" (other devices ≈ {o:.0} W)")); } } }
            out.push(l);
        }
        if let Some(w) = flow["laptop"]["w"].as_f64() {
            let mut l = format!("Laptop {}{w:.0} W", if flow["laptop"]["kind"] == "estimated" { "≈ " } else { "" });
            let pt = &flow["parts"];
            let mut parts = vec![];
            if let Some(x) = pt["cpu_w"].as_f64() { parts.push(format!("CPU {x:.0} W")); }
            if let Some(x) = pt["gpu_w"].as_f64() { parts.push(format!("GPU {x:.0} W")); }
            if !parts.is_empty() { l.push_str(&format!(" · {}", parts.join(" · "))); }
            out.push(l);
        }
        if s.keep_on_paused_until > now { out.push(format!("Always-On paused for {} more min", (s.keep_on_paused_until - now + 59) / 60)); }
        out
    }

    const TIP_UNITS: usize = 125; // NOTIFYICONDATAW.szTip holds 127 UTF-16 units
    fn units(s: &str) -> usize { s.encode_utf16().count() }

    /// Build the view.  `st` is the daemon status (None/stale ⇒ daemon marked as not running).
    pub fn build_view(cfg: &TrayCfg, pct: u8, ac: bool, charging: bool, minutes: Option<u32>, st: Option<&Status>, now: u64) -> View {
        let daemon_ok = st.map(|s| !super::status::is_stale(s, now)).unwrap_or(false);
        let low = pct <= cfg.low_threshold;
        let rgb = super::icon::pick_color(pct, charging, cfg.low_threshold, cfg.charging_rgb, cfg.discharging_rgb, cfg.low_rgb);
        let detail = st.filter(|_| daemon_ok).map(|s| s.detail).unwrap_or_default();
        let mut head = String::new();
        if pct > 100 { head.push_str("Battery: unknown"); } else {
            head.push_str(&format!("{pct}%"));
            if charging { head.push_str(" · charging") } else if ac { head.push_str(" · plugged in") } else { head.push_str(" · on battery") }
            // Windows only knows the time left while discharging; the daemon's rate gives the time to full too
            let eta = if !ac { minutes.or_else(|| detail.eta_minutes(false)) } else if charging { detail.eta_minutes(true) } else { None };
            if let Some(m) = eta { head.push_str(&format!(" · {} {}", mins_text(m), if charging { "to full" } else { "left" })) }
            if low && !ac { head.push_str(" · LOW") }
        }
        let mut plug_lines: Vec<&PlugStatus> = vec![];
        let mut extra = String::new();
        if daemon_ok && cfg.tooltip_plugs {
            if let Some(s) = st {
                plug_lines = s.plugs.iter().collect();
                if s.keep_on_paused_until > now { extra = "Always-on paused".into(); }
                // v2.4: say so when the Always-On Socket needs attention (the plug lines only show ON/OFF/offline)
                if let Some(p) = s.plugs.iter().find(|p| p.keep_on && matches!(p.always_on.as_str(), "unreachable" | "restoring")) {
                    let what = if p.always_on == "unreachable" { "unreachable, retrying" } else { "being switched back ON" };
                    extra = if extra.is_empty() { format!("⚠ {}: {what}", p.name) } else { format!("{extra} · ⚠ {}: {what}", p.name) };
                }
            }
        }
        let rate = if cfg.tooltip_rate && pct <= 100 { rate_line(&detail, true) } else { None };
        // Fit into the 125-unit tooltip: full text → compact plugs → rate without watts → drop plug lines from the end.
        let assemble = |rate: &Option<String>, compact: bool, nplugs: usize| -> String {
            let mut t = head.clone();
            if !daemon_ok { t.push_str("\n⚠ monitoring service not responding"); return t; }
            if let Some(r) = rate { t.push('\n'); t.push_str(r); }
            for p in plug_lines.iter().take(nplugs) { t.push('\n'); t.push_str(&plug_line(p, compact)); }
            if !extra.is_empty() { t.push('\n'); t.push_str(&extra); }
            t
        };
        let n = plug_lines.len();
        let rate_nw = rate.as_ref().and_then(|_| rate_line(&detail, false));
        let mut t = assemble(&rate, false, n);
        if units(&t) > TIP_UNITS { t = assemble(&rate, true, n); }
        if units(&t) > TIP_UNITS { t = assemble(&rate_nw, true, n); }
        let mut k = n;
        while units(&t) > TIP_UNITS && k > 0 { k -= 1; t = assemble(&rate_nw, true, k); }
        if units(&t) > TIP_UNITS { // last resort: hard cut on a character boundary
            let (mut u, mut cut) = (0, t.len());
            for (i, ch) in t.char_indices() { u += ch.len_utf16(); if u > TIP_UNITS { cut = i; break; } }
            t.truncate(cut);
        }
        View { pct, ac, charging, minutes, daemon_ok, tooltip: t, rgb, label: super::icon::label(pct), font: cfg.font.clone(), font_bold: cfg.font_bold }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        fn n(cfg: &TrayCfg, seq: &[(u8, bool)]) -> Vec<Vec<Notice>> {
            let mut s = Notifier::default();
            seq.iter().map(|&(p, a)| s.step(cfg, p, a)).collect()
        }
        #[test]
        fn defaults_and_parse_clamp() {
            let c = TrayCfg::parse("[TRAY]\nlow_threshold = 0\nnotify_low = 50, 5,5, 200, x, 10 ; c\nnotify_full=30\nnotify_alerts=off\ncharging_color=#00ff00\n");
            assert_eq!(c.low_threshold, 1);
            assert_eq!(c.notify_low, vec![50, 10, 5]);
            assert_eq!(c.notify_full, 50);
            assert!(!c.notify_alerts);
            assert_eq!(c.charging_rgb, 0x00FF00);
            assert_eq!(TrayCfg::parse(&"x".repeat(20000)), TrayCfg::default());
            let f = TrayCfg::parse("font = Book Antiqua\nfont_bold = off\n");
            assert_eq!((f.font.as_str(), f.font_bold), ("Book Antiqua", false));
            assert_eq!(TrayCfg::parse("font =   \n").font, "Segoe UI", "blank font keeps the default");
            assert!(TrayCfg::parse(&format!("font = {}\n", "A".repeat(500))).font.len() <= 60);
            assert_eq!(TrayCfg::parse(&TrayCfg::default().to_text()), TrayCfg::default(), "to_text round-trips");
        }
        #[test]
        fn low_levels_fire_once_and_rearm() {
            let c = TrayCfg::default();
            let r = n(&c, &[(30, false), (21, false), (20, false), (19, false), (20, false), (19, false), (10, false), (9, false)]);
            let fired: Vec<usize> = r.iter().enumerate().filter(|(_, v)| !v.is_empty()).map(|(i, _)| i).collect();
            assert_eq!(fired, vec![2, 6], "20% once (no spam when hovering), 10% once");
            assert!(r[6][0].urgent && !r[2][0].urgent);
        }
        #[test]
        fn big_drop_notifies_once_and_charger_rearms() {
            let c = TrayCfg::default();
            let r = n(&c, &[(30, false), (4, false), (3, false), (50, true), (30, false), (19, false)]);
            assert_eq!(r.iter().filter(|v| !v.is_empty()).count(), 2, "one for the big drop, one after re-arm: {r:?}");
            assert!(!r[1].is_empty() && !r[5].is_empty());
        }
        #[test]
        fn first_sample_never_notifies_and_unknown_ignored() {
            let c = TrayCfg::default();
            assert!(n(&c, &[(3, false)])[0].is_empty());
            assert!(n(&c, &[(50, false), (255, false), (50, false)]).iter().all(|v| v.is_empty()));
        }
        #[test]
        fn full_and_power_change() {
            let mut c = TrayCfg::default(); c.notify_full = 80; c.notify_power_change = true;
            let r = n(&c, &[(70, false), (71, true), (79, true), (80, true), (81, true), (60, false), (60, true), (80, true)]);
            let titles: Vec<String> = r.iter().flatten().map(|x| x.title.clone()).collect();
            assert_eq!(titles, vec!["Charger connected", "Battery at 80%", "Charger removed", "Charger connected", "Battery at 80%"]);
        }
        #[test]
        fn tooltip_shows_rate_eta_and_checking_state() {
            let c = TrayCfg::default();
            let mut s = Status { ts: 1000, ..Default::default() };
            s.battery_valid = true;
            s.detail = super::super::status::BattDetail { rate_mw: Some(21_500), voltage_mv: Some(12_100), cap_mwh: Some(30_000), full_mwh: Some(40_000), design_mwh: Some(50_000), cycles: None };
            s.plugs = vec![PlugStatus { index: 1, name: "Laptop Charger".into(), online: true, checked: true, relay: Some(true), power_w: Some(76.5), ..Default::default() },
                           PlugStatus { index: 2, name: "Always-On Socket".into(), online: true, checked: true, relay: Some(true), power_w: Some(125.0), ..Default::default() }];
            let v = build_view(&c, 51, true, true, None, Some(&s), 1010);
            assert!(v.tooltip.starts_with("51% · charging · 28 min to full\n+1,777 mAh/h · 21.5 W\n"), "{}", v.tooltip);
            assert!(v.tooltip.contains("Laptop Charger: ON") && v.tooltip.contains("Always-On Socket: ON"), "both plugs survive: {}", v.tooltip);
            assert!(v.tooltip.encode_utf16().count() <= 125, "{} units", v.tooltip.encode_utf16().count());
            // discharging: negative sign, time left from the rate when Windows gives none
            s.detail.rate_mw = Some(-15_000);
            let v = build_view(&c, 60, false, false, None, Some(&s), 1010);
            assert!(v.tooltip.contains("on battery · 2 h 00 min left") && v.tooltip.contains("−1,240 mAh/h · 15.0 W"), "{}", v.tooltip);
            // rate line can be switched off; plugs not yet polled say "checking…"
            let mut c2 = c.clone(); c2.tooltip_rate = false;
            assert!(!build_view(&c2, 60, false, false, None, Some(&s), 1010).tooltip.contains("mAh"));
            s.plugs[1] = PlugStatus { index: 2, name: "Always-On Socket".into(), online: false, checked: false, ..Default::default() };
            let v = build_view(&c, 60, false, false, None, Some(&s), 1010);
            assert!(v.tooltip.contains("Always-On Socket: checking…") && !v.tooltip.contains("unreachable"), "{}", v.tooltip);
            // stale daemon: no rate, no plugs
            let v = build_view(&c, 60, false, false, None, Some(&s), 99999);
            assert!(!v.tooltip.contains("mAh") && v.tooltip.contains("not responding"));
            assert_eq!(thousands(1820), "1,820"); assert_eq!(thousands(-5), "-5"); assert_eq!(thousands(1_234_567), "1,234,567");
            // very long names still fit
            s.plugs[0].name = "A very long plug name here".into(); s.plugs[1] = PlugStatus { index: 2, name: "Another really long plug name".into(), online: true, checked: true, relay: Some(true), power_w: Some(1234.5), ..Default::default() };
            assert!(build_view(&c, 60, true, true, None, Some(&s), 1010).tooltip.encode_utf16().count() <= 125);
        }
        #[test]
    fn menu_lines_show_volts_amps_others_and_laptop() {
        let now = 1_800_000_000u64;
        let mut s = Status { ts: now, battery_valid: true, pct: 60, ac: true, charging: true, ..Default::default() };
        s.detail.rate_mw = Some(23_100);
        s.plugs = vec![PlugStatus { index: 1, name: "Laptop Charger".into(), online: true, checked: true, relay: Some(true), power_w: Some(85.3), voltage_v: Some(254.0), current_ma: Some(387), ..Default::default() },
                       PlugStatus { index: 2, name: "Always-On Socket".into(), online: true, checked: true, relay: Some(true), power_w: Some(144.6), voltage_v: Some(251.0), current_ma: Some(675), keep_on: true, always_on: "on".into(), ..Default::default() }];
        s.flow = serde_json::json!({"topology":"chain","others":{"w":59.3},"laptop":{"w":52.0,"kind":"estimated"},"parts":{"cpu_w":20.0,"gpu_w":8.0}});
        let l = menu_lines(Some(&s), now, 60, true, true, None);
        assert!(l[0].starts_with("60 % · charging") && l[0].contains("+23.1 W"), "{l:?}");
        assert_eq!(l[1], "Laptop Charger: ON · 85.3 W · 254 V · 0.39 A");
        assert!(l[2].contains("144.6 W · 251 V · 0.68 A") && l[2].contains("other devices ≈ 59 W"), "{l:?}");
        assert_eq!(l[3], "Laptop ≈ 52 W · CPU 20 W · GPU 8 W");
        assert!(l.iter().all(|x| x.chars().count() <= 80));
        let none = menu_lines(None, now, 60, false, false, None);
        assert_eq!(none[1], "Monitoring service not running");
    }

    #[test]
        fn tooltip_flags_always_on_socket_trouble() {
            let mut s = Status::default();
            s.ts = 1000;
            s.plugs = vec![PlugStatus { index: 1, name: "Charger".into(), online: true, checked: true, relay: Some(true), ..Default::default() },
                           PlugStatus { index: 2, name: "Always-On Socket".into(), online: false, checked: true, keep_on: true, always_on: "unreachable".into(), ..Default::default() }];
            let v = build_view(&TrayCfg::default(), 60, true, true, None, Some(&s), 1010);
            assert!(v.tooltip.contains("unreachable, retrying") && v.tooltip.encode_utf16().count() <= 125, "{}", v.tooltip);
            s.plugs[1].always_on = "on".into(); s.plugs[1].online = true; s.plugs[1].relay = Some(true);
            assert!(!build_view(&TrayCfg::default(), 60, true, true, None, Some(&s), 1010).tooltip.contains("⚠"), "quiet when protected");
        }
        #[test]
        fn tooltip_fits_and_flags_dead_daemon() {
            let mut s = Status::default();
            s.ts = 1000;
            s.plugs = vec![PlugStatus { index: 1, name: "Charger".into(), online: true, checked: true, relay: Some(true), power_w: Some(41.2), ..Default::default() }, PlugStatus { index: 2, name: "Always-On Socket".into(), online: false, checked: true, ..Default::default() }];
            let c = TrayCfg::default();
            let v = build_view(&c, 17, false, false, Some(95), Some(&s), 1010);
            assert!(v.daemon_ok && v.tooltip.contains("17% · on battery · 1 h 35 min left · LOW") && v.tooltip.contains("Charger: ON · 41.2 W") && v.tooltip.contains("Always-On Socket: unreachable"), "{}", v.tooltip);
            assert_eq!(v.rgb, c.low_rgb);
            let d = build_view(&c, 90, true, true, None, Some(&s), 5000);
            assert!(!d.daemon_ok && d.tooltip.contains("not responding") && !d.tooltip.contains("Charger:"));
            let mut long = s.clone(); long.plugs[0].name = "é".repeat(200);
            assert!(build_view(&c, 50, false, false, None, Some(&long), 1010).tooltip.encode_utf16().count() <= 125);
            assert_eq!(build_view(&c, 255, false, false, None, None, 0).tooltip, "Battery: unknown\n⚠ monitoring service not responding");
        }
    }
}

// ───────────────────────────── settings links from the dashboard ─────────────────────────────
/// Handler logic of the `batterytelemetry://apply?...` links that the dashboard's Settings tab opens
/// (`battery_tray.exe --apply "<url>" --data <log dir>`).  Pure std code so it is unit-tested on every OS.
///
/// Flow: parse the link -> prove the page could read `live.js` (secret nonce) -> apply the per-user `TRAY.*`
/// keys to tray.ini right here -> hand every other key to the daemon through
/// `control/settings_request.json` (the daemon validates again and owns config.ini).  Nothing is trusted
/// from the link except values that pass `settings::validate`.
pub mod apply {
    use super::logic::TrayCfg;
    use super::settings;
    use std::path::Path;

    #[derive(Debug, Default, PartialEq)]
    pub struct Outcome {
        pub tray_keys: usize,
        pub daemon_keys: usize,
    }

    /// The per-run token the daemon published in live.js (None if the daemon is not running / file missing).
    pub fn read_nonce(data_dir: &Path) -> Option<String> {
        let t = std::fs::read_to_string(data_dir.join("live.js")).ok()?;
        let body = t.trim().strip_prefix("window.BT_LIVE=")?.trim_end_matches(';');
        let v: serde_json::Value = serde_json::from_str(body).ok()?;
        v.get("nonce")?.as_str().map(|s| s.to_string())
    }

    fn write_atomic(path: &Path, text: &str) -> Result<(), String> {
        if let Some(d) = path.parent() { let _ = std::fs::create_dir_all(d); }
        let tmp = path.with_extension("tmp");
        std::fs::write(&tmp, text).map_err(|e| format!("{}: {e}", path.display()))?;
        std::fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()))
    }

    /// Apply the validated TRAY.* sets on top of the current tray.ini; returns the new text.
    pub fn apply_tray(old_text: &str, sets: &[(String, String)]) -> Result<String, String> {
        let mut cfg = TrayCfg::parse(old_text);
        for (k, v) in sets {
            let norm = settings::validate(k, v)?;
            let key = k.trim()[5..].to_ascii_lowercase(); // strip "TRAY."
            cfg = TrayCfg::parse_onto(cfg, &format!("{key} = {norm}\n"));
        }
        Ok(cfg.to_text())
    }

    pub fn handle(url: &str, data_dir: &Path, ini_path: &Path, now: u64) -> Result<Outcome, String> {
        let req = settings::parse_url(url)?;
        let nonce = read_nonce(data_dir).ok_or("the monitoring service is not running (no live.js) - start it first")?;
        if req.nonce != nonce {
            return Err("security token does not match - reload the dashboard page and press Apply again".into());
        }
        let (tray, daemon): (Vec<_>, Vec<_>) = req.sets.iter().cloned().partition(|(k, _)| settings::is_tray(k));
        // validate EVERYTHING first so a bad value changes nothing at all
        for (k, v) in req.sets.iter() { settings::validate(k, v)?; }
        let mut out = Outcome::default();
        if !tray.is_empty() {
            let old = std::fs::read_to_string(ini_path).unwrap_or_default();
            write_atomic(ini_path, &apply_tray(&old, &tray)?)?;
            out.tray_keys = tray.len();
        }
        if !daemon.is_empty() {
            let doc = serde_json::json!({ "n": nonce, "id": req.id, "ts": now, "set": daemon.iter().map(|(k, v)| serde_json::json!([k, v])).collect::<Vec<_>>() });
            write_atomic(&data_dir.join("control").join("settings_request.json"), &doc.to_string())?;
            out.daemon_keys = daemon.len();
        }
        Ok(out)
    }

    /// Validates an action link (nonce) and performs the pure-file part (`PollNow` drops `control/poll_now.req`, which the
    /// engine's fast lane consumes).  The caller (tray_gui) performs the UI part (menu / editor / folder).
    pub fn handle_action(url: &str, data_dir: &Path) -> Option<Result<settings::Action, String>> {
        let parsed = settings::parse_action(url)?;
        Some((|| {
            let (n, act) = parsed?;
            let nonce = read_nonce(data_dir).ok_or("the monitoring service is not running (no live.js) - start it first")?;
            if n != nonce { return Err("security token does not match - reload the dashboard page and try again".to_string()); }
            if act == settings::Action::PollNow { write_atomic(&data_dir.join("control").join("poll_now.req"), "1")?; }
            if let settings::Action::Telemetry(i) = act {
                let name = settings::HW_JOBS.get(i as usize).ok_or("unknown laptop-telemetry job")?;
                write_atomic(&data_dir.join("control").join("hw_job.req"), name)?;
            }
            if let settings::Action::Health(i) = act {
                let name = settings::HEALTH_TESTS.get(i as usize).ok_or("unknown battery-health test")?;
                write_atomic(&data_dir.join("control").join("health_test.req"), name)?;
            }
            Ok(act)
        })())
    }

    /// Publish the applet's current settings for the dashboard (`control/tray_live.js`).  Errors are ignored:
    /// the dashboard then simply shows defaults for the taskbar-applet section.
    pub fn publish_live(data_dir: &Path, c: &TrayCfg, now: u64) {
        let list: Vec<String> = c.notify_low.iter().map(|n| n.to_string()).collect();
        let doc = serde_json::json!({ "ts": now, "settings": {
            "TRAY.low_threshold": c.low_threshold.to_string(), "TRAY.notify_low": list.join(","), "TRAY.notify_full": c.notify_full.to_string(),
            "TRAY.notify_power_change": c.notify_power_change.to_string(), "TRAY.notify_alerts": c.notify_alerts.to_string(),
            "TRAY.tooltip_plugs": c.tooltip_plugs.to_string(), "TRAY.tooltip_rate": c.tooltip_rate.to_string(), "TRAY.font": c.font, "TRAY.font_bold": c.font_bold.to_string(),
            "TRAY.charging_color": format!("#{:06X}", c.charging_rgb), "TRAY.discharging_color": format!("#{:06X}", c.discharging_rgb), "TRAY.low_color": format!("#{:06X}", c.low_rgb) } });
        let _ = write_atomic(&data_dir.join("control").join("tray_live.js"), &format!("window.BT_TRAY={};\n", doc.to_string().replace('\u{2028}', "\\u2028").replace('\u{2029}', "\\u2029")));
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        fn dirs(tag: &str) -> std::path::PathBuf {
            let d = std::env::temp_dir().join(format!("bt_apply_{tag}_{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&d); std::fs::create_dir_all(&d).unwrap(); d
        }
        const N: &str = "0123456789abcdef0123456789abcdef";
        fn live(d: &Path) { std::fs::write(d.join("live.js"), format!("window.BT_LIVE={{\"v\":1,\"nonce\":\"{N}\"}};\n")).unwrap(); }
        fn url(n: &str, sets: &[&str]) -> String { format!("batterytelemetry://apply?n={n}&id=5{}", sets.iter().map(|s| format!("&s={}", s.replace('=', "%3D").replace(' ', "%20"))).collect::<String>()) }
        #[test]
        fn tray_keys_go_to_tray_ini_daemon_keys_to_request_file() {
            let d = dirs("ok"); live(&d); let ini = d.join("appdata").join("tray.ini");
            let o = handle(&url(N, &["TRAY.font=Book Antiqua", "TRAY.low_threshold=33", "SMART_CHARGING_AUTOMATION.turn_off_above=80"]), &d, &ini, 100).unwrap();
            assert_eq!(o, Outcome { tray_keys: 2, daemon_keys: 1 });
            let c = TrayCfg::parse(&std::fs::read_to_string(&ini).unwrap());
            assert_eq!((c.font.as_str(), c.low_threshold), ("Book Antiqua", 33));
            let r: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(d.join("control").join("settings_request.json")).unwrap()).unwrap();
            assert_eq!(r["n"], N); assert_eq!(r["id"], 5); assert_eq!(r["set"][0][0], "SMART_CHARGING_AUTOMATION.turn_off_above");
            publish_live(&d, &c, 7);
            let t = std::fs::read_to_string(d.join("control").join("tray_live.js")).unwrap();
            assert!(t.starts_with("window.BT_TRAY=") && t.contains("Book Antiqua") && t.contains("#22C55E"));
        }
        #[test]
        fn refusals_change_nothing() {
            let d = dirs("bad"); let ini = d.join("tray.ini");
            assert!(handle(&url(N, &["TRAY.font=X"]), &d, &ini, 1).is_err(), "no live.js: service not running");
            live(&d);
            assert!(handle(&url("ffffffffffffffffffffffff", &["TRAY.font=X"]), &d, &ini, 1).is_err(), "wrong nonce");
            assert!(handle(&url(N, &["TRAY.font=X", "TRAY.low_threshold=500"]), &d, &ini, 1).is_err(), "one bad value rejects all");
            assert!(handle(&url(N, &["SMART_PLUG_1.local_key=evil"]), &d, &ini, 1).is_err());
            assert!(handle("https://evil.example/?n=1", &d, &ini, 1).is_err());
            assert!(!ini.exists() && !d.join("control").join("settings_request.json").exists(), "nothing written");
        }
    }
}

// ───────────────────────────── Windows shell glue ─────────────────────────────
#[cfg(windows)]
#[path = "tray_gui.rs"]
mod gui;

#[cfg(windows)]
fn main() {
    gui::run();
}

#[cfg(not(windows))]
fn main() {
    // Development helper on non-Windows hosts: icon preview.
    let a: Vec<String> = std::env::args().collect();
    if a.get(1).map(String::as_str) == Some("--png") && a.len() >= 4 {
        let pct: u8 = a[2].parse().unwrap_or(50);
        let cfg = logic::TrayCfg::default();
        let rgb = icon::pick_color(pct, a.iter().any(|x| x == "--charging"), cfg.low_threshold, cfg.charging_rgb, cfg.discharging_rgb, cfg.low_rgb);
        let px = icon::render(&icon::label(pct), rgb, 32);
        let _ = icon::write_png(std::path::Path::new(&a[3]), &px, 32, 32, 8, 0x202020);
        return;
    }
    eprintln!("battery_tray is a Windows applet (use --png <pct> <out.png> to preview the icon).");
}
