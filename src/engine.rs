//! The telemetry engine: ONE thread that owns the 30-second cadence.
//!
//! Each cycle (drift-compensated against a monotonic schedule):
//!   1. read the battery (Win32, microseconds) and append the 6-byte record  ← never waits on the network
//!   2. poll the enabled plugs on scoped threads under a hard time budget;
//!      unreachable plug ⇒ offline sentinel record, the cycle still ends on time
//!   3. feed the SAME plug reading to the smart-charging state machine
//!      (no duplicate socket queries); a needed switch runs on its own thread
//!      so slow retries can never delay battery logging
//!   4. fsync every `flush_interval`, periodic status line, tray refresh
//!
//! The UI thread talks to the engine through `Event`s and the `Shared` state;
//! the engine has no Win32 dependency, so it runs (and is tested) on Linux too.

use std::path::PathBuf;
use crate::alerts;
use crate::battery::{self, BatteryStatus};
use crate::charging::{self, ChargerState, Decision, Params};
use crate::config::{Config, ConfigWatcher, PlugCfg, Reload};
use crate::plug::{self, Reading};
use crate::records::*;
use crate::status;
use crate::storage::{Storage, Stream};
use crate::timeutil::now_unix;
use crate::tuya::{probe_version, Version};
use crate::{log_crit, log_debug, log_error, log_info, log_warn};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, RwLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Delay after a resume before polling again (lets Wi-Fi reassociate).
/// Presence = engine running; removed on clean stop (see start_marker).
const RUN_MARKER: &str = "running.marker";
const RESUME_SETTLE: Duration = Duration::from_secs(5);
/// A charger plug unreachable for this long raises a popup.
const UNREACHABLE_ALERT_AFTER: Duration = Duration::from_secs(600);

/// Debug builds only: BT_TEST_UNREACHABLE_SECS shortens the 10-minute alert delay for tests.
fn unreachable_after() -> Duration {
    #[cfg(debug_assertions)]
    if let Some(n) = std::env::var("BT_TEST_UNREACHABLE_SECS").ok().and_then(|v| v.parse::<u64>().ok()) {
        return Duration::from_secs(n);
    }
    UNREACHABLE_ALERT_AFTER
}

#[derive(Clone, Debug, Default)]
pub struct BattInfo {
    pub valid: bool,
    pub pct: u8,
    pub ac: bool,
    pub charging: bool,
}

/// Why a switch was issued (decides which state machine gets the result).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SwitchKind {
    /// smart charging (ChargerState, debounce, alerts about the charger)
    Charger,
    /// always-on enforcement of a `keep_on` plug (own failure counter, no debounce)
    KeepOn,
    /// a MANUAL HOLD requested by the user (tray menu / dashboard / `plug-hold`): puts the plug in
    /// the held state; never touches the charger debounce state; retried at every poll until it holds
    Manual,
}

pub struct SwitchResult {
    pub kind: SwitchKind,
    pub plug: u8,
    pub want_on: bool,
    pub emergency: bool,
    pub outcome: Result<u32, String>,
}

pub enum Event {
    Quit,
    Resume,
    SwitchDone(SwitchResult),
    /// the LAN rescue located a plug at `ip` (see rescue.rs)
    PlugFound { plug: u8, ip: String },
}

pub struct Shared {
    pub stop: AtomicBool,
    pub cfg: RwLock<Arc<Config>>,
    /// last battery reading (used by the pre-sleep logic)
    pub tray: Mutex<BattInfo>,
    /// unix time of the last completed engine cycle — the service watchdog restarts a hung engine
    pub heartbeat: AtomicU64,
    /// "service" | "console" (published in status.json)
    pub mode: &'static str,
    /// LAN readiness gate (netwatch.rs): plug communication is held back until the network is confirmed
    pub net: crate::netwatch::Gate,
    pub charger: Mutex<ChargerState>,
    pub last_read: Mutex<[Option<Reading>; 2]>,
    pub versions: Mutex<[Option<Version>; 2]>,
    /// gauge-cliff safety margin in percentage points (cliff.rs); read by the pre-sleep logic
    pub cliff_margin: std::sync::atomic::AtomicU8,
    /// temporary secondary IP added by the LAN rescue (rescue.rs), if any
    pub alias: Mutex<Option<crate::rescue::AliasPlan>>,
    /// battery % just before the last sleep/hibernate (255 = none) - compared with the first reading after resume
    pub suspend_pct: std::sync::atomic::AtomicU8,
}

impl Shared {
    pub fn new(cfg: Config, mode: &'static str) -> Arc<Shared> {
        Arc::new(Shared {
            stop: AtomicBool::new(false),
            cfg: RwLock::new(Arc::new(cfg)),
            tray: Mutex::new(BattInfo::default()),
            charger: Mutex::new(ChargerState::default()),
            last_read: Mutex::new([None, None]),
            versions: Mutex::new([None, None]),
            heartbeat: AtomicU64::new(now_unix() as u64),
            cliff_margin: std::sync::atomic::AtomicU8::new(0),
            alias: Mutex::new(None),
            suspend_pct: std::sync::atomic::AtomicU8::new(255),
            mode,
            net: crate::netwatch::Gate::new(),
        })
    }
    pub fn cfg(&self) -> Arc<Config> {
        self.cfg.read().unwrap_or_else(|e| e.into_inner()).clone()
    }
    fn version_for(&self, pc: &PlugCfg) -> Option<Version> {
        plug::version_of(&pc.proto).or_else(|| self.versions.lock().unwrap_or_else(|e| e.into_inner())[pc.index as usize - 1])
    }
}

#[derive(Default)]
struct PlugRt {
    online: Option<bool>,
    fails: u32,
    offline_since: Option<Instant>,
    last_relay_logged: Option<bool>,
    switching: bool,
    last_relay: bool,
    /// when this plug was last polled (drives per-plug `poll_seconds`)
    last_poll: Option<Instant>,
    /// consecutive failed keep-on re-enable attempts
    keepon_fails: u32,
    /// times keep-on had to switch this plug back ON recently (flap detection)
    interventions: std::collections::VecDeque<Instant>,
    /// when the switch that set `switching` was started (wedge detection, see `SWITCH_WEDGE`)
    switch_started: Option<Instant>,
}

/// A switch thread normally ends within ~30 s (3 attempts x command timeout + verify).  If one has not reported back
/// after this long it is wedged (socket hung, e.g. across sleep/resume); forget it so the plug is polled and switched
/// again instead of being blocked until something unrelated unblocks the thread.
const SWITCH_WEDGE: Duration = Duration::from_secs(75);
fn wedge_after() -> Duration {
    #[cfg(debug_assertions)]
    if let Some(n) = std::env::var("BT_TEST_SWITCH_WEDGE_SECS").ok().and_then(|v| v.parse::<u64>().ok()) { return Duration::from_secs(n); }
    SWITCH_WEDGE
}
/// Minimum spacing of the low-battery charger watchdog's own switch attempts.
const WATCHDOG_RETRY: Duration = Duration::from_secs(20);

/// An interval counts as "due" slightly early so a 60 s plug is not skipped by 30 s tick jitter.
const DUE_SLACK: Duration = Duration::from_millis(1500);
/// ≥ this many keep-on interventions within `FLAP_WINDOW` ⇒ something else keeps switching it OFF.
const FLAP_COUNT: usize = 4;
const FLAP_WINDOW: Duration = Duration::from_secs(1800);

fn is_due(last: Option<Instant>, every: Duration) -> bool {
    last.map(|t| t.elapsed() + DUE_SLACK >= every).unwrap_or(true)
}

/// The engine wakes at the fastest cadence any enabled component needs.
pub fn tick_secs(cfg: &Config) -> u64 {
    cfg.plugs.iter().filter(|p| p.is_configured()).map(|p| p.interval(cfg.poll_secs)).min().map_or(cfg.poll_secs, |m| m.min(cfg.poll_secs)).max(1)
}

pub struct Engine {
    sh: Arc<Shared>,
    rx: Receiver<Event>,
    tx: Sender<Event>,
    storage: Storage,
    watcher: ConfigWatcher,
    plugs: [PlugRt; 2],
    last_flush: Instant,
    last_status: Option<Instant>,
    last_ac: Option<bool>,
    batt_warned: bool,
    /// consecutive cycles that panicked (reset on a clean cycle)
    panics: u32,
    last_archive: Option<Instant>,
    started: Instant,
    last_batt_rec: Option<Instant>,
    last_status_pub: Option<(Instant, status::Status)>,
    /// last seen `Gate::generation` (a change = LAN (re)confirmed ⇒ reset per-plug state once)
    net_gen: u32,
    /// keep-on paused until this unix time (0 = not paused); from control.json
    paused_until: u64,
    /// manual holds currently in force (None = automatic) — mirrors control.json each cycle
    holds: [Option<bool>; 2],
    /// detailed battery data (rate/voltage/capacity) of the current cycle
    detail: crate::status::BattDetail,
    live: crate::live::Live,
    /// FAST LANE state (see `fast_lane`): fingerprints of the two files other programs write to control us
    ctl_sig: (FileSig, FileSig),
    /// last published values, reused by the 5 s "pulse" (`live_now.js`) between full cycles
    last_live: Option<(status::Status, Vec<crate::live::PlugLive>)>,
    last_pulse: Option<Instant>,
    /// last time the low-battery watchdog forced the charger plug ON (spacing / alert de-duplication)
    last_watchdog: Option<Instant>,
    last_disk_check: Option<Instant>,
    last_disk_alert: Option<Instant>,
    /// set when the configured log folder was unusable at start: config reloads must keep using the fallback
    log_override: Option<PathBuf>,
    cliff: crate::cliff::Cliff,
    after_resume: bool,
    last_learned: u8,
    /// LAN rescue: addresses found at runtime (None = use config.ini), the configured addresses, worker flag, spacing
    ov: [Option<String>; 2],
    base_ip: [String; 2],
    rescue_running: Arc<AtomicBool>,
    last_rescue: [Option<Instant>; 2],
    last_alias_check: Option<Instant>,
    /// plug-history backfill (backfill.rs): last gap scan, gaps known at the last scan
    last_gap_scan: Option<Instant>,
    known_gaps: usize,
}

/// (modified time, length) of a file; `None` = file absent.  Two metadata calls per second are the whole cost of the fast lane.
type FileSig = Option<(std::time::SystemTime, u64)>;
fn file_sig(p: &std::path::Path) -> FileSig {
    std::fs::metadata(p).ok().and_then(|m| m.modified().ok().map(|t| (t, m.len())))
}

/// How often the engine looks at the control files between full cycles.  A dashboard/tray command therefore takes
/// effect in ≈1 s instead of waiting for the next 30–60 s poll cycle.
const FAST_LANE: Duration = Duration::from_secs(1);
/// How often the small `live_now.js` (battery %, relays, holds, apply result) is refreshed between cycles.
const PULSE: Duration = Duration::from_secs(5);

