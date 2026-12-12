//! `config.ini` parsing, typed settings, validation and live reload.
//!
//! Parser rules (deliberately simple and predictable):
//!  * `[SECTION]` headers, `key = value` pairs, case-insensitive keys/sections.
//!  * Only FULL-LINE comments (`;` or `#` at the start of a line).  Inline
//!    comments are NOT stripped because Tuya local keys may contain `;` / `#`.
//!  * Values are taken verbatim after trimming surrounding whitespace.
//!  * Relative paths resolve against the directory containing config.ini (not
//!    the process working directory — Task Scheduler starts at C:\Windows\System32).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

#[derive(Debug, Clone, Default)]
pub struct Ini {
    map: HashMap<String, HashMap<String, String>>,
}

impl Ini {
    pub fn parse(text: &str) -> Ini {
        let mut ini = Ini::default();
        let mut section = String::new();
        for raw in text.lines() {
            let line = raw.trim().trim_start_matches('\u{feff}');
            if line.is_empty() || line.starts_with(';') || line.starts_with('#') {
                continue;
            }
            if line.starts_with('[') && line.ends_with(']') {
                section = line[1..line.len() - 1].trim().to_ascii_uppercase();
                ini.map.entry(section.clone()).or_default();
                continue;
            }
            if let Some((k, v)) = line.split_once('=') {
                ini.map
                    .entry(section.clone())
                    .or_default()
                    .insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
            }
        }
        ini
    }
    pub fn get(&self, sec: &str, key: &str) -> Option<&str> {
        self.map.get(&sec.to_ascii_uppercase())?.get(&key.to_ascii_lowercase()).map(|s| s.as_str())
    }
    pub fn has_section(&self, sec: &str) -> bool {
        self.map.contains_key(&sec.to_ascii_uppercase())
    }
    pub fn string(&self, sec: &str, key: &str, default: &str) -> String {
        self.get(sec, key).unwrap_or(default).to_string()
    }
    pub fn boolean(&self, sec: &str, key: &str, default: bool) -> bool {
        match self.get(sec, key).map(|s| s.to_ascii_lowercase()) {
            Some(s) if matches!(s.as_str(), "1" | "true" | "yes" | "on") => true,
            Some(s) if matches!(s.as_str(), "0" | "false" | "no" | "off") => false,
            _ => default,
        }
    }
    pub fn int(&self, sec: &str, key: &str, default: i64) -> i64 {
        self.get(sec, key).and_then(|s| s.parse().ok()).unwrap_or(default)
    }
    pub fn float(&self, sec: &str, key: &str, default: f64) -> f64 {
        self.get(sec, key).and_then(|s| s.parse().ok()).unwrap_or(default)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum ProtoSetting {
    Auto,
    V33,
    V34,
    V35,
}

/// `[BACKFILL]` — plug history gaps after outages (see backfill.rs).
#[derive(Debug, Clone)]
pub struct BackfillCfg {
    /// detect plug-history gaps and ingest `backfill_inbox/` files
    pub enabled: bool,
    /// a hole between two real plug records longer than this is a gap
    pub min_gap_secs: u32,
    /// only gaps this recent are tracked (cloud history is not kept for ever)
    pub max_age_days: u32,
    /// the tray applet starts the fetch by itself (needs a saved Tuya credentials file); false = only from the tray menu
    pub auto_fetch: bool,
}

/// `[NETWORK]` — LAN readiness gate (see netwatch.rs).
#[derive(Debug, Clone)]
pub struct NetCfg {
    /// hold plug communication until a usable LAN is confirmed (boot / restart / wake)
    pub wait_for_lan: bool,
    /// fail-open limit: after this many seconds the gate opens anyway (degraded, BT-N304)
    pub max_wait_secs: u64,
    /// escalating Wi-Fi repair (renew IP → WLAN service → adapter restart) while waiting
    pub auto_repair: bool,
    /// find a plug that moved to another IP (scan of the connected subnet, identified by device id + key)
    pub plug_rescue: bool,
    /// let the rescue add a temporary secondary IP on the adapter when the laptop is in a different subnet than the plugs
    pub rescue_alias: bool,
}

#[derive(Clone)]
pub struct PlugCfg {
    pub index: u8, // 1 or 2
    pub enabled: bool,
    pub name: String,
    pub ip: String,
    pub port: u16,
    pub device_id: String,
    pub local_key: String,
    pub proto: ProtoSetting,
    pub timeout_ms: u64,
    pub dp_switch: String,
    pub dp_current: String,
    pub dp_power: String,
    pub dp_voltage: String,
    pub dp_energy: String,
    /// Tuya "scale" of the voltage/power DPs: raw / 10^scale = V (or W). 1 = deci-units.
    pub voltage_scale: u32,
    pub power_scale: u32,
    /// Escape hatch for [BT-P107]: allow a non-LAN address (default false).
    pub allow_non_lan_ip: bool,
    /// Optional hardware (MAC) address, normalised to `aa:bb:cc:dd:ee:ff`. Used by `doctor` to detect
    /// that the IP now belongs to a different device (DHCP drift). Not a secret; never required.
    pub mac: String,
    /// Per-plug poll interval in seconds; 0 = use `[DAEMON] polling_interval_seconds`.
    /// (Plug 2 ships with 60.) Clamped to 5..=3600 when non-zero.
    pub poll_secs: u64,
    /// ALWAYS-ON mode: if this plug's relay is ever seen OFF, switch it back ON immediately
    /// (no debounce). Pause temporarily with `battery_telemetry keepon pause <minutes>`.
    /// Must not be the smart-charging target plug (rejected: two controllers would fight).
    pub keep_on: bool,
}

/// Accepts `aa:bb:cc:dd:ee:ff`, `AA-BB-…`, or `aabbccddeeff`; returns lower-case colon form.
pub fn normalize_mac(s: &str) -> Option<String> {
    let hex: String = s.chars().filter(|c| !matches!(c, ':' | '-' | '.' | ' ')).collect();
    if hex.len() != 12 || !hex.chars().all(|c| c.is_ascii_hexdigit()) { return None; }
    let h = hex.to_ascii_lowercase();
    Some((0..6).map(|i| &h[i * 2..i * 2 + 2]).collect::<Vec<_>>().join(":"))
}

/// SECURITY: `local_key` is the plug's secret.  Never derive Debug on this struct —
/// a stray `{:?}` in a log line would write the key to disk.
impl std::fmt::Debug for PlugCfg {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PlugCfg")
            .field("index", &self.index)
            .field("enabled", &self.enabled)
            .field("name", &self.name)
            .field("ip", &self.ip)
            .field("device_id", &format_args!("<{} chars>", self.device_id.len()))
            .field("local_key", &"<redacted>")
            .field("proto", &self.proto)
            .finish_non_exhaustive()
    }
}

/// True for loopback / RFC1918 / link-local / IPv6 ULA + link-local.
pub fn is_lan_ip(ip: &std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v) => v.is_loopback() || v.is_private() || v.is_link_local(),
        std::net::IpAddr::V6(v) => {
            let s = v.segments();
            v.is_loopback() || (s[0] & 0xfe00) == 0xfc00 || (s[0] & 0xffc0) == 0xfe80
        }
    }
}

