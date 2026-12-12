//! The whitelist of settings that the dashboard "Settings" tab may change, with strict validators.
//!
//! WHY A WHITELIST: the dashboard is a local web page.  Pressing "Apply" opens a `batterytelemetry://apply?...`
//! link, which Windows hands to `battery_tray.exe --apply`.  Any web page could open such a link, so
//! (1) every request must carry the secret per-run `nonce` that only the local `live.js` file contains,
//! (2) only the keys below can be changed - never plug IPs/keys/ids, never file paths, never anything that
//! executes code or deletes data (`seven_zip_path`, `delete_after_archive`, `log_directory` are NOT here) -
//! and (3) every value is range-checked, then the whole config is re-validated by the real parser before it is
//! written.  Compiled into both binaries (std only).

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Kind {
    Bool,
    Int(i64, i64),
    /// 0 (= off) or a whole number within the range
    IntZeroOr(i64, i64),
    Float(f64, f64),
    Enum(&'static [&'static str]),
    Text(usize),
    /// font family name (letters, digits, space - _ . ' & + ( )), empty = default
    Font(usize),
    Color,
    /// comma separated list of whole numbers within the range, at most N entries
    IntList(i64, i64, usize),
}

#[derive(Debug, Clone, Copy)]
pub struct Def {
    /// `SECTION.key` for config.ini; `TRAY.key` for the per-user tray.ini
    pub key: &'static str,
    pub kind: Kind,
    pub default: &'static str,
}

const fn d(key: &'static str, kind: Kind, default: &'static str) -> Def { Def { key, kind, default } }