/// Start the engine thread.  Returns the shared state, the event sender and the join handle.
/// True when `dir` can be created and a file written in it (a drive that is not mounted yet, a locked folder...).
fn dir_writable(dir: &std::path::Path) -> bool {
    if std::fs::create_dir_all(dir).is_err() { return false; }
    let probe = dir.join(".bt_write_probe");
    let ok = std::fs::write(&probe, b"x").is_ok();
    let _ = std::fs::remove_file(&probe);
    ok
}

/// Fallback data folder used when the configured one is unusable at start.
fn fallback_log_dir() -> PathBuf {
    std::env::var_os("BT_FALLBACK_LOG_DIR").or_else(|| std::env::var_os("PROGRAMDATA")).map(PathBuf::from).unwrap_or_else(std::env::temp_dir)
        .join(if std::env::var_os("BT_FALLBACK_LOG_DIR").is_some() { "" } else { "BatteryTelemetry\\logs_fallback" })
}

pub fn start(mut cfg: Config, mode: &'static str) -> Result<(Arc<Shared>, Sender<Event>, JoinHandle<()>), String> {
    let mut log_override = None;
    if !dir_writable(&cfg.log_dir) {
        let fb = fallback_log_dir();
        if !dir_writable(&fb) { return Err(format!("cannot create log dir {} (and the fallback {} is unusable too)", cfg.log_dir.display(), fb.display())); }
        crate::logger::init(&fb, mode == "run", cfg.log_debug); // daemon.log moves to the fallback folder too
        log_error!("[BT-S403] log folder {} is unusable - writing to the fallback folder {} until the service is restarted with the configured folder available", cfg.log_dir.display(), fb.display());
        cfg.log_dir = fb.clone();
        log_override = Some(fb);
    }
    let storage = Storage::new(&cfg.log_dir).map_err(|e| format!("cannot create log dir {}: {e}", cfg.log_dir.display()))?;
    let watcher = ConfigWatcher::new(&cfg.path);
    let sh = Shared::new(cfg, mode);
    let (tx, rx) = channel();
    let engine = Engine {
        sh: sh.clone(),
        rx,
        tx: tx.clone(),
        storage,
        watcher,
        plugs: [PlugRt::default(), PlugRt::default()],
        last_flush: Instant::now(),
        last_status: None,
        last_ac: None,
        batt_warned: false,
        cliff: { let l = load_learned(&sh.cfg().log_dir); crate::cliff::Cliff::with_learned(l) },
        after_resume: false,
        last_learned: 255,
        ov: [None, None],
        base_ip: [sh.cfg().plugs[0].ip.clone(), sh.cfg().plugs[1].ip.clone()],
        rescue_running: Arc::new(AtomicBool::new(false)),
        last_rescue: [None, None],
        last_alias_check: None,
        last_gap_scan: None,
        known_gaps: 0,
        panics: 0,
        last_archive: None,
        started: Instant::now(),
        last_batt_rec: None,
        last_status_pub: None,
        net_gen: 0,
        paused_until: 0,
        holds: [None, None],
        detail: Default::default(),
        live: crate::live::Live::new(now_unix() as u64),
        ctl_sig: (None, None),
        last_live: None,
        last_pulse: None,
        last_watchdog: None,
        last_disk_check: None,
        last_disk_alert: None,
        log_override,
    };
    cleanup_stale_alias(&sh);
    // LAN readiness helper (boot / restart / wake): lives as long as the engine
    if let Err(e) = crate::netwatch::spawn(sh.clone()) {
        log_error!("[BT-N302] cannot start the network helper ({e}) — opening the gate so plugs are not blocked");
        sh.net.update(&crate::netwatch::Readiness::Ready("(helper unavailable)".into()), Duration::ZERO, 1, std::path::Path::new("."));
    }
    let h = std::thread::Builder::new()
        .name("engine".into())
        .stack_size(512 * 1024)
        .spawn(move || engine.run())
        .map_err(|e| e.to_string())?;
    Ok((sh, tx, h))
}

impl Engine {
    /// Crash / power-loss / BSOD detection: `running.marker` exists while the engine runs and is
    /// removed on a clean stop.  Finding it at start means the previous run did NOT end cleanly.
    fn start_marker(&mut self, cfg: &Config) {
        let m = cfg.log_dir.join(RUN_MARKER);
        if let Ok(prev) = std::fs::read_to_string(&m) {
            let last_alive = status::read(&cfg.log_dir).map(|s| crate::timeutil::local_civil(s.ts.min(u32::MAX as u64) as u32).stamp()).unwrap_or_else(|| "unknown".into());
            log_warn!("[BT-I002] The previous run did not shut down cleanly (crash, power loss or BSOD; last heartbeat {last_alive}; marker: {}). Re-enforcing plug states now.", prev.trim());
            alerts::raise(&cfg.log_dir, "unclean-restart", "Battery Telemetry — recovered after an unexpected stop",
                &format!("The monitoring service restarted after an unclean shutdown (crash, power loss or BSOD). Last heartbeat: {last_alive}. Plug states are being re-checked (BT-I002)."), false, false);
            self.sh.charger.lock().unwrap_or_else(|e| e.into_inner()).bypass_debounce = true;
        }
        let _ = std::fs::write(&m, format!("pid {} started {}\n", std::process::id(), crate::timeutil::local_civil(now_unix()).stamp()));
    }

    fn banner(&self, cfg: &Config) {
        log_info!("{}", "=".repeat(60));
        log_info!("Battery Telemetry {} starting up", env!("CARGO_PKG_VERSION"));
        log_info!("  Config           : {}", cfg.path.display());
        log_info!("  Log directory    : {}", cfg.log_dir.display());
        log_info!("  Poll interval    : {}s   fsync every {}s", cfg.poll_secs, cfg.flush_secs);
        for p in &cfg.plugs {
            if p.is_configured() {
                log_info!("  Plug {}           : {} @ {}:{}  proto {:?}  every {}s{}", p.index, p.name, p.ip, p.port, p.proto, p.interval(cfg.poll_secs),
                    if p.keep_on { "  KEEP-ON (always-on enforcement)" } else { "" });
            } else if p.enabled {
                log_warn!("  [BT-K303/P107] Plug {} is enabled but not usable ({}) — skipped", p.index, p.problem().unwrap_or_default());
            }
        }
        if cfg.charge.enabled {
            log_info!("  Smart charging   : plug {}  ON ≤{}%  OFF ≥{}%  emergency ≤{}%  debounce {}s",
                cfg.charge.target_plug, cfg.charge.turn_on_below, cfg.charge.turn_off_above,
                cfg.charge.emergency_on_below, cfg.charge.min_switch_secs);
        } else {
            log_info!("  Smart charging   : disabled (telemetry only)");
        }
        log_info!("{}", "=".repeat(60));
    }

    fn run(mut self) {
        let cfg = self.sh.cfg();
        self.banner(&cfg);
        if self.sh.mode == "service" { crate::ops::refresh_registrations(&cfg); } // keep tray/link registrations pointing at the current log folder
        self.start_marker(&cfg);
        for h in self.storage.heal_all() {
            log_warn!("[BT-S402] Healed {}: truncated {} stray byte(s) left by an unclean shutdown", h.file, h.dropped_bytes);
        }
        let mut next_tick = Instant::now();
        loop {
            if self.sh.stop.load(Ordering::Relaxed) {
                break;
            }
            // Wake at most FAST_LANE late for anything that arrives as a FILE (dashboard Apply, tray hold buttons).
            let wait = next_tick.saturating_duration_since(Instant::now()).min(FAST_LANE);
            match self.rx.recv_timeout(wait) {
                Ok(Event::Quit) => break,
                Ok(Event::Resume) => {
                    self.after_resume = true;
                    log_info!("☀  System resumed from sleep/hibernate — re-evaluating in {}s", RESUME_SETTLE.as_secs());
                    self.sh.charger.lock().unwrap_or_else(|e| e.into_inner()).bypass_debounce = true;
                    // The Wi-Fi card may need a while after wake: re-verify the LAN before talking to any plug.
                    self.sh.net.close("resume from sleep/hibernate");
                    next_tick = Instant::now() + RESUME_SETTLE;
                }
                Ok(Event::SwitchDone(r)) => self.on_switch_done(r),
                Ok(Event::PlugFound { plug, ip }) => self.on_plug_found(plug, ip),
                Err(RecvTimeoutError::Timeout) if Instant::now() < next_tick => {
                    // Between cycles: only the cheap fast lane.  A control change pulls the next cycle forward.
                    if self.fast_lane() {
                        next_tick = Instant::now();
                    }
                }
                Err(RecvTimeoutError::Timeout) => {
                    // Failsafe: a bug in one cycle must never kill logging/charging for good.
                    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.cycle()));
                    if r.is_err() {
                        self.panics += 1;
                        log_error!("[BT-E901] internal error in cycle (recovered; #{} in a row) — continuing", self.panics);
                        if self.panics == 5 {
                            log_crit!("[BT-E902] 5 consecutive internal errors — please report the log");
                            alerts::raise(&self.sh.cfg().log_dir, "engine-panics", "Battery Telemetry — repeated internal errors",
                                "The daemon hit the same internal error 5 times in a row.\nIt keeps trying, but please check logs\\daemon.log (code BT-E902).", true, false);
                        }
                    } else {
                        self.panics = 0;
                    }
                    let interval = Duration::from_secs(tick_secs(&self.sh.cfg()));
                    next_tick += interval;
                    let now = Instant::now();
                    if next_tick <= now {
                        // We overran (e.g. after sleep): skip missed ticks instead of bursting.
                        let missed = (now - next_tick).as_secs_f64() / interval.as_secs_f64();
                        next_tick += interval * (missed.floor() as u32 + 1);
                    }
                }
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
        self.storage.close();
        let _ = std::fs::remove_file(self.sh.cfg().log_dir.join(RUN_MARKER));
        log_info!("Telemetry engine stopped; streams flushed.");
    }

    /// FAST LANE: runs about once a second between full cycles and does only cheap work:
    ///  * if `control/control.json` (holds, keep-on pause) or `control/settings_request.json` changed, report `true`
    ///    so the engine runs a full cycle NOW (the cycle applies the settings, switches held plugs, rewrites
    ///    status.json for the tray and live.js for the dashboard).  A newly held plug is also marked "poll me now",
    ///    otherwise a 60 s plug would only be switched at its next scheduled poll.
    ///  * every PULSE seconds, refresh `live_now.js` (tiny) so "Refresh" in the dashboard shows current values.
    fn fast_lane(&mut self) -> bool {
        let cfg = self.sh.cfg();
        let sig = (file_sig(&crate::control::path(&cfg.log_dir)), file_sig(&crate::live::request_path(&cfg.log_dir)));
        // config.ini edited by hand / by the menu (`config set`) / by a dashboard Apply: react within ~1 s, exactly like the
        // dashboard and hold commands do (parity: all three ways of changing a setting feel the same).
        let cfg_changed = self.watcher.changed();
        let pn = cfg.log_dir.join("control").join("poll_now.req");
        let poll_now = pn.exists() && std::fs::remove_file(&pn).is_ok();
        if poll_now {
            log_info!("⟳ Poll now requested from the dashboard");
            for p in self.plugs.iter_mut() { if !p.switching { p.last_poll = None; } }
            return true;
        }
        if sig != self.ctl_sig || cfg_changed {
            self.ctl_sig = sig;
            let ctl = crate::control::read(&cfg.log_dir, now_unix() as u64);
            for i in 0..2 {
                if ctl.hold[i] != self.holds[i] && !self.plugs[i].switching {
                    self.plugs[i].last_poll = None; // poll (and therefore switch) this plug in the very next cycle
                }
            }
            return true;
        }
        if self.last_pulse.map_or(true, |t| t.elapsed() >= PULSE) {
            self.last_pulse = Some(Instant::now());
            self.pulse(&cfg);
        }
        false
    }