impl PlugCfg {
    /// Why this plug cannot be used (None = usable).  Placeholders, bad key length and
    /// non-LAN addresses are all rejected here so nothing downstream has to re-check.
    pub fn problem(&self) -> Option<String> {
        if !self.mac.is_empty() && normalize_mac(&self.mac).is_none() {
            return Some(format!("mac '{}' is not a valid MAC address (expected aa:bb:cc:dd:ee:ff) [BT-K303]", self.mac));
        }
        if !self.enabled {
            return Some("disabled".into());
        }
        if self.ip.is_empty() || self.device_id.is_empty() {
            return Some("ip_address/device_id missing [BT-K303]".into());
        }
        if self.device_id.contains('<') || self.local_key.contains('<') {
            return Some("credentials are still placeholders [BT-K303]".into());
        }
        if self.local_key.len() != 16 {
            return Some(format!("local_key must be exactly 16 characters (is {}) [BT-K303]", self.local_key.len()));
        }
        match self.ip.parse::<std::net::IpAddr>() {
            Err(_) => Some("ip_address must be an IP address, not a host name [BT-P107]".into()),
            Ok(ip) if !self.allow_non_lan_ip && !is_lan_ip(&ip) => {
                Some(format!("ip_address {ip} is not a LAN address; refusing to send traffic off-network (set allow_non_lan_ip = true to override) [BT-P107]"))
            }
            Ok(_) => None,
        }
    }

    /// A plug is usable only if enabled, credentials are real and the address is on the LAN.
    /// Effective poll interval for this plug.
    pub fn interval(&self, global_secs: u64) -> u64 {
        if self.poll_secs == 0 { global_secs } else { self.poll_secs }
    }

    pub fn is_configured(&self) -> bool {
        self.problem().is_none()
    }
}

#[derive(Debug, Clone)]
pub struct TrayCfg {
    pub enabled: bool,
    pub low_threshold: u8,
    pub charging_rgb: u32,
    pub discharging_rgb: u32,
    pub low_rgb: u32,
}