pub const DEFS: &[Def] = &[
    d("DAEMON.polling_interval_seconds", Kind::Int(5, 3600), "30"),
    d("DAEMON.flush_interval_minutes", Kind::Int(0, 60), "5"),
    d("DAEMON.status_log_interval_minutes", Kind::Int(0, 1440), "5"),
    d("DAEMON.low_disk_space_mb", Kind::Int(0, 10_000_000), "500"),
    d("DAEMON.log_level", Kind::Enum(&["info", "debug"]), "info"),
    d("DAEMON.plug_poll_budget_ms", Kind::Int(500, 20000), "4000"),
    d("SMART_CHARGING_AUTOMATION.enabled", Kind::Bool, "true"),
    d("SMART_CHARGING_AUTOMATION.turn_on_below", Kind::Int(1, 99), "15"),
    d("SMART_CHARGING_AUTOMATION.turn_off_above", Kind::Int(2, 100), "75"),
    d("SMART_CHARGING_AUTOMATION.emergency_on_below", Kind::Int(0, 20), "5"),
    d("SMART_CHARGING_AUTOMATION.min_switch_interval_seconds", Kind::Int(10, 3600), "60"),
    d("SMART_CHARGING_AUTOMATION.off_on_suspend", Kind::Bool, "true"),
    d("SMART_CHARGING_AUTOMATION.notify_on_failure", Kind::Bool, "true"),
    d("SMART_PLUG_1.name", Kind::Text(40), "Laptop Charger"),
    d("SMART_PLUG_1.poll_seconds", Kind::Int(0, 3600), "0"),
    d("SMART_PLUG_2.name", Kind::Text(40), "Always-On Socket"),
    d("SMART_PLUG_2.poll_seconds", Kind::Int(0, 3600), "60"),
    d("SMART_PLUG_2.keep_on", Kind::Bool, "true"),
    d("NETWORK.wait_for_lan", Kind::Bool, "true"),
    d("NETWORK.max_wait_seconds", Kind::Int(10, 900), "180"),
    d("NETWORK.auto_repair", Kind::Bool, "true"),
    d("BACKFILL.enabled", Kind::Bool, "true"),
    d("BACKFILL.min_gap_seconds", Kind::Int(60, 86400), "180"),
    d("BACKFILL.max_age_days", Kind::Int(1, 365), "30"),
    d("BACKFILL.auto_fetch", Kind::Bool, "true"),
    d("NETWORK.plug_rescue", Kind::Bool, "true"),
    d("NETWORK.rescue_alias", Kind::Bool, "true"),
    d("VISUALIZER.currency_symbol", Kind::Text(4), "₹"),
    d("VISUALIZER.cost_per_kwh", Kind::Float(0.0, 10000.0), "7.5"),
    d("VISUALIZER.auto_launch_browser", Kind::Bool, "true"),
    d("VISUALIZER.live_updates", Kind::Bool, "true"),
    d("VISUALIZER.live_interval_seconds", Kind::Int(2, 300), "5"),
    d("VISUALIZER.theme", Kind::Enum(&["auto", "dark", "light"]), "auto"),
    d("VISUALIZER.accent", Kind::Enum(&["off", "subtle", "full"]), "subtle"),
    // v2.6.1 fonts per part of the dashboard (empty = built-in default)
    d("VISUALIZER.font_ui", Kind::Font(64), ""),
    d("VISUALIZER.font_headings", Kind::Font(64), ""),
    d("VISUALIZER.font_numbers", Kind::Font(64), ""),
    d("VISUALIZER.font_mono", Kind::Font(64), ""),
    d("VISUALIZER.font_charts", Kind::Font(64), ""),
    d("VISUALIZER.default_range", Kind::Enum(&["1h", "6h", "24h", "7d", "30d", "all"]), "24h"),
    d("ARCHIVAL.auto_archive", Kind::Bool, "true"),
    d("TELEMETRY.topology", Kind::Enum(&["chain", "separate"]), "chain"),
    d("TELEMETRY.charger_efficiency", Kind::Float(0.5, 1.0), "0.88"),
    d("TELEMETRY.native_gpu", Kind::Enum(&["auto", "on", "off"]), "auto"),
    d("TELEMETRY.native_cpu", Kind::Bool, "true"),
    d("TELEMETRY.auto_collect", Kind::Bool, "true"),
    d("TELEMETRY.archive_ohm", Kind::Bool, "false"),
    d("TELEMETRY.archive_after_days", Kind::Int(32, 3650), "45"),
    // --- manual plug holds: PSEUDO-keys, never written to config.ini; the daemon routes them to
    //     control\control.json (see control.rs).  "auto" = automatic, on/off = hold the plug in that state.
    d("CONTROL.plug1_hold", Kind::Enum(&["auto", "on", "off"]), "auto"),
    d("CONTROL.plug2_hold", Kind::Enum(&["auto", "on", "off"]), "auto"),
    // --- per-user taskbar applet (tray.ini) ---
    d("TRAY.low_threshold", Kind::Int(1, 99), "20"),
    d("TRAY.notify_low", Kind::IntList(1, 99, 8), "20,10,5"),
    d("TRAY.notify_full", Kind::IntZeroOr(50, 100), "0"),
    d("TRAY.notify_power_change", Kind::Bool, "false"),
    d("TRAY.notify_alerts", Kind::Bool, "true"),
    d("TRAY.tooltip_plugs", Kind::Bool, "true"),
    d("TRAY.tooltip_rate", Kind::Bool, "true"),
    d("TRAY.font", Kind::Text(60), "Segoe UI"),
    d("TRAY.font_bold", Kind::Bool, "true"),
    d("TRAY.charging_color", Kind::Color, "#22C55E"),
    d("TRAY.discharging_color", Kind::Color, "#FFFFFF"),
    d("TRAY.low_color", Kind::Color, "#EF4444"),
];

pub fn find(key: &str) -> Option<&'static Def> {
    DEFS.iter().find(|x| x.key.eq_ignore_ascii_case(key.trim()))
}
/// Pseudo-settings that go to control.json instead of config.ini.
pub fn is_control(key: &str) -> bool { key.trim().len() > 8 && key.trim()[..8].eq_ignore_ascii_case("CONTROL.") }
pub fn is_tray(key: &str) -> bool { key.trim().len() > 5 && key.trim()[..5].eq_ignore_ascii_case("TRAY.") }