    /// Small, frequently refreshed companion of live.js: `window.BT_NOW`.  Carries only what changes quickly or must
    /// be fresh for the UI (battery %, AC, per-plug relay/hold/online, last settings result).  Never fatal.
    fn pulse(&mut self, cfg: &Config) {
        let Some((st, plugs)) = &self.last_live else { return };
        let b = if cfg.battery_enabled { battery::read() } else { None };
        let (valid, pct, ac, charging) = match &b { Some(b) if !b.unknown() => (true, b.pct, b.ac, b.charging), _ => (st.battery_valid, st.pct, st.ac, st.charging) };
        let doc = serde_json::json!({
            "v": 1, "ts": now_unix() as u64, "nonce": self.live.nonce,
            "battery": { "valid": valid, "pct": pct, "ac": ac, "charging": charging },
            "keep_on_paused_until": st.keep_on_paused_until,
            "apply": self.live.last_apply, "config_error": self.live.config_error,
            "plugs": plugs.iter().map(|p| serde_json::json!({ "index": p.index, "online": p.online, "checked": p.checked, "relay": p.relay, "power_w": p.power_w,
                "hold": match self.holds[(p.index as usize).saturating_sub(1).min(1)] { Some(true) => "on", Some(false) => "off", None => "auto" } })).collect::<Vec<_>>(),
        });
        let body = doc.to_string().replace('\u{2028}', "\\u2028").replace('\u{2029}', "\\u2029");
        let path = cfg.log_dir.join("live_now.js");
        if let Err(e) = crate::live::write_replace(&path, &format!("window.BT_NOW={body};\n")) {
            crate::logger::log_limited(crate::logger::Level::Warn, "pulse-write", Duration::from_secs(600), &format!("[BT-S401] cannot write live_now.js: {e}"));
        }
    }