#[derive(Debug, Clone)]
pub struct ChargeCfg {
    pub enabled: bool,
    pub target_plug: u8,
    pub turn_on_below: u8,
    pub turn_off_above: u8,
    pub emergency_on_below: u8,
    pub min_switch_secs: u64,
    pub command_timeout_ms: u64,
    pub retry_attempts: u32,
    pub retry_delay_secs: u64,
    pub verify_delay_secs: u64,
    pub off_on_suspend: bool,
    pub notify: bool,
}

#[derive(Debug, Clone)]
pub struct ArchiveCfg {
    pub seven_zip_path: String,
    pub archive_dir: PathBuf,
    pub delete_after_archive: bool,
    pub auto_archive: bool,
}

/// v2.6 laptop hardware telemetry ([TELEMETRY])
#[derive(Debug, Clone)]
pub struct TelemetryCfg {
    /// Open Hardware Monitor folder (its CSV logs and OpenHardwareMonitor.zip); empty = not used
    pub ohm_dir: Option<PathBuf>,
    /// `ohm_directory = auto`: find the folder of a running OpenHardwareMonitor.exe
    pub ohm_auto: bool,
    /// charger plug plugged into the always-on socket (its reading includes the charger) or separate sockets
    pub chain: bool,
    /// AC adapter efficiency used to estimate the laptop's DC input from the charger plug's wall power
    pub charger_efficiency: f64,
    /// native NVIDIA GPU readings: auto (only when OHM provides none) | on | off
    pub native_gpu: String,
    /// native CPU power from Windows Energy Meter counters
    pub native_cpu: bool,
    /// import new OHM history automatically (closed days, once a day)
    pub auto_import: bool,
    /// pack closed months of raw OHM CSVs into monthly 7-Zip archives
    pub archive_ohm: bool,
    pub archive_after_days: u32,
    /// delete loose OHM CSVs after their month archive tested OK (config.ini only)
    pub archive_delete_originals: bool,
}

#[derive(Debug, Clone)]
pub struct VisualCfg {
    pub currency: String,
    pub cost_per_kwh: f64,
    pub auto_launch_browser: bool,
    /// dashboard live-updates (counters/graphs refresh by themselves)
    pub live_updates: bool,
    pub live_interval_secs: u64,
    /// auto | dark | light
    pub theme: String,
    /// initial graph range of the dashboard: 1h 6h 24h 7d 30d all
    pub default_range: String,
}

#[derive(Debug, Clone)]
pub struct Config {
    pub path: PathBuf,
    pub base_dir: PathBuf,
    pub poll_secs: u64,
    pub flush_secs: u64,
    pub log_dir: PathBuf,
    /// where `dashboard`, `report`, `export` and the cloud exporter put their files ([PATHS] export_directory / BT_EXPORT_DIR)
    pub export_dir: PathBuf,
    pub status_log_secs: u64,
    /// alert when the drive holding the log folder has less free space than this (MB); 0 = off
    pub low_disk_mb: u64,
    pub log_debug: bool,
    pub plug_poll_budget_ms: u64,
    pub battery_enabled: bool,
    pub tray: TrayCfg,
    pub plugs: [PlugCfg; 2],
    pub net: NetCfg,
    pub backfill: BackfillCfg,
    pub charge: ChargeCfg,
    pub telemetry: TelemetryCfg,
    pub archive: ArchiveCfg,
    pub visual: VisualCfg,
}

fn parse_rgb(s: &str, default: u32) -> u32 {
    let t = s.trim().trim_start_matches('#');
    if t.len() == 6 {
        u32::from_str_radix(t, 16).unwrap_or(default)
    } else {
        default
    }
}

fn parse_proto(s: &str) -> ProtoSetting {
    match s.trim() {
        "3.3" => ProtoSetting::V33,
        "3.4" => ProtoSetting::V34,
        "3.5" => ProtoSetting::V35,
        _ => ProtoSetting::Auto,
    }
}

/// Expand `%NAME%` environment references (case-insensitive name, Windows style, also honoured on
/// other platforms for tests).  Unknown variables are left untouched so the problem stays visible.
/// `%USERPROFILE%` falls back to `$HOME` when unset.
pub fn expand_env(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find('%') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        match after.find('%') {
            Some(j) if j > 0 && after[..j].chars().all(|c| c.is_ascii_alphanumeric() || c == '_') => {
                let name = &after[..j];
                let val = std::env::var(name).ok().filter(|v| !v.is_empty()).or_else(|| {
                    if name.eq_ignore_ascii_case("USERPROFILE") { std::env::var("HOME").ok() } else { None }
                });
                match val { Some(v) => out.push_str(&v), None => { out.push('%'); out.push_str(name); out.push('%'); } }
                rest = &after[j + 1..];
            }
            _ => { out.push('%'); rest = after; }
        }
    }
    out.push_str(rest);
    out
}