/// Validate + normalise one value.  Err = human-readable reason.
pub fn validate(key: &str, value: &str) -> Result<String, String> {
    let def = find(key).ok_or_else(|| format!("'{}' is not a changeable setting", key.chars().take(60).collect::<String>()))?;
    let v = value.trim();
    if v.chars().any(|c| c.is_control()) { return Err(format!("{}: control characters are not allowed", def.key)); }
    match def.kind {
        Kind::Bool => match v.to_ascii_lowercase().as_str() {
            "1" | "true" | "yes" | "on" => Ok("true".into()),
            "0" | "false" | "no" | "off" => Ok("false".into()),
            _ => Err(format!("{}: expected on/off", def.key)),
        },
        Kind::Int(lo, hi) => {
            let n: i64 = v.parse().map_err(|_| format!("{}: '{}' is not a whole number", def.key, v.chars().take(20).collect::<String>()))?;
            if n < lo || n > hi { Err(format!("{}: must be between {lo} and {hi}", def.key)) } else { Ok(n.to_string()) }
        }
        Kind::IntZeroOr(lo, hi) => {
            let n: i64 = v.parse().map_err(|_| format!("{}: '{}' is not a whole number", def.key, v.chars().take(20).collect::<String>()))?;
            if n != 0 && (n < lo || n > hi) { Err(format!("{}: 0 (off) or between {lo} and {hi}", def.key)) } else { Ok(n.to_string()) }
        }
        Kind::Float(lo, hi) => {
            let n: f64 = v.parse().map_err(|_| format!("{}: '{}' is not a number", def.key, v.chars().take(20).collect::<String>()))?;
            if !n.is_finite() || n < lo || n > hi { Err(format!("{}: must be between {lo} and {hi}", def.key)) } else { Ok(format!("{}", (n * 10000.0).round() / 10000.0)) }
        }
        Kind::Enum(opts) => opts.iter().find(|o| o.eq_ignore_ascii_case(v)).map(|o| o.to_string()).ok_or_else(|| format!("{}: choose one of {}", def.key, opts.join(" / "))),
        // v2.6.1 font family name; empty = the built-in default
        Kind::Font(max) => {
            let v = v.trim();
            if v.chars().count() > max { return Err(format!("{}: at most {max} characters", def.key)); }
            if !v.chars().all(|c| c.is_alphanumeric() || " -_.'&+()".contains(c)) { return Err(format!("{}: a font name uses letters, digits, spaces and - _ . ' & + ( ) only", def.key)); }
            Ok(v.to_string())
        }
        Kind::Text(max) => {
            if v.is_empty() { return Err(format!("{}: must not be empty", def.key)); }
            if v.chars().count() > max { return Err(format!("{}: at most {max} characters", def.key)); }
            Ok(v.to_string())
        }
        Kind::Color => {
            let h = v.strip_prefix('#').unwrap_or(v);
            if h.len() == 6 && h.chars().all(|c| c.is_ascii_hexdigit()) { Ok(format!("#{}", h.to_ascii_uppercase())) } else { Err(format!("{}: expected a colour like #22C55E", def.key)) }
        }
        Kind::IntList(lo, hi, max) => {
            let mut out: Vec<i64> = vec![];
            for p in v.split(',').map(|p| p.trim()).filter(|p| !p.is_empty()) {
                let n: i64 = p.parse().map_err(|_| format!("{}: '{}' is not a whole number", def.key, p.chars().take(10).collect::<String>()))?;
                if n < lo || n > hi { return Err(format!("{}: each value must be between {lo} and {hi}", def.key)); }
                if !out.contains(&n) { out.push(n); }
            }
            if out.len() > max { return Err(format!("{}: at most {max} values", def.key)); }
            out.sort_by(|a, b| b.cmp(a));
            Ok(out.iter().map(|n| n.to_string()).collect::<Vec<_>>().join(","))
        }
    }
}