    fn cycle(&mut self) {
        // TEST HOOK (compiled only in debug builds, never in the shipped release exe):
        // BT_TEST_PANIC_CYCLE_EVERY=N makes every Nth cycle panic to prove the isolation works.
        #[cfg(debug_assertions)]
        if let Some(n) = std::env::var("BT_TEST_PANIC_CYCLE_EVERY").ok().and_then(|v| v.parse::<u32>().ok()) {
            static C: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            if C.fetch_add(1, Ordering::Relaxed) % n == n - 1 {
                panic!("injected test panic in cycle");
            }
        }
        let ts = now_unix();
        self.reload_config();
        // settings pressed in the dashboard (validated, all-or-nothing); apply immediately when accepted
        if self.live.process_requests(&self.sh.cfg(), ts as u64) {
            self.reload_config();
        }
        let cfg = self.sh.cfg();

        // ── 1. battery ───────────────────────────────────────────────────────
        let batt = if cfg.battery_enabled { battery::read() } else { None };
        self.detail = if cfg.battery_enabled && batt.as_ref().map_or(false, |b| !b.unknown()) { battery::read_detail().unwrap_or_default() } else { Default::default() };
        if cfg.battery_enabled {
            let (pct, flags) = match &batt {
                Some(b) => (b.pct, b.flags()),
                None => (255, BF_UNKNOWN),
            };
            // The engine may tick faster than the battery interval (a plug with a short poll_seconds).
            if is_due(self.last_batt_rec, Duration::from_secs(cfg.poll_secs)) {
                self.last_batt_rec = Some(Instant::now());
                if let Err(e) = self.storage.append(Stream::Battery, ts, &BatteryRec { ts, pct, flags }.encode()) {
                    write_err("battery", &e);
                }
            }
            if batt.is_none() && !self.batt_warned {
                log_warn!("[BT-W702] Battery status unavailable (GetSystemPowerStatus failed) — smart charging paused");
                self.batt_warned = true;
            }
        }
        if let Some(b) = &batt {
            self.batt_warned = false;
            if self.last_ac != Some(b.ac) {
                if self.last_ac.is_some() {
                    log_info!("AC power {} (battery {}%)", if b.ac { "CONNECTED" } else { "DISCONNECTED" }, b.pct);
                }
                self.last_ac = Some(b.ac);
            }
            if !b.unknown() && self.after_resume {
                self.after_resume = false;
                let was = self.sh.suspend_pct.swap(255, Ordering::Relaxed);
                if was != 255 && !b.ac {
                    if let Some((drop, m)) = self.cliff.observe_suspend(was, b.pct) {
                        log_warn!("[BT-C211] Battery gauge snapped from {was}% to {}% across sleep/hibernate ({drop} points) - the percentage is unreliable in the low range. Safety margin +{m} (remembered for the next charge cycles): charging will start at {}% and the emergency level is {}%.",
                            b.pct, crate::cliff::effective(cfg.charge.turn_on_below, cfg.charge.turn_off_above, cfg.charge.emergency_on_below, m).0,
                            crate::cliff::effective(cfg.charge.turn_on_below, cfg.charge.turn_off_above, cfg.charge.emergency_on_below, m).1);
                    }
                }
            }
            if !b.unknown() {
                let before = self.cliff.margin();
                if let Some((drop, m)) = self.cliff.observe(now_unix() as u64, b.pct, b.ac) {
                    log_warn!("[BT-C211] Battery gauge dropped {drop} points faster than a normal discharge (now {}%) - the percentage is unreliable (often after a long 100 % hold). Safety margin +{m} points: charging will start at {}% and the emergency level is {}% until the charger is connected again.",
                        b.pct, crate::cliff::effective(cfg.charge.turn_on_below, cfg.charge.turn_off_above, cfg.charge.emergency_on_below, m).0,
                        crate::cliff::effective(cfg.charge.turn_on_below, cfg.charge.turn_off_above, cfg.charge.emergency_on_below, m).1);
                } else if before != 0 && self.cliff.margin() == 0 {
                    log_info!("Gauge safety margin cleared (charger connected)");
                }
                self.sh.cliff_margin.store(self.cliff.margin(), Ordering::Relaxed);
                if self.cliff.learned() != self.last_learned { self.last_learned = self.cliff.learned(); save_learned(&cfg.log_dir, self.last_learned); }
            }
        }

        // ── 2. plugs (parallel, hard budget) ─────────────────────────────────
        let poll_started = Instant::now(); // due-ness is measured from when polling STARTED (a slow plug must not stretch the cadence)
        let net_open = self.sh.net.is_open();
        let gen = self.sh.net.generation.load(Ordering::SeqCst);
        if gen != self.net_gen {
            self.net_gen = gen;
            // LAN (re)confirmed: forget stale per-plug state so the first polls are judged fresh,
            // and re-enforce the charger immediately (same idea as post-wake).
            for rt in self.plugs.iter_mut() {
                rt.online = None;
                rt.fails = 0;
                rt.offline_since = None;
                rt.last_poll = None;
            }
            {
                // The network was the problem, not the plug: forget failures/backoff accumulated while it was down.
                let mut st = self.sh.charger.lock().unwrap_or_else(|e| e.into_inner());
                st.bypass_debounce = true;
                st.fails = 0;
                st.last_fail = None;
            }
            if self.sh.net.degraded() {
                log_warn!("[BT-N304] LAN not confirmed — continuing in degraded mode (plug errors are expected until the network is up)");
            }
        }
        let budget = Duration::from_millis(cfg.plug_poll_budget_ms);
        let sh = &self.sh;
        let switching = [self.plugs[0].switching, self.plugs[1].switching];
        let due: [bool; 2] = [0, 1].map(|i| is_due(self.plugs[i].last_poll, Duration::from_secs(cfg.plugs[i].interval(cfg.poll_secs))));
        let results: [Option<Result<Reading, String>>; 2] = std::thread::scope(|s| {
            let mut handles: [Option<std::thread::ScopedJoinHandle<'_, Result<Reading, String>>>; 2] = [None, None];
            for i in 0..2 {
                let pc = &cfg.plugs[i];
                if pc.is_configured() && !switching[i] && due[i] && net_open {
                    handles[i] = Some(s.spawn(move || poll_one(sh, pc, budget)));
                }
            }
            let mut out = [None, None];
            for i in 0..2 {
                if let Some(h) = handles[i].take() {
                    out[i] = Some(h.join().unwrap_or_else(|_| Err("poll thread panicked".into())));
                }
            }
            out
        });

        let mut last = *self.sh.last_read.lock().unwrap_or_else(|e| e.into_inner());
        for i in 0..2 {
            let pc = &cfg.plugs[i];
            if !pc.is_configured() || !due[i] {
                continue;
            }
            let stream = Stream::plug(pc.index);
            if !switching[i] {
                self.plugs[i].last_poll = Some(poll_started);
            }
            if !net_open {
                // LAN not confirmed yet: no network I/O, no warnings, no alerts, no failure counting, and no
                // record at all — a gap in the plug stream honestly means "not measured" (OFFLINE would claim
                // the plug was unreachable, which we did not even try to find out).
                last[i] = None;
                continue;
            }
            let rt = &mut self.plugs[i];
            match &results[i] {
                Some(Ok(r)) => {
                    if rt.online != Some(true) {
                        if rt.online == Some(false) {
                            log_info!("Plug {} ({}) back online after {} failed poll(s)", pc.index, pc.name, rt.fails);
                        }
                        rt.online = Some(true);
                    }
                    rt.fails = 0;
                    rt.offline_since = None;
                    if let Some(relay) = r.relay {
                        if rt.last_relay_logged != Some(relay) {
                            if rt.last_relay_logged.is_some() {
                                log_info!("Plug {} relay is now {}", pc.index, if relay { "ON" } else { "OFF" });
                            }
                            rt.last_relay_logged = Some(relay);
                        }
                        rt.last_relay = relay;
                    }
                    last[i] = Some(*r);
                    let rec = plug::record_from_reading(ts, r, rt.last_relay);
                    if let Err(e) = self.storage.append(stream, ts, &rec.encode()) {
                        write_err(&format!("plug{}", pc.index), &e);
                    }
                }
                Some(Err(e)) => {
                    rt.fails += 1;
                    if rt.online != Some(false) {
                        log_warn!("Plug {} ({}) unreachable: {e}", pc.index, pc.name);
                        rt.online = Some(false);
                        rt.offline_since = Some(Instant::now());
                    } else {
                        log_debug!("Plug {} still unreachable ({} polls): {e}", pc.index, rt.fails);
                    }
                    last[i] = None;
                    let rec = PlugRec::offline(ts, rt.last_relay);
                    if let Err(e) = self.storage.append(stream, ts, &rec.encode()) {
                        write_err(&format!("plug{}", pc.index), &e);
                    }
                    if e.contains("[BT-P108]") {
                        // wrong device at this IP: say so loudly, but only for THIS plug
                        alerts::raise(&cfg.log_dir, &format!("identity-{}", pc.index), "Battery Telemetry — wrong device at a plug's IP",
                            &format!("Plug {} '{}' ({}): {e}\nThe plug is NOT being polled or commanded until the right device answers (BT-P108). Set a DHCP reservation in the router.", pc.index, pc.name, pc.ip), false, false);
                    }
                    // Any configured plug that stays unreachable raises its own alert (rate-limited per plug);
                    // retrying continues at its normal poll interval and never affects the other plug.
                    if let Some(t) = rt.offline_since {
                        if t.elapsed() >= unreachable_after() {
                            let role = if cfg.charge.enabled && pc.index == cfg.charge.target_plug { "Smart charging cannot control the charger." } else if pc.keep_on { "Always-on enforcement cannot act on it." } else { "Its telemetry is not being recorded." };
                            alerts::raise(&cfg.log_dir, &format!("plug-unreachable-{}", pc.index), &format!("Battery Telemetry — plug {} unreachable", pc.index),
                                &format!("The smart plug '{}' ({}) has been unreachable for {} minutes (BT-P101).\n{role}\nStill retrying every {} s. Last error: {e}",
                                    pc.name, pc.ip, t.elapsed().as_secs() / 60, pc.interval(cfg.poll_secs)), true, false);
                        }
                    }
                }
                None => {
                    // Switch in progress: mirror the commanded relay state, keep last electricals.
                    if let Some(r) = last[i] {
                        let rec = plug::record_from_reading(ts, &r, rt.last_relay);
                        let _ = self.storage.append(stream, ts, &rec.encode());
                    }
                }
            }
        }
        *self.sh.last_read.lock().unwrap_or_else(|e| e.into_inner()) = last;

        // ── 2b. manual holds (highest priority: they override every automatic rule) ─────
        self.manual_holds(&cfg, ts as u64, batt.as_ref(), &results);

        // TEST HOOK (debug builds only): simulate a "wedged" smart-charging state machine (endless backoff) to prove
        // the watchdog still acts.
        #[cfg(debug_assertions)]
        if std::env::var("BT_TEST_WEDGE_CHARGER").is_ok() {
            let mut st = self.sh.charger.lock().unwrap_or_else(|e| e.into_inner());
            st.fails = 10; st.last_fail = Some(Instant::now()); st.last_switch = Some(Instant::now());
        }
        // ── 3. smart charging ────────────────────────────────────────────────
        if let Some(b) = &batt {
            if cfg.charge.enabled && !b.unknown() {
                self.smart_charge(&cfg, b, &results);
            }
        }

        self.watchdogs(&cfg, batt.as_ref());
        self.disk_check(&cfg);
        self.rescue_tick(&cfg);
        self.backfill_tick(&cfg);

        // ── 3b. always-on enforcement (keep_on plugs) ─────────────────────────
        self.keep_on(&cfg, ts as u64, &results);

        // ── 4. housekeeping ──────────────────────────────────────────────────
        if cfg.flush_secs == 0 || self.last_flush.elapsed() >= Duration::from_secs(cfg.flush_secs) {
            self.storage.sync_all();
            self.last_flush = Instant::now();
        }
        self.publish_status(&cfg, batt.as_ref(), &last);
        self.sh.heartbeat.store(now_unix() as u64, Ordering::Relaxed);
        self.status_line(&cfg, batt.as_ref(), &last);
        self.maybe_archive(&cfg);
    }

    fn smart_charge(&mut self, cfg: &Config, b: &BatteryStatus, results: &[Option<Result<Reading, String>>; 2]) {
        let idx = cfg.charge.target_plug as usize - 1;
        let pc = &cfg.plugs[idx];
        if self.holds[idx].is_some() {
            return; // MANUAL HOLD: the user decided; smart charging must not touch this plug at all
        }
        if !pc.is_configured() || self.plugs[idx].switching || results[idx].is_none() {
            // not polled this tick (its own interval) or a switch is in flight: never decide blind.
            // But if the battery is already low say WHY nothing happens (diagnosis aid; once a minute).
            if b.pct <= crate::cliff::effective(cfg.charge.turn_on_below, cfg.charge.turn_off_above, cfg.charge.emergency_on_below, self.cliff.margin()).0 && pc.is_configured() {
                crate::logger::log_limited(crate::logger::Level::Warn, "smart-wait", Duration::from_secs(60),
                    &format!("[BT-C210] battery {}% ≤ {}% but smart charging is waiting: {}", b.pct, cfg.charge.turn_on_below,
                        if self.plugs[idx].switching { "a switch command to the charger plug is still in progress" } else { "the charger plug was not polled in this cycle (LAN gate closed or poll not due)" }));
            }
            return;
        }
        let plug_state = match &results[idx] {
            Some(Ok(r)) => r.relay,
            _ => None,
        };
        let (eff_on, eff_em) = crate::cliff::effective(cfg.charge.turn_on_below, cfg.charge.turn_off_above, cfg.charge.emergency_on_below, self.cliff.margin());
        let params = Params {
            on_below: eff_on,
            off_above: cfg.charge.turn_off_above,
            emergency_below: eff_em,
            min_switch: Duration::from_secs(cfg.charge.min_switch_secs),
        };
        let out = {
            let mut st = self.sh.charger.lock().unwrap_or_else(|e| e.into_inner());
            charging::decide(b.pct, plug_state, Instant::now(), &mut st, &params)
        };
        if let Some((actual, cmd)) = out.external_change {
            log_warn!("⚠  External state change: plug is {} but we last set it to {}. (Smart Life app / power-restore / physical button.) Enforcing the correct state.",
                if actual { "ON" } else { "OFF" }, if cmd { "ON" } else { "OFF" });
        }
        match out.decision {
            Decision::Idle => {}
            Decision::Debounced { want_on, elapsed_secs, reason } => {
                log_info!("Debounce: want plug {} ({reason}) but last switch was {elapsed_secs}s ago (min {}s) — waiting",
                    if want_on { "ON" } else { "OFF" }, cfg.charge.min_switch_secs);
            }
            Decision::Switch { want_on, emergency, bypassed, reason } => {
                if emergency {
                    log_crit!("🚨 {reason} — forcing ON (debounce bypassed)");
                    alerts::raise(&cfg.log_dir, "emergency", "🚨 Battery Telemetry — CRITICAL LOW BATTERY",
                        &format!("Battery at {}% — emergency charging forced.\nConnect the charger manually if the plug is unresponsive.", b.pct), true, true);
                } else {
                    log_info!(">>> Switching plug {}  ({reason}){}", if want_on { "ON" } else { "OFF" },
                        if bypassed { "  [debounce bypassed — post-wake]" } else { "" });
                }
                self.start_switch(cfg, idx, want_on, emergency, SwitchKind::Charger);
            }
        }
    }

    /// SAFETY NETS that do not depend on the smart-charging state machine (debounce, backoff, remembered commands):
    ///  1. a switch that never reported back is forgotten after SWITCH_WEDGE (BT-E905) so the plug is not blocked for good;
    ///  2. LOW-BATTERY WATCHDOG: on battery power at or below the "turn on" level with the charger plug known to be OFF and
    ///     no hold in force, force the plug ON (BT-C209) - at most one attempt per WATCHDOG_RETRY.  Whatever else went wrong
    ///     inside the normal logic, the laptop is never left to run down with the charger switched off.
    fn watchdogs(&mut self, cfg: &Config, batt: Option<&BatteryStatus>) {
        for i in 0..2 {
            if self.plugs[i].switching {
                if let Some(t) = self.plugs[i].switch_started {
                    if t.elapsed() > wedge_after() {
                        log_error!("[BT-E905] a switch command to plug {} did not finish within {} s - forgetting it so the plug can be polled and switched again", i + 1, wedge_after().as_secs());
                        self.plugs[i].switching = false;
                        self.plugs[i].switch_started = None;
                    }
                }
            }
        }
        let Some(b) = batt else { return };
        if !cfg.charge.enabled || b.unknown() { return; }
        let idx = cfg.charge.target_plug as usize - 1;
        let pc = &cfg.plugs[idx];
        if !pc.is_configured() || self.holds[idx].is_some() || self.plugs[idx].switching { return; }
        if b.ac || b.pct > crate::cliff::effective(cfg.charge.turn_on_below, cfg.charge.turn_off_above, cfg.charge.emergency_on_below, self.cliff.margin()).0 { return; }
        let relay = self.sh.last_read.lock().unwrap_or_else(|e| e.into_inner())[idx].and_then(|r| r.relay);
        if relay != Some(false) { return; }
        if self.last_watchdog.map_or(false, |t| t.elapsed() < WATCHDOG_RETRY) { return; }
        let first = self.last_watchdog.map_or(true, |t| t.elapsed() > Duration::from_secs(900));
        self.last_watchdog = Some(Instant::now());
        let emergency = cfg.charge.emergency_on_below > 0 && b.pct <= cfg.charge.emergency_on_below;
        log_warn!("[BT-C209] WATCHDOG: battery {}% ≤ {}% on battery power and the charger plug is OFF, but smart charging has not switched it ON - forcing it ON now", b.pct, cfg.charge.turn_on_below);
        if first {
            alerts::raise(&cfg.log_dir, "charger-watchdog", "🔋 Battery Telemetry — charger forced ON by the safety watchdog",
                &format!("Battery {}% on battery power with the charger plug OFF. The normal rules had not switched it ON, so the safety watchdog did (BT-C209).\nPlease send logs\\daemon.log if this repeats.", b.pct), emergency, false);
        }
        self.start_switch(cfg, idx, true, emergency, SwitchKind::Charger);
    }

    /// Free-space guard for the log drive: every 10 minutes; alert (at most every 6 h, via alerts::raise) below the limit.
    fn disk_check(&mut self, cfg: &Config) {
        if cfg.low_disk_mb == 0 || self.last_disk_check.map_or(false, |t| t.elapsed() < Duration::from_secs(600)) { return; }
        self.last_disk_check = Some(Instant::now());
        let Some(free) = crate::maint::free_bytes(&cfg.log_dir) else { return };
        let mb = free / (1024 * 1024);
        if mb < cfg.low_disk_mb {
            log_warn!("[BT-S404] only {mb} MB free on the drive holding {} (limit {} MB)", cfg.log_dir.display(), cfg.low_disk_mb);
            if self.last_disk_alert.map_or(false, |t| t.elapsed() < Duration::from_secs(6 * 3600)) { return; }
            self.last_disk_alert = Some(Instant::now());
            alerts::raise(&cfg.log_dir, "low-disk", "💾 Battery Telemetry — low disk space",
                &format!("Only {mb} MB free on the drive that holds the logs ({}). Free some space or move the log folder (BT-S404).", cfg.log_dir.display()), false, false);
        }
    }

    /// MANUAL HOLDS.  `control.json` may hold `hold1`/`hold2` = "on"|"off".  A held plug is switched
    /// to the held state immediately (retried at every poll while it differs) and is then excluded
    /// from smart charging and keep-on until the hold is set back to automatic.  A hold never
    /// expires by itself and survives service restarts (it lives in control.json).
    fn manual_holds(&mut self, cfg: &Config, ts: u64, batt: Option<&BatteryStatus>, results: &[Option<Result<Reading, String>>; 2]) {
        let ctl = crate::control::read(&cfg.log_dir, ts);
        for i in 0..2 {
            let pc = &cfg.plugs[i];
            let want = ctl.hold[i];
            if want != self.holds[i] {
                match want {
                    Some(on) => log_info!("[BT-I004] Plug {} ({}) is now HELD {} manually — smart charging and keep-on will not touch it until you set it back to automatic", pc.index, pc.name, if on { "ON" } else { "OFF" }),
                    None => {
                        log_info!("[BT-I004] Plug {} ({}) is back under AUTOMATIC control", pc.index, pc.name);
                        if pc.index == cfg.charge.target_plug {
                            // Forget everything smart charging "remembered" before the hold (last command, debounce timer,
                            // failure backoff): the first decision after a release must look at the plug and battery as they
                            // are NOW and act at once, exactly like the first decision after a wake-up.
                            *self.sh.charger.lock().unwrap_or_else(|e| e.into_inner()) = charging::ChargerState { bypass_debounce: true, ..Default::default() };
                        }
                    }
                }
                self.holds[i] = want;
                self.plugs[i].keepon_fails = 0;
                self.plugs[i].interventions.clear();
            }
            let Some(on) = want else { continue };
            if !pc.is_configured() || self.plugs[i].switching {
                continue;
            }
            // Safety net, not an override: tell the user if the held-OFF charger plug lets the battery run down.
            if i + 1 == cfg.charge.target_plug as usize && !on && cfg.charge.enabled {
                if let Some(b) = batt {
                    if !b.unknown() && b.pct <= cfg.charge.emergency_on_below && !b.ac {
                        alerts::raise(&cfg.log_dir, "hold-low-battery", "🔋 Battery Telemetry — battery critically low while the charger plug is held OFF",
                            &format!("Battery is at {}% and plug {} '{}' is manually held OFF, so automatic charging is disabled (BT-I004).\nRight-click the tray icon → set the plug to Automatic (or Hold ON) to charge.", b.pct, pc.index, pc.name),
                            true, false);
                    }
                }
            }
            let Some(Ok(r)) = &results[i] else { continue };
            if r.relay.is_some() && r.relay != Some(on) {
                log_warn!("[BT-C207] Plug {} ({}) is held {} but its relay is {} — switching it to the held state", pc.index, pc.name,
                    if on { "ON" } else { "OFF" }, if on { "OFF" } else { "ON" });
                self.start_switch(cfg, i, on, false, SwitchKind::Manual);
            }
        }
    }

    /// ALWAYS-ON enforcement.  Runs right after the plugs were polled, so a relay found OFF is
    /// switched back ON in the same cycle (no debounce; the poll interval is the only delay).
    /// A deliberate manual shut-off is possible via `battery_telemetry keepon pause <minutes>`.
    fn keep_on(&mut self, cfg: &Config, ts: u64, results: &[Option<Result<Reading, String>>; 2]) {
        let ctl = crate::control::read(&cfg.log_dir, ts);
        if ctl.keep_on_pause_until != self.paused_until {
            if ctl.keep_on_pause_until > 0 {
                log_info!("[BT-I003] Keep-on PAUSED until {} (control.json)", crate::timeutil::local_civil(ctl.keep_on_pause_until.min(u32::MAX as u64) as u32).stamp());
            } else if self.paused_until > 0 {
                log_info!("[BT-I003] Keep-on pause ended — enforcement active again");
            }
            self.paused_until = ctl.keep_on_pause_until;
        }
        for i in 0..2 {
            let pc = &cfg.plugs[i];
            if !pc.is_configured() || !pc.keep_on || self.holds[i].is_some() {
                continue; // (a held plug is handled by manual_holds — keep-on must not fight it)
            }
            let Some(Ok(r)) = &results[i] else { continue };
            match r.relay {
                Some(true) => self.plugs[i].keepon_fails = 0,
                Some(false) => {
                    if self.paused_until > 0 {
                        crate::logger::log_limited(crate::logger::Level::Info, &format!("keepon-paused-{i}"), Duration::from_secs(600),
                            &format!("[BT-I003] Plug {} ({}) is OFF — keep-on is paused, leaving it", pc.index, pc.name));
                        continue;
                    }
                    if self.plugs[i].switching {
                        continue;
                    }
                    let rt = &mut self.plugs[i];
                    let now = Instant::now();
                    rt.interventions.push_back(now);
                    while rt.interventions.front().map_or(false, |t| now.duration_since(*t) > FLAP_WINDOW) {
                        rt.interventions.pop_front();
                    }
                    let n = rt.interventions.len();
                    log_warn!("[BT-C204] Plug {} ({}) was found OFF — switching it back ON (keep-on, {} time(s) in the last {} min)", pc.index, pc.name, n, FLAP_WINDOW.as_secs() / 60);
                    if n >= FLAP_COUNT {
                        alerts::raise(&cfg.log_dir, &format!("keepon-flap-{i}"), "Battery Telemetry — plug keeps being switched OFF",
                            &format!("Plug {} '{}' was switched OFF {} times in {} minutes and re-enabled each time (BT-C206).\nSomething else is turning it off: the plug's own button, an app timer/schedule/automation or another controller.\nTo shut it off on purpose run:  battery_telemetry keepon pause 60", pc.index, pc.name, n, FLAP_WINDOW.as_secs() / 60),
                            false, false);
                    }
                    self.start_switch(cfg, i, true, false, SwitchKind::KeepOn);
                }
                None => {}
            }
        }
    }

    fn start_switch(&mut self, cfg: &Config, idx: usize, want_on: bool, emergency: bool, kind: SwitchKind) {
        let pc = cfg.plugs[idx].clone();
        let ch = cfg.charge.clone();
        let Some(ver) = self.sh.version_for(&pc) else {
            log_error!("[BT-P106] Cannot switch plug {}: protocol version not yet detected", pc.index);
            return;
        };
        let dev = match plug::device_for(&pc, ver) {
            Ok(d) => d,
            Err(e) => {
                log_error!("Cannot switch plug {}: {e}", pc.index);
                return;
            }
        };
        debug_assert_eq!(pc.index as usize, idx + 1, "plug index/array slot mismatch");
        self.plugs[idx].switching = true;
        self.plugs[idx].switch_started = Some(Instant::now());
        self.plugs[idx].last_relay = want_on; // mirror the command immediately in the records
        let tx = self.tx.clone();
        let sh = self.sh.clone();
        let spawned = std::thread::Builder::new().name("switch".into()).stack_size(256 * 1024).spawn(move || {
            // A panic here must still report back, otherwise `switching` would stay true forever
            // and this plug would never be polled or switched again.
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                #[cfg(debug_assertions)]
                if std::env::var("BT_TEST_PANIC_SWITCH").is_ok() {
                    static ONCE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
                    if !ONCE.swap(true, Ordering::Relaxed) {
                        panic!("injected test panic in switch thread");
                    }
                }
                #[cfg(debug_assertions)]
                if let Some(n) = std::env::var("BT_TEST_HANG_SWITCH_SECS").ok().and_then(|v| v.parse::<u64>().ok()) {
                    static ONCE2: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
                    if !ONCE2.swap(true, Ordering::Relaxed) { std::thread::sleep(Duration::from_secs(n)); }
                }
                // ISOLATION: re-check identity right before commanding — a command must never reach another device.
                if let crate::netwatch::Identity::Mismatch(found) = crate::netwatch::verify_identity(&pc) {
                    return Err(format!("[BT-P108] refusing to command plug {}: {} now belongs to another device (MAC {found}, expected {})", pc.index, pc.ip, pc.mac));
                }
                plug::set_and_verify(&dev, &pc, want_on, &ch, emergency, &sh.stop)
            }))
            .unwrap_or_else(|_| Err("[BT-E903] switch thread crashed (bug) — see log for the panic location".to_string()));
            let _ = tx.send(Event::SwitchDone(SwitchResult { kind, plug: pc.index, want_on, emergency, outcome }));
        });
        if spawned.is_err() {
            self.plugs[idx].switching = false;
            log_error!("could not spawn switch thread");
        }
    }

    fn on_switch_done(&mut self, r: SwitchResult) {
        if !(1..=2).contains(&r.plug) {
            log_error!("[BT-E901] switch result for invalid plug index {} ignored", r.plug);
            return;
        }
        let cfg = self.sh.cfg();
        let idx = r.plug as usize - 1;
        self.plugs[idx].switching = false;
        self.plugs[idx].switch_started = None;
        let action = if r.want_on { "ON" } else { "OFF" };
        match r.outcome {
            Ok(_) => {
                if r.kind == SwitchKind::Charger {
                    let mut st = self.sh.charger.lock().unwrap_or_else(|e| e.into_inner());
                    st.record_success(Instant::now(), r.want_on);
                } else if r.kind == SwitchKind::Manual {
                    log_info!("Plug {} is now {} (manual hold verified)", r.plug, action);
                } else {
                    self.plugs[idx].keepon_fails = 0;
                    log_info!("Plug {} is back ON (keep-on verified)", r.plug);
                }
                self.plugs[idx].last_relay = r.want_on;
                self.plugs[idx].last_relay_logged = Some(r.want_on);
                // Immediate event record so the dashboard shows the exact switching moment.
                let ts = now_unix();
                let mut last = self.sh.last_read.lock().unwrap_or_else(|e| e.into_inner());
                let mut reading = last[idx].unwrap_or_default();
                reading.relay = Some(r.want_on);
                let rec = plug::record_from_reading(ts, &reading, r.want_on);
                last[idx] = Some(reading);
                drop(last);
                let _ = self.storage.append(Stream::plug(r.plug), ts, &rec.encode());
            }
            Err(e) if r.kind == SwitchKind::Manual => {
                log_error!("[BT-C208] manual hold could not set plug {} {action}: {e} — will retry at the next poll", r.plug);
            }
            Err(e) if r.kind == SwitchKind::KeepOn => {
                self.plugs[idx].keepon_fails += 1;
                log_error!("[BT-C205] keep-on could not turn plug {} back ON ({} attempt(s) in a row): {e} — will retry at the next poll", r.plug, self.plugs[idx].keepon_fails);
                if self.plugs[idx].keepon_fails >= 3 {
                    alerts::raise(&cfg.log_dir, &format!("keepon-fail-{idx}"), "Battery Telemetry — plug could not be switched ON",
                        &format!("Plug {} '{}' is OFF and {} attempts to switch it back ON failed (BT-C205).\nLast error: {e}\nCheck the plug's power/Wi-Fi.", r.plug, cfg.plugs[idx].name, self.plugs[idx].keepon_fails), false, false);
                }
            }
            Err(e) if plug::is_net_down(&e) && r.kind == SwitchKind::Charger => {
                // Not the plug's fault: Windows had no network (resume from sleep).  No backoff, no alert - retry at once.
                let mut st = self.sh.charger.lock().unwrap_or_else(|e| e.into_inner());
                st.fails = 0;
                st.last_fail = None;
                st.bypass_debounce = true;
                log_warn!("[BT-C212] switch of plug {} {action} postponed: the network was not ready ({e}) - retrying as soon as it is", r.plug);
            }
            Err(e) => {
                self.sh.charger.lock().unwrap_or_else(|e| e.into_inner()).record_failure(Instant::now());
                log_error!("[BT-C201] {}All attempts to set plug {} {action} FAILED: {e}", if r.emergency { "EMERGENCY " } else { "" }, r.plug);
                if cfg.charge.notify || r.emergency {
                    alerts::raise(&cfg.log_dir, "switch-failed",
                        &format!("⚠ Battery Telemetry — {}Plug unreachable", if r.emergency { "EMERGENCY: " } else { "" }),
                        &format!("Could not turn the smart plug {action} after {} attempts.\n\n{}Check the plug and charger manually.\nLast error: {e}",
                            cfg.charge.retry_attempts,
                            if r.emergency { "BATTERY IS CRITICALLY LOW — CONNECT CHARGER MANUALLY!\n\n" } else { "" }),
                        true, r.emergency);
                }
            }
        }
    }

    // ───────────── plug history backfill glue (see backfill.rs) ─────────────

    /// Every cycle: ingest files the fetcher dropped into `backfill_inbox/`; every 10 minutes: look for gaps.
    fn backfill_tick(&mut self, cfg: &Config) {
        if !cfg.backfill.enabled { return; }
        self.ingest_inbox(cfg);
        if self.last_gap_scan.map_or(false, |t| t.elapsed() < Duration::from_secs(600)) { return; }
        self.last_gap_scan = Some(Instant::now());
        let now = now_unix();
        let gaps = crate::backfill::refresh(&cfg.log_dir, now, cfg.backfill.max_age_days, cfg.backfill.min_gap_secs);
        let open: Vec<&crate::backfill::Gap> = gaps.iter().filter(|g| g.tries < crate::backfill::MAX_TRIES).collect();
        if open.len() > self.known_gaps {
            let secs: u32 = open.iter().map(|g| g.to - g.from).sum();
            log_info!("[BT-B600] {} gap(s) in the plug history ({} min in total) - they are filled automatically when the tray fetcher can reach the Tuya cloud (tray menu: Fetch missing plug history now)", open.len(), secs / 60);
            status::push_alert(&cfg.log_dir, "info", "Battery Telemetry — plug history has gaps",
                &format!("{} gap(s) in the plug history ({} min in total), probably from a network outage (BT-B600). They are filled automatically when the tray fetcher can reach the Tuya cloud; or use the tray menu: Fetch missing plug history now.", open.len(), secs / 60), now as u64 * 1000);
        }
        self.known_gaps = open.len();
    }

    fn ingest_inbox(&mut self, cfg: &Config) {
        let inbox = crate::backfill::inbox(&cfg.log_dir);
        let Ok(rd) = std::fs::read_dir(&inbox) else { return };
        let mut files: Vec<PathBuf> = rd.flatten().map(|e| e.path()).filter(|p| p.is_file() && p.extension().map_or(false, |x| x.eq_ignore_ascii_case("json"))).collect();
        files.sort();
        for f in files {
            let name = f.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            let age = std::fs::metadata(&f).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).map_or(0, |d| d.as_secs());
            if age < 3 { continue; } // the fetcher may still be writing it
            let fail = |this: &mut Engine, why: String| {
                if age < 60 { return; } // maybe incomplete: look again next cycle
                log_warn!("[BT-B602] backfill file {name} rejected: {why} - moved to backfill_inbox/rejected (nothing deleted)");
                let _ = this; move_aside(&inbox, &f, "rejected");
            };
            if std::fs::metadata(&f).map(|m| m.len()).unwrap_or(0) > crate::history::MAX_IMPORT_BYTES { fail(self, "file too large".into()); continue; }
            let text = match std::fs::read_to_string(&f) { Ok(t) => t, Err(e) => { fail(self, e.to_string()); continue; } };
            let schema = serde_json::from_str::<serde_json::Value>(&text).ok().and_then(|v| v.get("schema").and_then(|s| s.as_str()).map(String::from));
            match schema.as_deref() {
                Some("bt-history-v1") => match crate::history::parse(&text, now_unix()) {
                    Err(e) => fail(self, e),
                    Ok(p) => {
                        let (lo, hi) = (p.recs.iter().map(|r| r.ts).min().unwrap_or(0), p.recs.iter().map(|r| r.ts).max().unwrap_or(0));
                        self.storage.close(); // release our append handles: the merge rewrites the month files (single writer = us)
                        match crate::history::merge(&cfg.log_dir, p.plug, &p.recs, false) {
                            Ok(r) => {
                                log_info!("[BT-B601] backfill {name}: plug {} +{} record(s), {} already present, {} offline placeholder(s) replaced, {} rejected", p.plug, r.added, r.already_present, r.placeholders_replaced, p.rejected);
                                if !p.recs.is_empty() { crate::backfill::note_attempt(&cfg.log_dir, p.plug, lo, hi, now_unix() as u64); }
                                move_aside(&inbox, &f, "done");
                                self.last_gap_scan = None; // re-scan now: filled gaps disappear
                            }
                            Err(e) => log_error!("[BT-B602] backfill merge of {name} failed: {e} - the file stays in the inbox and is retried"),
                        }
                    }
                },
                Some("bt-cloudstats-v1") => match crate::cloud::parse(&text, now_unix() as u64) {
                    Err(e) => fail(self, e),
                    Ok((exported, devs, rejected)) => {
                        let refs = [0, 1].map(|i| { let id = cfg.plugs[i].device_id.trim(); if id.is_empty() || id.starts_with('<') { None } else { Some(crate::cloud::device_ref(id)) } });
                        match crate::cloud::merge(&cfg.log_dir, if exported > 0 { exported } else { now_unix() as u64 }, &devs, &refs, false, now_unix() as u64) {
                            Ok(r) => { log_info!("[BT-B601] backfill {name}: cloud statistics for {} device(s): {} value(s) added, {} corrected, {} event(s) added, {} rejected", devs.len(), r.points_added, r.points_replaced, r.events_added, rejected); move_aside(&inbox, &f, "done"); }
                            Err(e) => log_error!("[BT-B602] backfill merge of {name} failed: {e} - the file stays in the inbox and is retried"),
                        }
                    }
                },
                _ => fail(self, "not a bt-history-v1 / bt-cloudstats-v1 file".into()),
            }
        }
    }

    // ───────────── LAN rescue glue (see rescue.rs) ─────────────

    fn rescue_tick(&mut self, cfg: &Config) {
        self.alias_maintenance();
        if !cfg.net.plug_rescue || !(cfg!(windows) || rescue_test_mode()) || self.rescue_running.load(Ordering::Relaxed) || self.sh.stop.load(Ordering::Relaxed) {
            return;
        }
        let after = rescue_after();
        let gate_bad = (!self.sh.net.is_open() || self.sh.net.degraded()) && self.sh.net.waited() >= after;
        let mut jobs = vec![];
        for i in 0..2 {
            let pc = &cfg.plugs[i];
            if !pc.is_configured() || self.plugs[i].switching { continue; }
            let plug_bad = self.plugs[i].offline_since.map_or(false, |t| t.elapsed() >= after);
            // an address we switched to is re-checked against the configured one even while the plug answers fine
            let revert_check = self.ov[i].is_some() && self.last_rescue[i].map_or(true, |t| t.elapsed() >= rescue_every() * 2);
            if !(plug_bad || (gate_bad && self.plugs[i].online != Some(true)) || revert_check) { continue; }
            if self.last_rescue[i].map_or(false, |t| t.elapsed() < rescue_every()) { continue; }
            self.last_rescue[i] = Some(Instant::now());
            jobs.push(RescueJob { pc: pc.clone(), base: self.base_ip[i].clone(), cur: pc.ip.clone() });
        }
        if jobs.is_empty() { return; }
        log_info!("[BT-N306] plug rescue: {} unreachable for a while - looking for {} on the local network", if gate_bad { "the LAN does not match the plug addresses /" } else { "plug" }, if jobs.len() == 1 { "it" } else { "them" });
        self.rescue_running.store(true, Ordering::Relaxed);
        let (sh, tx, running) = (self.sh.clone(), self.tx.clone(), self.rescue_running.clone());
        let alias_ok = cfg.net.rescue_alias;
        let base: Vec<String> = self.base_ip.to_vec();
        if std::thread::Builder::new().name("rescue".into()).stack_size(512 * 1024).spawn({
            let running = running.clone();
            move || { let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| rescue_worker(sh, tx, jobs, alias_ok, base))); running.store(false, Ordering::Relaxed); }
        }).is_err() {
            running.store(false, Ordering::Relaxed);
        }
    }

    fn on_plug_found(&mut self, plug: u8, ip: String) {
        if !(1..=2).contains(&plug) { return; }
        let idx = plug as usize - 1;
        let new_ov = if ip == self.base_ip[idx] { None } else { Some(ip.clone()) };
        if self.ov[idx] == new_ov { return; }
        let old = self.sh.cfg();
        let mut c = (*old).clone();
        c.plugs[idx].ip = ip.clone();
        *self.sh.cfg.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(c);
        let name = old.plugs[idx].name.clone();
        let (title, msg) = match &new_ov {
            Some(n) => {
                log_warn!("[BT-N306] plug {plug} '{name}' found at {n} instead of the configured {} - using the new address until the configured one answers again (config.ini is unchanged; give the plug a fixed address in the router to stop this)", self.base_ip[idx]);
                ("Battery Telemetry — plug address changed", format!("Plug {plug} '{name}' was not reachable at {} but answers at {n} (BT-N306). It is being used there; config.ini is unchanged.", self.base_ip[idx]))
            }
            None => {
                log_info!("[BT-N306] plug {plug} '{name}' answers at its configured address {ip} again");
                ("Battery Telemetry — plug address restored", format!("Plug {plug} '{name}' is reachable at its configured address {ip} again (BT-N306)."))
            }
        };
        status::push_alert(&old.log_dir, "warn", title, &msg, now_unix() as u64 * 1000);
        self.ov[idx] = new_ov;
        let rt = &mut self.plugs[idx];
        rt.online = None; rt.fails = 0; rt.offline_since = None; rt.last_poll = None;
        let mut st = self.sh.charger.lock().unwrap_or_else(|e| e.into_inner());
        st.bypass_debounce = true; st.fails = 0; st.last_fail = None;
    }

    /// Remove the temporary secondary IP as soon as a real address on a plug subnet exists (every 30 s while one is set).
    fn alias_maintenance(&mut self) {
        let Some(plan) = self.sh.alias.lock().unwrap_or_else(|e| e.into_inner()).clone() else { return };
        if self.last_alias_check.map_or(false, |t| t.elapsed() < Duration::from_secs(30)) { return; }
        self.last_alias_check = Some(Instant::now());
        let cfg = self.sh.cfg();
        let ips: Vec<std::net::Ipv4Addr> = self.base_ip.iter().filter_map(|s| s.parse().ok()).collect();
        if crate::rescue::alias_obsolete(&crate::netwatch::adapters(), &ips, plan.ip) {
            remove_alias(&self.sh, &plan);
            status::push_alert(&cfg.log_dir, "info", "Battery Telemetry — temporary address removed", &format!("The laptop is back on the plugs' subnet; the temporary address {} was removed (BT-N307).", plan.ip), now_unix() as u64 * 1000);
        }
    }

    fn reload_config(&mut self) {
        match self.watcher.poll() {
            Reload::Unchanged => {}
            Reload::Updated(new) => {
                self.live.config_error = None;
                let old = self.sh.cfg();
                if old.charge.turn_on_below != new.charge.turn_on_below || old.charge.turn_off_above != new.charge.turn_off_above {
                    log_info!("⚙  Config updated: ON ≤{}%→≤{}%  OFF ≥{}%→≥{}%", old.charge.turn_on_below, new.charge.turn_on_below,
                        old.charge.turn_off_above, new.charge.turn_off_above);
                } else {
                    log_info!("⚙  Config reloaded");
                }
                crate::logger::set_debug(new.log_debug);
                save_last_good(&new);
                // Credentials/protocol changes invalidate cached auto-detect results.
                *self.sh.versions.lock().unwrap_or_else(|e| e.into_inner()) = [None, None];
                let mut new = new;
                for i in 0..2 {
                    if new.plugs[i].ip != self.base_ip[i] { self.ov[i] = None; self.base_ip[i] = new.plugs[i].ip.clone(); } // the user edited the address: trust it
                    if let Some(ip) = &self.ov[i] { new.plugs[i].ip = ip.clone(); }
                }
                if let Some(d) = &self.log_override { new.log_dir = d.clone(); }
                *self.sh.cfg.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(*new);
            }
            Reload::Rejected(e) => { self.live.config_error = Some(e.chars().take(400).collect()); log_error!("[BT-K301] CONFIG ERROR — edit not applied, keeping previous settings: {e}") }
        }
    }

    /// Publish status.json for the tray applet (see status.rs).  Rewritten when the content changed
    /// or every HEARTBEAT_SECS, so the file is also the daemon's liveness proof.
    fn publish_status(&mut self, cfg: &Config, batt: Option<&BatteryStatus>, last: &[Option<Reading>; 2]) {
        let mut info = BattInfo::default();
        if let Some(b) = batt {
            info.valid = !b.unknown();
            info.pct = b.pct;
            info.ac = b.ac;
            info.charging = b.charging;
        }
        *self.sh.tray.lock().unwrap_or_else(|e| e.into_inner()) = info.clone();
        let mut st = status::Status {
            ts: now_unix() as u64, pid: std::process::id(), version: env!("CARGO_PKG_VERSION").into(), mode: self.sh.mode.into(),
            battery_valid: info.valid, pct: info.pct, ac: info.ac, charging: info.charging,
            keep_on_paused_until: self.paused_until,
            charge_enabled: cfg.charge.enabled, charge_on_below: cfg.charge.turn_on_below, charge_off_above: cfg.charge.turn_off_above,
            plugs: vec![], detail: self.detail,
        };
        let mut live_plugs: Vec<crate::live::PlugLive> = vec![];
        for i in 0..2 {
            let pc = &cfg.plugs[i];
            if !pc.is_configured() {
                continue;
            }
            st.plugs.push(status::PlugStatus {
                index: pc.index, name: pc.name.clone(), online: last[i].is_some(), checked: self.plugs[i].online.is_some(),
                relay: last[i].and_then(|r| r.relay).or(if self.plugs[i].switching { Some(self.plugs[i].last_relay) } else { None }),
                power_w: last[i].and_then(|r| r.power_dw).map(|p| p as f32 / 10.0),
                keep_on: pc.keep_on, charger: cfg.charge.enabled && pc.index == cfg.charge.target_plug,
                hold: self.holds[i],
            });
            let r = last[i];
            live_plugs.push(crate::live::PlugLive {
                index: pc.index, name: pc.name.clone(), checked: self.plugs[i].online.is_some(), online: r.is_some(),
                relay: r.and_then(|x| x.relay).or(if self.plugs[i].switching { Some(self.plugs[i].last_relay) } else { None }),
                power_w: r.and_then(|x| x.power_dw).map(|p| p as f32 / 10.0),
                voltage_v: r.and_then(|x| x.voltage_dv).map(|v| v as f32 / 10.0),
                current_ma: r.and_then(|x| x.current_ma).map(|c| c as u32),
                energy_wh: r.and_then(|x| x.energy_wh),
                keep_on: pc.keep_on, charger: cfg.charge.enabled && pc.index == cfg.charge.target_plug,
                poll_secs: pc.interval(cfg.poll_secs), hold: self.holds[i],
            });
        }
        self.publish_live(cfg, &st, &live_plugs);
        self.last_live = Some((st.clone(), live_plugs));
        let due = self.last_status_pub.as_ref().map_or(true, |(t, _)| t.elapsed() >= Duration::from_secs(status::HEARTBEAT_SECS));
        let changed = self.last_status_pub.as_ref().map_or(true, |(_, prev)| !prev.same_content(&st));
        if due || changed {
            match status::write(&cfg.log_dir, &st) {
                Ok(_) => self.last_status_pub = Some((Instant::now(), st)),
                Err(e) => crate::logger::log_limited(crate::logger::Level::Warn, "status-write", Duration::from_secs(600), &format!("[BT-S401] cannot write status.json: {e}")),
            }
        }
    }

    /// `live.js` for the dashboard (live counters/graphs + settings channel).  Never fatal.
    fn publish_live(&mut self, cfg: &Config, st: &status::Status, plugs: &[crate::live::PlugLive]) {
        let now = now_unix() as u64;
        self.live.push_sample(now, if st.battery_valid { Some(st.pct) } else { None }, &st.detail, plugs);
        let d = &st.detail;
        let snap = serde_json::json!({
            "ts": now, "pid": st.pid, "version": st.version, "mode": st.mode, "poll_secs": cfg.poll_secs,
            "battery": { "valid": st.battery_valid, "pct": st.pct, "ac": st.ac, "charging": st.charging,
                "rate_mw": d.rate_mw, "voltage_mv": d.voltage_mv, "rate_mah": d.rate_mah(), "cap_mwh": d.cap_mwh, "full_mwh": d.full_mwh, "design_mwh": d.design_mwh,
                "cap_mah": d.cap_mah(), "full_mah": d.full_mah(), "design_mah": d.design_mah(), "health_pct": d.health_pct(), "cycles": d.cycles, "eta_min": d.eta_minutes(st.charging) },
            "charge": { "enabled": st.charge_enabled, "on_below": st.charge_on_below, "off_above": st.charge_off_above, "emergency": cfg.charge.emergency_on_below },
            "keep_on_paused_until": st.keep_on_paused_until,
            "net_open": self.sh.net.is_open(),
            "plugs": plugs.iter().map(|p| serde_json::json!({ "index": p.index, "name": p.name, "checked": p.checked, "online": p.online, "relay": p.relay,
                "power_w": p.power_w, "voltage_v": p.voltage_v, "current_ma": p.current_ma, "energy_wh": p.energy_wh, "keep_on": p.keep_on, "charger": p.charger, "poll_secs": p.poll_secs,
                "hold": match p.hold { Some(true) => "on", Some(false) => "off", None => "auto" } })).collect::<Vec<_>>(),
        });
        if let Err(e) = self.live.write(cfg, snap) {
            crate::logger::log_limited(crate::logger::Level::Warn, "live-write", Duration::from_secs(600), &format!("[BT-S401] cannot write live.js: {e}"));
        }
    }

    fn status_line(&mut self, cfg: &Config, batt: Option<&BatteryStatus>, last: &[Option<Reading>; 2]) {
        if cfg.status_log_secs == 0 {
            return;
        }
        if let Some(t) = self.last_status {
            if t.elapsed() < Duration::from_secs(cfg.status_log_secs) {
                return;
            }
        }
        self.last_status = Some(Instant::now());
        let mut s = match batt {
            Some(b) if !b.unknown() => format!("Battery: {}%  AC: {}  Charging: {}{}{}", b.pct, yn(b.ac), yn(b.charging),
                match self.detail.voltage_mv { Some(v) if v > 0 => format!("  {:.2}V", v as f32 / 1000.0), _ => String::new() },
                if self.cliff.margin() > 0 { format!("  (gauge margin +{})", self.cliff.margin()) } else { String::new() }),
            _ => "Battery: unknown".into(),
        };
        for i in 0..2 {
            if cfg.plugs[i].is_configured() {
                match last[i] {
                    Some(r) => s.push_str(&format!("  | Plug{}: {} {}", i + 1, if r.relay == Some(true) { "ON" } else { "OFF" },
                        r.power_dw.map(|p| format!("{:.1}W", p as f32 / 10.0)).unwrap_or_else(|| "n/a".into()))),
                    None if self.plugs[i].online.is_none() => s.push_str(&format!("  | Plug{}: not checked yet", i + 1)),
                    None => s.push_str(&format!("  | Plug{}: OFFLINE", i + 1)),
                }
            }
        }
        log_info!("{s}");
    }

    fn maybe_archive(&mut self, cfg: &Config) {
        if !cfg.archive.auto_archive {
            return;
        }
        let due = match self.last_archive {
            None => self.started.elapsed() > Duration::from_secs(120),
            Some(t) => t.elapsed() > Duration::from_secs(24 * 3600),
        };
        if !due {
            return;
        }
        self.last_archive = Some(Instant::now());
        let cfg = cfg.clone();
        let _ = std::thread::Builder::new().name("archive".into()).stack_size(512 * 1024).spawn(move || {
            crate::archive::run(&cfg, false);
        });
    }
}