/// Environment override for a path setting (empty = not set).  Precedence everywhere:
/// command-line flag (main.rs turns it into this env var) > environment > config.ini > default.
fn env_path(var: &str) -> Option<String> {
    std::env::var(var).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

/// Default folder for dashboards, reports and cloud exports: `%USERPROFILE%\BatteryTelemetry_Exports`.
pub fn default_export_dir() -> String {
    "%USERPROFILE%/BatteryTelemetry_Exports".to_string()
}

fn resolve(base: &Path, p: &str) -> PathBuf {
    let expanded = expand_env(p);
    let pb = PathBuf::from(expanded.replace('/', std::path::MAIN_SEPARATOR_STR));
    if pb.is_absolute() {
        pb
    } else {
        // drop "." components so ./logs under . prints as logs, not .\.\logs
        base.join(pb.components().filter(|c| !matches!(c, std::path::Component::CurDir)).collect::<PathBuf>())
    }
}

fn plug_from(ini: &Ini, n: u8) -> PlugCfg {
    let s = format!("SMART_PLUG_{n}");
    PlugCfg {
        index: n,
        enabled: ini.boolean(&s, "enabled", false),
        name: ini.string(&s, "name", &format!("Plug {n}")),
        ip: ini.string(&s, "ip_address", ""),
        port: ini.int(&s, "port", 6668).clamp(1, 65535) as u16,
        device_id: ini.string(&s, "device_id", ""),
        local_key: ini.string(&s, "local_key", ""),
        proto: parse_proto(&ini.string(&s, "protocol_version", "auto")),
        timeout_ms: (ini.float(&s, "timeout_seconds", 1.5).clamp(0.2, 30.0) * 1000.0) as u64,
        dp_switch: ini.string(&s, "dp_switch", "1"),
        dp_current: ini.string(&s, "dp_current", "18"),
        dp_power: ini.string(&s, "dp_power", "19"),
        dp_voltage: ini.string(&s, "dp_voltage", "20"),
        dp_energy: ini.string(&s, "dp_energy", "17"),
        voltage_scale: ini.int(&s, "voltage_scale", 1).clamp(0, 6) as u32,
        power_scale: ini.int(&s, "power_scale", 1).clamp(0, 6) as u32,
        allow_non_lan_ip: ini.boolean(&s, "allow_non_lan_ip", false),
        poll_secs: match ini.int(&s, "poll_seconds", 0) { 0 => 0, v => v.clamp(5, 3600) as u64 },
        keep_on: ini.boolean(&s, "keep_on", false),
        mac: normalize_mac(&ini.string(&s, "mac", "")).unwrap_or_else(|| ini.string(&s, "mac", "")),
    }
}

impl Config {
    pub fn from_text(text: &str, path: &Path) -> Result<Config, String> {
        let ini = Ini::parse(text);
        let base = path.parent().map(|p| p.to_path_buf()).unwrap_or_else(|| PathBuf::from("."));
        let base = if base.as_os_str().is_empty() { PathBuf::from(".") } else { base };

        let c = "SMART_CHARGING_AUTOMATION";
        let charge = ChargeCfg {
            enabled: ini.boolean(c, "enabled", false),
            target_plug: ini.int(c, "target_plug", 1).clamp(1, 2) as u8,
            // Accept the legacy key names from the first-generation config too.
            turn_on_below: ini
                .get(c, "turn_on_below")
                .or_else(|| ini.get(c, "min_threshold_percent"))
                .and_then(|s| s.parse().ok())
                .unwrap_or(15u8),
            turn_off_above: ini
                .get(c, "turn_off_above")
                .or_else(|| ini.get(c, "max_threshold_percent"))
                .and_then(|s| s.parse().ok())
                .unwrap_or(75u8),
            emergency_on_below: ini.int(c, "emergency_on_below", 5).clamp(0, 99) as u8,
            min_switch_secs: ini.int(c, "min_switch_interval_seconds", 60).clamp(0, 3600) as u64,
            command_timeout_ms: (ini.float(c, "command_timeout_seconds", 5.0).clamp(0.5, 60.0) * 1000.0) as u64,
            retry_attempts: ini.int(c, "retry_attempts", 3).clamp(1, 10) as u32,
            retry_delay_secs: ini.int(c, "retry_delay_seconds", 5).clamp(0, 60) as u64,
            verify_delay_secs: ini.int(c, "verify_delay_seconds", 2).clamp(0, 30) as u64,
            off_on_suspend: ini.boolean(c, "off_on_suspend", true),
            notify: ini.boolean(c, "notify_on_failure", true),
        };
        if charge.turn_on_below >= charge.turn_off_above {
            return Err(format!(
                "SMART_CHARGING_AUTOMATION: turn_on_below ({}) must be < turn_off_above ({})",
                charge.turn_on_below, charge.turn_off_above
            ));
        }
        if charge.turn_off_above > 100 || charge.turn_on_below < 1 {
            return Err("SMART_CHARGING_AUTOMATION: thresholds must be within 1..=100".into());
        }
        if charge.emergency_on_below != 0 && charge.emergency_on_below >= charge.turn_on_below {
            return Err(format!(
                "SMART_CHARGING_AUTOMATION: emergency_on_below ({}) must be < turn_on_below ({}) (or 0 to disable)",
                charge.emergency_on_below, charge.turn_on_below
            ));
        }

        let mut plugs = [plug_from(&ini, 1), plug_from(&ini, 2)];
        // ISOLATION: two plug sections must never address the same physical device.
        {
            let (a, b) = (&plugs[0], &plugs[1]);
            if a.enabled && b.enabled {
                let same_ep = !a.ip.is_empty() && a.ip == b.ip && a.port == b.port;
                let same_id = !a.device_id.is_empty() && !a.device_id.contains('<') && a.device_id == b.device_id;
                let same_mac = !a.mac.is_empty() && a.mac == b.mac;
                if same_ep || same_id || same_mac {
                    return Err(format!("[BT-K305] SMART_PLUG_1 and SMART_PLUG_2 point at the same device ({}). Each plug needs its own ip_address/device_id/mac — otherwise commands for one plug would reach the other.",
                        if same_ep { "same ip:port" } else if same_id { "same device_id" } else { "same mac" }));
                }
            }
        }
        // v2.4 ALWAYS-ON DEFAULT: a plug section WITHOUT a `keep_on` line is always-on unless it is the smart-charging
        // target (that one must be switched OFF at the upper threshold).  Only an explicit `keep_on = false` disables
        // it, so an old or hand-trimmed config.ini can never switch the Always-On Socket's protection off by omission.
        for (i, p) in plugs.iter_mut().enumerate() {
            let sec = format!("SMART_PLUG_{}", i + 1);
            if ini.get(&sec, "keep_on").is_none() {
                p.keep_on = charge.target_plug as usize != i + 1;
            }
        }
        if charge.enabled {
            let t = &plugs[charge.target_plug as usize - 1];
            if t.enabled && t.keep_on {
                return Err(format!("[BT-K304] SMART_PLUG_{}: keep_on = true conflicts with smart charging (this plug is the charger target and must be switched OFF at {}%). Disable keep_on or change target_plug.", t.index, charge.turn_off_above));
            }
        }

        let d = "DAEMON";
        let a = "ARCHIVAL";
        Ok(Config {
            path: path.to_path_buf(),
            poll_secs: ini.int(d, "polling_interval_seconds", 30).clamp(1, 3600) as u64,
            flush_secs: ini.int(d, "flush_interval_minutes", 5).clamp(0, 1440) as u64 * 60,
            log_dir: resolve(&base, &env_path("BT_LOG_DIR").unwrap_or_else(|| ini.string(d, "log_directory", "./logs"))),
            export_dir: resolve(&base, &env_path("BT_EXPORT_DIR").unwrap_or_else(|| ini.string("PATHS", "export_directory", &default_export_dir()))),
            status_log_secs: ini.int(d, "status_log_interval_minutes", 5).clamp(0, 1440) as u64 * 60,
            low_disk_mb: ini.int(d, "low_disk_space_mb", 500).clamp(0, 10_000_000) as u64,
            log_debug: ini.string(d, "log_level", "info").eq_ignore_ascii_case("debug"),
            plug_poll_budget_ms: ini.int(d, "plug_poll_budget_ms", 4000).clamp(500, 20_000) as u64,
            battery_enabled: ini.boolean("LAPTOP_BATTERY", "enabled", true),
            tray: TrayCfg {
                enabled: ini.boolean("TRAY_ICON", "enabled", true),
                low_threshold: ini.int("TRAY_ICON", "low_battery_threshold", 30).clamp(0, 100) as u8,
                charging_rgb: parse_rgb(&ini.string("TRAY_ICON", "charging_color", "#22C55E"), 0x22C55E),
                discharging_rgb: parse_rgb(&ini.string("TRAY_ICON", "discharging_color", "#F8FAFC"), 0xF8FAFC),
                low_rgb: parse_rgb(&ini.string("TRAY_ICON", "low_battery_color", "#EF4444"), 0xEF4444),
            },
            plugs,
            backfill: BackfillCfg {
                enabled: ini.boolean("BACKFILL", "enabled", true),
                min_gap_secs: ini.int("BACKFILL", "min_gap_seconds", 180).clamp(60, 86_400) as u32,
                max_age_days: ini.int("BACKFILL", "max_age_days", 30).clamp(1, 365) as u32,
                auto_fetch: ini.boolean("BACKFILL", "auto_fetch", true),
            },
            net: NetCfg {
                wait_for_lan: ini.boolean("NETWORK", "wait_for_lan", true),
                max_wait_secs: ini.int("NETWORK", "max_wait_seconds", 180).clamp(10, 3600) as u64,
                auto_repair: ini.boolean("NETWORK", "auto_repair", true),
                plug_rescue: ini.boolean("NETWORK", "plug_rescue", true),
                rescue_alias: ini.boolean("NETWORK", "rescue_alias", true),
            },
            charge,
            archive: ArchiveCfg {
                seven_zip_path: ini.string(a, "seven_zip_path", ""),
                archive_dir: resolve(&base, &env_path("BT_ARCHIVE_DIR").unwrap_or_else(|| ini.string(a, "archive_directory", "./archives"))),
                delete_after_archive: ini.boolean(a, "delete_after_archive", false),
                auto_archive: ini.boolean(a, "auto_archive", true),
            },
            telemetry: TelemetryCfg {
                ohm_dir: { let v = ini.string("TELEMETRY", "ohm_directory", "auto"); if v.trim().is_empty() || v.trim().eq_ignore_ascii_case("auto") { None } else { Some(resolve(&base, &v)) } },
                ohm_auto: ini.string("TELEMETRY", "ohm_directory", "auto").trim().eq_ignore_ascii_case("auto"),
                chain: !ini.string("TELEMETRY", "topology", "chain").eq_ignore_ascii_case("separate"),
                charger_efficiency: ini.float("TELEMETRY", "charger_efficiency", 0.88).clamp(0.5, 1.0),
                native_gpu: crate::settings::validate("TELEMETRY.native_gpu", &ini.string("TELEMETRY", "native_gpu", "auto")).unwrap_or_else(|_| "auto".into()),
                native_cpu: ini.boolean("TELEMETRY", "native_cpu", true),
                auto_import: ini.boolean("TELEMETRY", "auto_collect", true),
                archive_ohm: ini.boolean("TELEMETRY", "archive_ohm", false),
                archive_after_days: ini.int("TELEMETRY", "archive_after_days", 45).clamp(32, 3650) as u32,
                archive_delete_originals: ini.boolean("TELEMETRY", "archive_delete_originals", false),
            },
            visual: VisualCfg {
                currency: ini.string("VISUALIZER", "currency_symbol", "₹"),
                cost_per_kwh: ini.float("VISUALIZER", "cost_per_kwh", 7.5),
                auto_launch_browser: ini.boolean("VISUALIZER", "auto_launch_browser", true),
                live_updates: ini.boolean("VISUALIZER", "live_updates", true),
                live_interval_secs: ini.int("VISUALIZER", "live_interval_seconds", 5).clamp(2, 300) as u64,
                theme: crate::settings::validate("VISUALIZER.theme", &ini.string("VISUALIZER", "theme", "auto")).unwrap_or_else(|_| "auto".into()),
                default_range: crate::settings::validate("VISUALIZER.default_range", &ini.string("VISUALIZER", "default_range", "24h")).unwrap_or_else(|_| "24h".into()),
            },
            base_dir: base,
        })
    }

    /// Hard cap so a runaway/hostile file can't exhaust memory.
    pub const MAX_BYTES: u64 = 1 << 20;

    pub fn read_text(path: &Path) -> Result<String, String> {
        let len = std::fs::metadata(path).map_err(|e| format!("[BT-K302] cannot read config {}: {e}", path.display()))?.len();
        if len > Self::MAX_BYTES {
            return Err(format!("[BT-K302] config {} is {len} bytes (limit {})", path.display(), Self::MAX_BYTES));
        }
        std::fs::read_to_string(path).map_err(|e| format!("[BT-K302] cannot read config {}: {e}", path.display()))
    }

    pub fn load(path: &Path) -> Result<Config, String> {
        Config::from_text(&Self::read_text(path)?, path)
    }
}

/// Watches config.ini's mtime and hands back a new Config when it changes and
/// parses cleanly.  A broken edit keeps the previous settings (and reports the error once).
pub struct ConfigWatcher {
    path: PathBuf,
    last_mtime: Option<SystemTime>,
}

pub enum Reload {
    Unchanged,
    Updated(Box<Config>),
    Rejected(String),
}

impl ConfigWatcher {
    pub fn new(path: &Path) -> Self {
        Self { path: path.to_path_buf(), last_mtime: std::fs::metadata(path).and_then(|m| m.modified()).ok() }
    }
    pub fn poll(&mut self) -> Reload {
        let m = match std::fs::metadata(&self.path).and_then(|m| m.modified()) {
            Ok(m) => m,
            Err(_) => return Reload::Unchanged,
        };
        if Some(m) == self.last_mtime {
            return Reload::Unchanged;
        }
        // RACE GUARD: an editor may still be writing.  Only accept the file if two reads
        // 250 ms apart are identical (a half-written file would otherwise silently load as
        // defaults, e.g. "plug disabled").  If unstable, forget the mtime so we retry next cycle.
        let a = Config::read_text(&self.path);
        std::thread::sleep(std::time::Duration::from_millis(250));
        let b = Config::read_text(&self.path);
        if a != b {
            self.last_mtime = None;
            return Reload::Unchanged;
        }
        self.last_mtime = Some(m);
        match a.and_then(|t| Config::from_text(&t, &self.path)) {
            Ok(c) => Reload::Updated(Box::new(c)),
            Err(e) => Reload::Rejected(e),
        }
    }
}

#[cfg(test)]
mod path_tests {
    use super::*;
    #[test]
    fn env_expansion() {
        std::env::set_var("BT_T_X", "C:\\Data");
        assert_eq!(expand_env("%BT_T_X%/logs"), "C:\\Data/logs");
        assert_eq!(expand_env("%bt_t_x%"), if cfg!(windows) { "C:\\Data" } else { "%bt_t_x%" }); // env names are case-insensitive on Windows only
        assert_eq!(expand_env("%NOPE_UNSET_Q%/x"), "%NOPE_UNSET_Q%/x");
        assert_eq!(expand_env("100%"), "100%");
        assert_eq!(expand_env("a%%b"), "a%%b");
    }
    #[test]
    fn env_overrides_beat_config() {
        std::env::set_var("BT_EXPORT_DIR", "/tmp/bt_exports_override");
        let c = Config::from_text("[PATHS]\nexport_directory = /somewhere/else\n", Path::new("/x/config.ini")).unwrap();
        assert_eq!(c.export_dir, PathBuf::from("/tmp/bt_exports_override"));
        std::env::remove_var("BT_EXPORT_DIR");
        let c = Config::from_text("[PATHS]\nexport_directory = /somewhere/else\n", Path::new("/x/config.ini")).unwrap();
        assert_eq!(c.export_dir, PathBuf::from("/somewhere/else"));
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn mac_normalisation() {
        assert_eq!(super::normalize_mac("02-00-00-00-00-02").as_deref(), Some("02:00:00:00:00:02"));
        assert_eq!(super::normalize_mac("020000000002").as_deref(), Some("02:00:00:00:00:02"));
        assert!(super::normalize_mac("02:00:00:00:00").is_none());
        assert!(super::normalize_mac("zz:00:00:00:00:02").is_none());
    }

    use super::*;

    const SAMPLE: &str = "\
; comment\n# another\n[DAEMON]\npolling_interval_seconds = 30\nlog_directory = ./logs\n\
[SMART_PLUG_1]\nenabled = true\nip_address = 192.168.1.25\ndevice_id = abc\nlocal_key = fedcba9876543210\n\
protocol_version = 3.5\n[SMART_CHARGING_AUTOMATION]\nenabled = true\nturn_on_below = 15\nturn_off_above = 75\n";

    #[test]
    fn keys_with_semicolons_survive() {
        let c = Config::from_text(SAMPLE, Path::new("/x/config.ini")).unwrap();
        assert_eq!(c.plugs[0].local_key, "fedcba9876543210");
        assert_eq!(c.plugs[0].proto, ProtoSetting::V35);
        assert!(c.plugs[0].is_configured());
        assert!(!c.plugs[1].is_configured());
        assert_eq!(c.log_dir, PathBuf::from("/x/./logs"));
        assert_eq!(c.charge.turn_on_below, 15);
    }

    fn plug_text(ip: &str, extra: &str) -> String {
        format!("[SMART_PLUG_1]\nenabled=true\nip_address={ip}\ndevice_id=abc\nlocal_key=0123456789abcdef\n{extra}")
    }

    #[test]
    fn non_lan_and_hostname_addresses_are_refused() {
        for ip in ["8.8.8.8", "1.1.1.1", "142.250.1.1", "example.com", "2001:4860:4860::8888", "", "192.168.1.300"] {
            let c = Config::from_text(&plug_text(ip, ""), Path::new("c.ini")).unwrap();
            assert!(!c.plugs[0].is_configured(), "{ip} must be refused");
        }
        for ip in ["192.168.1.25", "10.0.0.5", "172.16.4.4", "172.31.255.1", "169.254.1.1", "127.0.0.1", "fe80::1", "fd00::5"] {
            let c = Config::from_text(&plug_text(ip, ""), Path::new("c.ini")).unwrap();
            assert!(c.plugs[0].is_configured(), "{ip} must be allowed: {:?}", c.plugs[0].problem());
        }
        // 172.32.x is NOT private
        assert!(!Config::from_text(&plug_text("172.32.0.1", ""), Path::new("c.ini")).unwrap().plugs[0].is_configured());
        // explicit override
        assert!(Config::from_text(&plug_text("8.8.8.8", "allow_non_lan_ip=true\n"), Path::new("c.ini")).unwrap().plugs[0].is_configured());
    }

    #[test]
    fn debug_output_never_contains_the_key() {
        let c = Config::from_text(&plug_text("192.168.1.2", ""), Path::new("c.ini")).unwrap();
        let d = format!("{:?} {:#?}", c, c.plugs[0]);
        assert!(!d.contains("0123456789abcdef"), "{d}");
        assert!(d.contains("redacted"));
    }

    #[test]
    fn oversized_config_is_refused() {
        let d = std::env::temp_dir().join(format!("bt_cfgbig_{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join("c.ini");
        std::fs::write(&p, vec![b';'; (Config::MAX_BYTES + 1) as usize]).unwrap();
        assert!(Config::load(&p).unwrap_err().contains("BT-K302"));
    }

    #[test]
    fn placeholders_are_not_configured() {
        let t = "[SMART_PLUG_2]\nenabled=true\nip_address=1.2.3.4\ndevice_id=<TUYA_DEVICE_ID_PLACEHOLDER_2>\nlocal_key=<TUYA_LOCAL_KEY_PLACEHOLDER_2>\n";
        let c = Config::from_text(t, Path::new("c.ini")).unwrap();
        assert!(!c.plugs[1].is_configured());
    }

    #[test]
    fn invalid_thresholds_rejected() {
        let t = "[SMART_CHARGING_AUTOMATION]\nturn_on_below=80\nturn_off_above=20\n";
        assert!(Config::from_text(t, Path::new("c.ini")).is_err());
        let t = "[SMART_CHARGING_AUTOMATION]\nturn_on_below=15\nturn_off_above=75\nemergency_on_below=20\n";
        assert!(Config::from_text(t, Path::new("c.ini")).is_err());
    }

    #[test]
    fn legacy_threshold_keys_accepted() {
        let t = "[SMART_CHARGING_AUTOMATION]\nmin_threshold_percent=20\nmax_threshold_percent=80\n";
        let c = Config::from_text(t, Path::new("c.ini")).unwrap();
        assert_eq!((c.charge.turn_on_below, c.charge.turn_off_above), (20, 80));
    }

    #[test]
    fn colors() {
        assert_eq!(parse_rgb("#22C55E", 0), 0x22C55E);
        assert_eq!(parse_rgb("bad", 7), 7);
    }
}

#[cfg(test)]
mod always_on_default_tests {
    use super::*;
    fn cfg(text: &str) -> Config { Config::from_text(text, std::path::Path::new("x.ini")).unwrap() }
    const P: &str = "[SMART_PLUG_1]\nenabled = true\nip_address = 192.168.1.25\ndevice_id = aaaaaaaaaaaaaaaaaaaa\nlocal_key = 0123456789abcdef\n\
                     [SMART_PLUG_2]\nenabled = true\nip_address = 192.168.1.50\ndevice_id = bbbbbbbbbbbbbbbbbbbb\nlocal_key = fedcba9876543210\n";
    #[test]
    fn missing_keep_on_means_always_on_for_the_non_charger_plug() {
        let c = cfg(&format!("[SMART_CHARGING_AUTOMATION]\nenabled = true\ntarget_plug = 1\n{P}"));
        assert!(!c.plugs[0].keep_on, "the charger plug is never always-on by default");
        assert!(c.plugs[1].keep_on, "plug 2 defaults to always-on");
    }
    #[test]
    fn explicit_false_is_respected_and_true_on_charger_is_still_rejected() {
        let c = cfg(&format!("[SMART_CHARGING_AUTOMATION]\nenabled = true\ntarget_plug = 1\n{P}keep_on = false\n"));
        assert!(!c.plugs[1].keep_on);
        let bad = format!("[SMART_CHARGING_AUTOMATION]\nenabled = true\ntarget_plug = 2\n{P}keep_on = true\n");
        assert!(Config::from_text(&bad, std::path::Path::new("x.ini")).unwrap_err().contains("BT-K304"));
    }
    #[test]
    fn charger_target_two_makes_plug_one_the_always_on_default() {
        let c = cfg(&format!("[SMART_CHARGING_AUTOMATION]\nenabled = true\ntarget_plug = 2\n{P}"));
        assert!(c.plugs[0].keep_on && !c.plugs[1].keep_on);
    }
}