/// A parsed `batterytelemetry://apply?...` request.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Request {
    pub nonce: String,
    pub id: u64,
    pub sets: Vec<(String, String)>,
}

pub const MAX_SETS: usize = 48;
pub const MAX_URL: usize = 8192;

fn pct_decode(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' => {
                let h = s.get(i + 1..i + 3)?;
                out.push(u8::from_str_radix(h, 16).ok()?);
                i += 3;
            }
            b'+' => { out.push(b' '); i += 1; }
            c => { out.push(c); i += 1; }
        }
    }
    String::from_utf8(out).ok()
}

/// Machine-readable schema of every setting (kind, limits, options, default) for the dashboard's Settings
/// tab.  The human texts (labels, tooltips) live in the dashboard template, keyed by `key`; a test in
/// export.rs makes sure every key has them.
pub fn schema_json() -> serde_json::Value {
    use serde_json::json;
    serde_json::Value::Array(DEFS.iter().map(|d| {
        let (kind, extra) = match d.kind {
            Kind::Bool => ("bool", json!({})),
            Kind::Int(a, b) => ("int", json!({"min": a, "max": b})),
            Kind::IntZeroOr(a, b) => ("intzero", json!({"min": a, "max": b})),
            Kind::Float(a, b) => ("float", json!({"min": a, "max": b})),
            Kind::Enum(o) => ("enum", json!({"opts": o})),
            Kind::Text(n) => ("text", json!({"maxlen": n})),
            Kind::Font(n) => ("font", json!({"maxlen": n})),
            Kind::Color => ("color", json!({})),
            Kind::IntList(a, b, n) => ("intlist", json!({"min": a, "max": b, "maxcount": n})),
        };
        let mut o = json!({"key": d.key, "kind": kind, "def": d.default});
        if let (Some(m), Some(e)) = (o.as_object_mut(), extra.as_object()) { for (k, v) in e { m.insert(k.clone(), v.clone()); } }
        o
    }).collect())
}

/// Parse (not validate values) the protocol URL.  Strict about scheme/host so that other URLs are refused.
/// Fixed set of things a `batterytelemetry://action?n=<nonce>&a=<name>` link may ask for.  No paths, no commands, no
/// arguments: the applet decides what each name does.  Same per-run nonce as Apply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action { Menu, EditConfig, OpenLogs, PollNow, Rebuild, Health(u8), Telemetry(u8), Open(u8, bool) }

/// v2.6.1 places a dashboard link may open (`a=open&t=<name>[&f=1]`; f=1 = show the file selected in its folder).
/// Only these names: a link can never name an arbitrary path.
pub const OPEN_TARGETS: [&str; 11] = ["logs", "daemon_log", "alert_log", "config", "program", "exports", "archives", "ohm", "view", "backups", "dashboard"];

/// v2.6 laptop-telemetry jobs a dashboard link may request (`a=hw&t=<name>`).
pub const HW_JOBS: [&str; 3] = ["import", "archive", "cancel"];

/// v2.5 battery-health diagnostics a dashboard link may request (`a=health&t=<name>`); same names as health::TESTS.
pub const HEALTH_TESTS: [&str; 5] = ["snapshot", "import", "capacity", "resistance", "cancel"];

/// `None` = not an action link (try `parse_url`); `Some(Err)` = an action link that is malformed.
/// Everything after the scheme, normalised the way browsers may hand it over: `batterytelemetry://apply?…`,
/// `batterytelemetry:apply?…`, `batterytelemetry://apply/?…` (Chromium can add the slash), any letter case in the
/// scheme/action.  Returns e.g. `apply?n=…`.
pub fn link_rest(url: &str) -> Option<String> {
    let url = url.trim().trim_matches('"').trim();
    if url.len() < 17 || !url[..17].eq_ignore_ascii_case("batterytelemetry:") { return None; }
    let rest = url[17..].trim_start_matches('/');
    let (head, tail) = match rest.find('?') { Some(i) => (&rest[..i], &rest[i..]), None => (rest, "") };
    Some(format!("{}{tail}", head.trim_end_matches('/').to_ascii_lowercase()))
}