fn yn(b: bool) -> &'static str {
    if b { "yes" } else { "no" }
}

/// Report a failed append once per 10 minutes per stream (a full disk would otherwise write 3 lines
/// every cycle).  Codes: BT-W703 clock out of range, BT-S401 any other I/O failure.
fn write_err(stream: &str, e: &std::io::Error) {
    let code = if e.kind() == std::io::ErrorKind::InvalidData && e.to_string().contains("BT-W703") { "" } else { "[BT-S401] " };
    crate::logger::log_limited(crate::logger::Level::Error, &format!("write-{stream}"), Duration::from_secs(600),
        &format!("{code}{stream} write failed: {e}"));
}

fn poll_one(sh: &Shared, pc: &PlugCfg, budget: Duration) -> Result<Reading, String> {
    // ISOLATION: never talk to a device that is not the one configured for THIS plug (DHCP shuffle).
    if let crate::netwatch::Identity::Mismatch(found) = crate::netwatch::verify_identity(pc) {
        return Err(format!("[BT-P108] {} now belongs to another device (MAC {found}, expected {})", pc.ip, pc.mac));
    }
    let ver = match sh.version_for(pc) {
        Some(v) => v,
        None => {
            // protocol_version = auto → probe 3.5, 3.4, 3.3 once and cache the winner.
            let base = plug::device_for(pc, Version::V35)?;
            match probe_version(&base, budget.min(Duration::from_millis(2000))) {
                Some((v, dps)) => {
                    log_info!("Plug {} protocol auto-detected: v{}", pc.index, v.label());
                    sh.versions.lock().unwrap_or_else(|e| e.into_inner())[pc.index as usize - 1] = Some(v);
                    return Ok(plug::reading_from_dps(pc, &dps));
                }
                None => return Err("[BT-P106] protocol auto-detect failed (no reply on 3.5/3.4/3.3)".into()),
            }
        }
    };
    let dev = plug::device_for(pc, ver)?;
    dev.status(budget).map(|d| plug::reading_from_dps(pc, &d)).map_err(|e| e.to_string())
}

/// Called from the UI thread on `PBT_APMSUSPEND`: switch the charger OFF *now*,
/// before Windows powers the NIC down.  Blocks at most `~budget` (Windows gives
/// WM_POWERBROADCAST handlers only a couple of seconds).
pub fn handle_suspend(sh: &Arc<Shared>, budget: Duration) {
    let cfg = sh.cfg();
    log_info!("💤 System going to sleep / hibernate");
    {
        let b = sh.tray.lock().unwrap_or_else(|e| e.into_inner()).clone();
        sh.suspend_pct.store(if b.valid && !b.ac { b.pct } else { 255 }, Ordering::Relaxed);
    }
    if !cfg.charge.enabled || !cfg.charge.off_on_suspend {
        return;
    }
    let pc = cfg.plugs[cfg.charge.target_plug as usize - 1].clone();
    if !pc.is_configured() {
        return;
    }
    let pct = sh.tray.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if pct.valid && cfg.charge.emergency_on_below > 0 && pct.pct <= cfg.charge.emergency_on_below {
        log_warn!("💤 Battery at {}% ≤ emergency threshold — leaving charger ON during sleep", pct.pct);
        return;
    }
    let Some(ver) = sh.version_for(&pc) else {
        log_warn!("💤 Protocol not yet detected — cannot switch plug OFF before sleep");
        return;
    };
    let Ok(dev) = plug::device_for(&pc, ver) else { return };
    let (tx, rx) = channel();
    let b = budget.saturating_sub(Duration::from_millis(200));
    let _ = std::thread::Builder::new().name("suspend-off".into()).spawn(move || {
        let _ = tx.send(plug::quick_off(&dev, &pc, b));
    });
    match rx.recv_timeout(budget) {
        Ok(Ok(())) => log_info!("💤 Plug turned OFF (sleep/hibernate pre-command)"),
        Ok(Err(e)) => {
            log_warn!("💤 Fast plug-off failed: {e}");
            alerts::write_alert_file(&cfg.log_dir, "⚠ Battery Telemetry — Sleep warning",
                "Could not turn the charger plug OFF before sleep/hibernate. Charger may still be connected.");
        }
        Err(_) => log_warn!("💤 Plug-off did not finish within {}s", budget.as_secs()),
    }
    let mut st = sh.charger.lock().unwrap_or_else(|e| e.into_inner());
    st.last_commanded = Some(false);
    st.last_switch = None;
    st.fails = 0; // post-wake enforcement must try immediately, not wait out an old backoff
    st.last_fail = None;
}