/// v2.6 `batterytelemetry://view?s=<session>&k=hist|hw&m=2026-10,2026-11` — the dashboard asks for full-resolution months
/// of its own session.  No token: the link can only make `battery_telemetry.exe view` write at most 4 month files of the
/// current session into the export folder (anything else is refused), and it changes no setting.
/// Returns (session, kind, months as YYYY-MM).
pub fn parse_view(url: &str) -> Option<Result<(String, String, Vec<String>), String>> {
    let rest = link_rest(url)?;
    let q = rest.strip_prefix("view?")?.to_string();
    if url.len() > 300 { return Some(Err("request too long".into())); }
    let (mut sid, mut kind, mut months) = (String::new(), String::new(), vec![]);
    for part in q.split('&').filter(|p| !p.is_empty()) {
        let (k, v) = part.split_once('=').unwrap_or((part, ""));
        match k {
            "s" => sid = v.to_string(),
            "k" => kind = v.to_string(),
            "m" => months = v.split(|c| c == ',' || c == '+' || c == ' ').filter(|x| !x.is_empty()).map(|x| x.replace("%2C", ",")).flat_map(|x| x.split(',').map(String::from).collect::<Vec<_>>()).collect(),
            _ => return Some(Err("unknown field in view link".into())),
        }
    }
    if sid.len() != 16 || !sid.bytes().all(|b| b.is_ascii_hexdigit()) { return Some(Err("bad session".into())); }
    if kind != "hist" && kind != "hw" && kind != "cloud" { return Some(Err("bad kind".into())); }
    let month = |m: &str| m.len() == 7 && m.as_bytes()[4] == b'-' && m[..4].parse::<u32>().map_or(false, |y| (2000..2200).contains(&y)) && m[5..].parse::<u32>().map_or(false, |x| (1..=12).contains(&x));
    // cloud: a device reference (10 lowercase hex characters) instead of a month
    let ok = |m: &str| if kind == "cloud" { m.len() == 10 && m.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) } else { month(m) };
    if months.is_empty() || months.len() > 4 || !months.iter().all(|m| ok(m)) { return Some(Err("bad months".into())); }
    Some(Ok((sid.to_ascii_lowercase(), kind, months)))
}

pub fn parse_action(url: &str) -> Option<Result<(String, Action), String>> {
    let url = url.trim().trim_matches('"');
    let rest = link_rest(url)?;
    let rest = rest.as_str();
    let q = rest.strip_prefix("action?")?;
    if url.len() > MAX_URL { return Some(Err("request too long".into())); }
    let (mut nonce, mut act, mut test, mut sel) = (String::new(), None, None, false);
    for part in q.split('&').filter(|p| !p.is_empty()) {
        let (k, v) = part.split_once('=').unwrap_or((part, ""));
        match k {
            "n" => nonce = v.chars().take(64).collect(),
            "f" => sel = v == "1",
            "t" => test = Some(v.chars().take(20).collect::<String>()),
            "a" => act = match v { "menu" => Some(Action::Menu), "config" => Some(Action::EditConfig), "logs" => Some(Action::OpenLogs), "poll" => Some(Action::PollNow), "rebuild" => Some(Action::Rebuild), "health" => Some(Action::Health(255)), "hw" => Some(Action::Telemetry(255)), "open" => Some(Action::Open(255, false)), _ => return Some(Err(format!("unknown action '{}'", v.chars().take(20).collect::<String>()))) },
            _ => {}
        }
    }
    if nonce.len() < 16 { return Some(Err("missing security token (n=)".into())); }
    if act == Some(Action::Health(255)) {
        act = match test.as_deref().map(|t| HEALTH_TESTS.iter().position(|x| *x == t)) {
            Some(Some(i)) => Some(Action::Health(i as u8)),
            Some(None) => return Some(Err(format!("unknown battery-health test '{}'", test.unwrap_or_default()))),
            None => return Some(Err("no battery-health test given (t=)".into())),
        };
    }
    if act == Some(Action::Telemetry(255)) {
        act = match test.as_deref().map(|t| HW_JOBS.iter().position(|x| *x == t)) {
            Some(Some(i)) => Some(Action::Telemetry(i as u8)),
            Some(None) => return Some(Err(format!("unknown laptop-telemetry job '{}'", test.unwrap_or_default()))),
            None => return Some(Err("no laptop-telemetry job given (t=)".into())),
        };
    }
    if act == Some(Action::Open(255, false)) {
        act = match test.as_deref().map(|t| OPEN_TARGETS.iter().position(|x| *x == t)) {
            Some(Some(i)) => Some(Action::Open(i as u8, sel)),
            Some(None) => return Some(Err(format!("unknown place to open '{}'", test.unwrap_or_default()))),
            None => return Some(Err("no place given (t=)".into())),
        };
    }
    Some(act.map(|a| (nonce, a)).ok_or_else(|| "no action given (a=)".to_string()))
}