fn learned_path(dir: &std::path::Path) -> PathBuf { dir.join("control").join("cliff.json") }
/// The remembered gauge margin survives restarts for LEARNED_MAX_AGE_DAYS.
fn load_learned(dir: &std::path::Path) -> u8 {
    let Ok(t) = std::fs::read_to_string(learned_path(dir)) else { return 0 };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&t) else { return 0 };
    let age = (now_unix() as u64).saturating_sub(v["ts"].as_u64().unwrap_or(0));
    if age > crate::cliff::LEARNED_MAX_AGE_DAYS * 86400 { return 0; }
    v["learned"].as_u64().unwrap_or(0).min(crate::cliff::MAX_MARGIN as u64) as u8
}
fn save_learned(dir: &std::path::Path, learned: u8) {
    let p = learned_path(dir);
    let _ = std::fs::create_dir_all(p.parent().unwrap_or(std::path::Path::new(".")));
    let _ = std::fs::write(p, serde_json::json!({ "learned": learned, "ts": now_unix() }).to_string());
}

/// Move a handled inbox file into `<inbox>/<sub>/` under a unique name (never deleted).
fn move_aside(inbox: &std::path::Path, f: &std::path::Path, sub: &str) {
    let dir = inbox.join(sub);
    let _ = std::fs::create_dir_all(&dir);
    let name = f.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "file.json".into());
    let _ = std::fs::rename(f, dir.join(format!("{}_{name}", now_unix())));
}