pub fn parse_url(url: &str) -> Result<Request, String> {
    let url = url.trim().trim_matches('"');
    if url.len() > MAX_URL { return Err("request too long".into()); }
    let rest = link_rest(url).ok_or("not a batterytelemetry: link")?;
    let q = rest.strip_prefix("apply?").ok_or("unknown action (only 'apply' exists)")?;
    let mut req = Request::default();
    for part in q.split('&').filter(|p| !p.is_empty()) {
        let (k, v) = part.split_once('=').unwrap_or((part, ""));
        let v = pct_decode(v).ok_or("bad percent-encoding")?;
        match k {
            "n" => req.nonce = v.chars().take(64).collect(),
            "id" => req.id = v.parse().map_err(|_| "bad id")?,
            "s" => {
                let (key, val) = v.split_once('=').ok_or("setting without '='")?;
                if req.sets.len() >= MAX_SETS { return Err(format!("more than {MAX_SETS} settings in one request")); }
                req.sets.push((key.trim().to_string(), val.to_string()));
            }
            _ => {}
        }
    }
    if req.nonce.len() < 16 { return Err("missing security token (n=)".into()); }
    if req.sets.is_empty() { return Err("no settings in the request".into()); }
    Ok(req)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn health_action_links() {
        let n = "n=0123456789abcdef0123";
        assert_eq!(parse_action(&format!("batterytelemetry://action?{n}&a=health&t=capacity")), Some(Ok(("0123456789abcdef0123".into(), Action::Health(2)))));
        assert!(matches!(parse_action(&format!("batterytelemetry://action?{n}&a=health")), Some(Err(_))));
        assert!(matches!(parse_action(&format!("batterytelemetry://action?{n}&a=health&t=rm%20-rf")), Some(Err(_))));
        assert_eq!(HEALTH_TESTS.len(), 5);
        assert_eq!(parse_action(&format!("batterytelemetry://action?{n}&a=hw&t=archive")), Some(Ok(("0123456789abcdef0123".into(), Action::Telemetry(1)))));
        assert!(matches!(parse_action(&format!("batterytelemetry://action?{n}&a=hw&t=format")), Some(Err(_))));
    }

    #[test]
    fn links_survive_browser_normalisation() {
        let n = "0123456789abcdef0123456789abcdef";
        for form in [format!("batterytelemetry://apply?n={n}&id=5&s=A.b%3D1"), format!("batterytelemetry://apply/?n={n}&id=5&s=A.b%3D1"),
                     format!("batterytelemetry:apply?n={n}&id=5&s=A.b%3D1"), format!("BatteryTelemetry://Apply/?n={n}&id=5&s=A.b%3D1"),
                     format!("\"batterytelemetry://apply?n={n}&id=5&s=A.b%3D1\" ")] {
            let r = parse_url(&form).unwrap_or_else(|e| panic!("{form}: {e}"));
            assert_eq!((r.nonce.as_str(), r.id, r.sets[0].0.as_str(), r.sets[0].1.as_str()), (n, 5, "A.b", "1"), "{form}");
        }
        assert!(parse_action(&format!("batterytelemetry://action/?n={n}&a=poll")).unwrap().is_ok());
        assert!(parse_url("batterytelemetryX://apply?n=x").is_err() && parse_url("http://apply?n=x").is_err());
    }
    #[test]
    fn action_links() {
        let n = "0123456789abcdef0123";
        assert_eq!(parse_action(&format!("batterytelemetry://action?n={n}&a=menu")).unwrap().unwrap().1, Action::Menu);
        assert_eq!(parse_action(&format!("batterytelemetry://action?n={n}&a=poll")).unwrap().unwrap().1, Action::PollNow);
        assert!(parse_action(&format!("batterytelemetry://action?n={n}&a=calc.exe")).unwrap().is_err());
        assert!(parse_action("batterytelemetry://action?a=menu").unwrap().is_err());
        assert!(parse_action("batterytelemetry://apply?n=x").is_none());
    }
    #[test]
    fn whitelist_never_contains_dangerous_keys() {
        for d in DEFS {
            let k = d.key.to_ascii_lowercase();
            for bad in ["local_key", "ip_address", "device_id", "seven_zip", "archive_directory", "delete_after", "log_directory", "mac", "port", "protocol"] {
                assert!(!k.contains(bad), "{k} must not be remotely changeable");
            }
            // every default must itself be valid
            assert_eq!(validate(d.key, d.default).is_ok(), true, "default of {} invalid", d.key);
        }
        let mut keys: Vec<_> = DEFS.iter().map(|d| d.key.to_ascii_lowercase()).collect();
        keys.sort(); keys.dedup(); assert_eq!(keys.len(), DEFS.len(), "duplicate keys");
    }
    #[test]
    fn validators() {
        assert_eq!(validate("smart_charging_automation.turn_on_below", " 20 ").unwrap(), "20");
        assert!(validate("SMART_CHARGING_AUTOMATION.turn_on_below", "0").is_err());
        assert!(validate("SMART_CHARGING_AUTOMATION.turn_on_below", "abc").is_err());
        assert_eq!(validate("DAEMON.log_level", "DEBUG").unwrap(), "debug");
        assert!(validate("DAEMON.log_level", "trace").is_err());
        assert_eq!(validate("SMART_PLUG_2.keep_on", "Off").unwrap(), "false");
        assert_eq!(validate("VISUALIZER.cost_per_kwh", "8.250").unwrap(), "8.25");
        assert!(validate("VISUALIZER.cost_per_kwh", "NaN").is_err() && validate("VISUALIZER.cost_per_kwh", "-1").is_err());
        assert_eq!(validate("TRAY.charging_color", "22c55e").unwrap(), "#22C55E");
        assert!(validate("TRAY.charging_color", "red").is_err());
        assert_eq!(validate("TRAY.notify_low", "5, 20,10,20").unwrap(), "20,10,5");
        assert!(validate("TRAY.notify_low", "1,2,3,4,5,6,7,8,9").is_err() && validate("TRAY.notify_low", "100").is_err());
        assert!(validate("TRAY.notify_full", "30").is_err() && validate("TRAY.notify_full", "0").is_ok() && validate("TRAY.notify_full", "80").is_ok());
        assert!(validate("SMART_PLUG_1.name", "a\nb").is_err() && validate("SMART_PLUG_1.name", &"x".repeat(41)).is_err() && validate("SMART_PLUG_1.name", "  ").is_err());
        for evil in ["SMART_PLUG_1.local_key", "ARCHIVAL.seven_zip_path", "ARCHIVAL.delete_after_archive", "SMART_PLUG_1.ip_address", "DAEMON.log_directory", "x"] {
            assert!(validate(evil, "1").is_err(), "{evil}");
        }
    }
    #[test]
    fn url_parse() {
        let u = "batterytelemetry://apply?n=0123456789abcdef0123&id=77&s=SMART_PLUG_1.name%3DMy%20Charger%20%26%20co&s=TRAY.font_bold%3Dfalse";
        let r = parse_url(u).unwrap();
        assert_eq!(r.id, 77); assert_eq!(r.sets.len(), 2);
        assert_eq!(r.sets[0], ("SMART_PLUG_1.name".into(), "My Charger & co".into()));
        assert!(is_tray(&r.sets[1].0) && !is_tray(&r.sets[0].0));
        for bad in ["http://x", "batterytelemetry://other?n=0123456789abcdef", "batterytelemetry://apply?id=1&s=A.b%3D1", "batterytelemetry://apply?n=0123456789abcdef0123&id=1",
                    "batterytelemetry://apply?n=0123456789abcdef0123&id=1&s=nokv", "batterytelemetry://apply?n=0123456789abcdef0123&id=x&s=A.b%3D1", "batterytelemetry://apply?n=0123456789abcdef0123&s=A.b%3D%ZZ"] {
            assert!(parse_url(bad).is_err(), "{bad}");
        }
        let many: String = (0..60).map(|i| format!("&s=DAEMON.log_level%3Dinfo{i}")).collect();
        assert!(parse_url(&format!("batterytelemetry://apply?n=0123456789abcdef0123&id=1{many}")).is_err());
        assert!(parse_url(&"a".repeat(MAX_URL + 1)).is_err());
    }

    #[test]
    fn view_links_are_strict() {
        let ok = parse_view("batterytelemetry://view?s=0123456789abcdef&k=hist&m=2026-10,2026-11").unwrap().unwrap();
        assert_eq!(ok, ("0123456789abcdef".into(), "hist".into(), vec!["2026-10".into(), "2026-11".into()]));
        assert!(parse_view("batterytelemetry:view/?s=0123456789ABCDEF&k=hw&m=2026-12").unwrap().is_ok());
        for bad in ["batterytelemetry://view?s=xyz&k=hist&m=2026-10", "batterytelemetry://view?s=0123456789abcdef&k=cfg&m=2026-10",
                    "batterytelemetry://view?s=0123456789abcdef&k=hist&m=2026-13", "batterytelemetry://view?s=0123456789abcdef&k=hist&m=2026-01,2026-02,2026-03,2026-04,2026-05",
                    "batterytelemetry://view?s=0123456789abcdef&k=hist&m=..\\x", "batterytelemetry://view?s=0123456789abcdef&k=hist&m=2026-10&x=1"] {
            assert!(parse_view(bad).unwrap().is_err(), "{bad}");
        }
        assert!(parse_view("batterytelemetry://view?s=0123456789abcdef&k=cloud&m=0a1b2c3d4e").unwrap().is_ok());
        assert!(parse_view("batterytelemetry://view?s=0123456789abcdef&k=cloud&m=2026-10").unwrap().is_err());
        assert!(parse_view("batterytelemetry://apply?n=1").is_none());
        let n = "0123456789abcdef0123";
        assert_eq!(parse_action(&format!("batterytelemetry://action?n={n}&a=open&t=daemon_log&f=1")).unwrap().unwrap().1, Action::Open(1, true));
        assert_eq!(parse_action(&format!("batterytelemetry://action?n={n}&a=open&t=logs")).unwrap().unwrap().1, Action::Open(0, false));
        assert!(parse_action(&format!("batterytelemetry://action?n={n}&a=open&t=C:%5CWindows")).unwrap().is_err());
        assert!(parse_action(&format!("batterytelemetry://action?n={n}&a=open")).unwrap().is_err());
    }
}