struct RescueJob { pc: PlugCfg, base: String, cur: String }

fn rescue_test_mode() -> bool { cfg!(debug_assertions) && std::env::var("BT_TEST_RESCUE_HOSTS").is_ok() }
fn rescue_after() -> Duration {
    #[cfg(debug_assertions)]
    if let Some(n) = std::env::var("BT_TEST_RESCUE_AFTER").ok().and_then(|v| v.parse::<u64>().ok()) { return Duration::from_secs(n); }
    Duration::from_secs(90)
}
fn rescue_every() -> Duration {
    #[cfg(debug_assertions)]
    if let Some(n) = std::env::var("BT_TEST_RESCUE_EVERY").ok().and_then(|v| v.parse::<u64>().ok()) { return Duration::from_secs(n); }
    Duration::from_secs(300)
}
fn rescue_hosts() -> Vec<std::net::Ipv4Addr> {
    #[cfg(debug_assertions)]
    if let Ok(v) = std::env::var("BT_TEST_RESCUE_HOSTS") { return v.split(',').filter_map(|x| x.trim().parse().ok()).collect(); }
    crate::rescue::scan_hosts(&crate::netwatch::adapters())
}

fn alias_marker(sh: &Shared) -> PathBuf { sh.cfg().log_dir.join("control").join("lan_alias.json") }

/// Delete a temporary secondary IP (Windows) and forget it.
pub fn remove_alias(sh: &Shared, plan: &crate::rescue::AliasPlan) {
    if cfg!(windows) {
        let (ok, out) = crate::ops::run_tool_pub("netsh", &["interface", "ipv4", "delete", "address", &format!("name={}", plan.adapter), &format!("address={}", plan.ip)]);
        if ok { log_info!("[BT-N307] temporary address {} removed from '{}'", plan.ip, plan.adapter); }
        else { log_warn!("[BT-N307] could not remove the temporary address {} from '{}': {}", plan.ip, plan.adapter, out.trim()); }
    }
    *sh.alias.lock().unwrap_or_else(|e| e.into_inner()) = None;
    let _ = std::fs::remove_file(alias_marker(sh));
}

/// At service start: an alias left behind by a crashed run (the marker) is removed.
fn cleanup_stale_alias(sh: &Shared) {
    let Ok(t) = std::fs::read_to_string(alias_marker(sh)) else { return };
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(&t) {
        if let (Some(a), Some(ip)) = (v["adapter"].as_str(), v["ip"].as_str().and_then(|s| s.parse().ok())) {
            if crate::netwatch::safe_name(a) { remove_alias(sh, &crate::rescue::AliasPlan { adapter: a.into(), ip, prefix: 24 }); return; }
        }
    }
    let _ = std::fs::remove_file(alias_marker(sh));
}

fn try_alias(sh: &Shared, base: &[String]) {
    if sh.alias.lock().unwrap_or_else(|e| e.into_inner()).is_some() || !cfg!(windows) { return; }
    let ips: Vec<std::net::Ipv4Addr> = base.iter().filter_map(|s| s.parse().ok()).collect();
    let ads = crate::netwatch::adapters();
    let Some(plan) = crate::rescue::alias_plan(&ads, &ips, &|ip| crate::netwatch::arp_lookup(ip).is_some()) else { return };
    let (ok, out) = crate::ops::run_tool_pub("netsh", &["interface", "ipv4", "add", "address", &format!("name={}", plan.adapter), &format!("address={}", plan.ip),
        "mask=255.255.255.0", "skipassource=true", "store=active"]);
    if !ok {
        log_warn!("[BT-N307] could not add a temporary address {} on '{}': {}", plan.ip, plan.adapter, out.trim());
        return;
    }
    log_warn!("[BT-N307] the laptop is not on the plugs' subnet - added the TEMPORARY address {}/{} on '{}' (never used for internet traffic; removed automatically when no longer needed)", plan.ip, plan.prefix, plan.adapter);
    let _ = std::fs::create_dir_all(alias_marker(sh).parent().unwrap_or(std::path::Path::new(".")));
    let _ = std::fs::write(alias_marker(sh), serde_json::json!({ "adapter": plan.adapter, "ip": plan.ip.to_string() }).to_string());
    *sh.alias.lock().unwrap_or_else(|e| e.into_inner()) = Some(plan);
}

fn rescue_worker(sh: Arc<Shared>, tx: Sender<Event>, jobs: Vec<RescueJob>, alias_ok: bool, base: Vec<String>) {
    let hosts = rescue_hosts();
    for j in &jobs {
        if sh.stop.load(Ordering::Relaxed) { return; }
        let ver = sh.version_for(&j.pc);
        if j.cur != j.base {
            if let Ok(b) = j.base.parse() {
                if crate::rescue::identify(b, &j.pc, ver) { let _ = tx.send(Event::PlugFound { plug: j.pc.index, ip: j.base.clone() }); continue; }
            }
        }
        match crate::rescue::locate(&j.pc, &hosts, ver, &sh.stop) {
            Some(ip) if ip.to_string() != j.cur => { let _ = tx.send(Event::PlugFound { plug: j.pc.index, ip: ip.to_string() }); }
            Some(ip) => log_info!("[BT-N306] plug {} answers at {ip}: the address is fine, the problem is something else (power, Wi-Fi signal or the plug itself)", j.pc.index),
            None => {
                log_warn!("[BT-N306] plug {} '{}' was not found on the {} scanned local address(es)", j.pc.index, j.pc.name, hosts.len());
                if alias_ok { try_alias(&sh, &base); }
            }
        }
    }
}

/// Remember the last config that parsed and validated (next to config.ini, which `secure` makes admin-only), so a
/// service restart after a bad hand edit can still start (see main.rs `load_cfg_for_service`).
pub fn save_last_good(cfg: &Config) {
    if let Ok(t) = Config::read_text(&cfg.path) {
        let p = cfg.path.with_file_name("config.lastgood.ini");
        if std::fs::read_to_string(&p).map(|o| o != t).unwrap_or(true) {
            let _ = std::fs::write(&p, t);
        }
    }
}
