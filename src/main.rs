//! Battery Telemetry — single native binary (no Python, no runtime).
//!
//! Subcommands (default `run`):
//! (Authoritative list: the HELP constant below. Developer guide: DEVELOPER.md.)
//!   run [--console] [--debug]   foreground daemon (tray icon on Windows)
//!   start | stop | status       lifecycle helpers (graceful stop via WM_CLOSE)
//!   plug <1|2> [on|off|status]  talk to a plug directly (diagnostics)
//!   dashboard [--no-open]       export + open the self-contained HTML dashboard
//!   export [csv|json] [out]     dump merged data
//!   logs-zip [--reveal]         ZIP all logs into <log folder>\BatteryTelemetry_logs_<time>.zip
//!   backfill status|run         find / fetch missing plug history after a network outage
//!   archive [--all]             quarterly 7-Zip archival now
//!   check-config                validate config.ini
//!   gen-demo [days]             synthetic data (incl. unmetered plug 2) into the log dir
//! Global option: --config <path>

mod alerts;
mod archive;
mod backfill;
mod battery;
mod cfgedit;
mod cloud;
mod charging;
mod cliff;
mod config;
mod control;
mod engine;
mod errcodes;
mod export;
mod health;
mod hw;
mod hwnative;
mod fonts;
mod history;
mod keepon;
mod maint;
mod live;
#[cfg(test)]
mod fuzz_tests;
mod logger;
mod logzip;
mod ops;
mod plug;
mod netwatch;
mod records;
mod rescue;
mod service;
mod settings;
mod status;
mod storage;
mod timeutil;
mod tuya;
mod workers;
#[cfg(windows)]
mod win;

use config::Config;
use records::*;
use std::path::PathBuf;
use std::time::Duration;
use storage::{Storage, Stream};

/// Flags that take a value (the value must not be mistaken for a command word).
const VALUE_FLAGS: &[&str] = &["--config", "--log-dir", "--archive-dir", "--export-dir", "--tab", "--out", "--get", "--script", "--python", "--credentials"];

/// Value of `--flag value` (None when absent).
fn flag_value(args: &[String], f: &str) -> Option<String> {
    args.iter().position(|a| a == f).and_then(|i| args.get(i + 1)).cloned()
}

/// PATH PRECEDENCE (every data/export location): command-line flag > environment variable >
/// config.ini > built-in default.  Flags are turned into the environment variables that
/// config.rs reads, so the live config reload and every sub-command see the same answer.
fn apply_path_flags(args: &[String]) {
    for (flag, var) in [("--log-dir", "BT_LOG_DIR"), ("--archive-dir", "BT_ARCHIVE_DIR"), ("--export-dir", "BT_EXPORT_DIR")] {
        if let Some(v) = flag_value(args, flag) { std::env::set_var(var, v); }
    }
}

fn config_path(args: &[String]) -> PathBuf {
    if let Some(p) = flag_value(args, "--config") {
        return PathBuf::from(p);
    }
    if let Some(p) = std::env::var("BT_CONFIG").ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty()) {
        return PathBuf::from(config::expand_env(&p));
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(d) = exe.parent() {
            let p = d.join("config.ini");
            if p.exists() {
                return p;
            }
        }
    }
    PathBuf::from("config.ini")
}

fn load_cfg(args: &[String]) -> Result<Config, String> {
    let p = config_path(args);
    Config::load(&p)
}

fn fatal(msg: &str) -> ! {
    eprintln!("ERROR: {msg}");
    std::process::exit(2);
}

fn main() {
    #[cfg(windows)]
    win::harden_process();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let pos: Vec<&String> = {
        let mut v = vec![];
        let mut skip = false;
        for a in &args {
            if skip { skip = false; continue; }
            if VALUE_FLAGS.contains(&a.as_str()) { skip = true; continue; }
            if a.starts_with("--") { continue; }
            v.push(a);
        }
        v
    };
    apply_path_flags(&args);
    let flag = |f: &str| args.iter().any(|a| a == f);
    // A dashboard link (`batterytelemetry:…`) handed to THIS program instead of the tray applet: Windows does that when the
    // link type was once associated with battery_telemetry.exe (an "Open with" choice or an old registration).  Before
    // v2.4 that ended in "unknown command" and the user saw an error; now the link is passed on to the real handler.
    if let Some(link) = args.iter().find(|a| a.trim().trim_matches('"').to_ascii_lowercase().starts_with("batterytelemetry:")) {
        std::process::exit(forward_link(link, &args));
    }
    // `--version` / `--help` are flags, so the positional parser above drops them; without this they fell through to
    // the default command `run` and STARTED THE DAEMON instead of printing (found by the v2.4 Windows CI smoke test).
    let early = match args.first().map(|s| s.as_str()) { Some("--version") | Some("-V") => Some("version"), Some("--help") | Some("-h") => Some("help"), _ => None };
    let cmd = early.unwrap_or_else(|| pos.first().map(|s| s.as_str()).unwrap_or("run"));
    let code = match cmd {
        "run" => cmd_run(&args, flag("--console"), flag("--debug")),
        "start" => cmd_start(&args),
        "stop" => cmd_stop(),
        "status" => cmd_status(&args),
        "plug" => cmd_plug(&args, &pos[1..]),
        "dashboard" => cmd_dashboard(&args, !flag("--no-open")),
        "view" => cmd_view(&args),
        "export" => cmd_export(&args, &pos[1..]),
        "archive" => cmd_archive(&args, flag("--all")),
        "check-config" => cmd_check(&args),
        "gen-demo" => cmd_demo(&args, &pos[1..]),
        "config" => cmd_config(&args, &pos[1..]),
        "explain" => cmd_explain(&args, &pos[1..]),
        "hash" => cmd_hash(&pos[1..]),
        "secure" => cmd_secure(&args),
        "service-run" => cmd_service_run(&args),
        "keepon" => cmd_keepon(&args, &pos[1..]),
        "paths" => cmd_paths(&args),
        "plug-hold" => cmd_plug_hold(&args, &pos[1..]),
        "restart" => match ops::restart(&config_path(&args)) { Ok(l) => { for x in l { println!("{x}"); } 0 } Err(e) => { eprintln!("ERROR: {e}"); 1 } },
        "backfill" => cmd_backfill(&args, &pos[1..]),
        "logs-zip" => cmd_logs_zip(&args, flag("--reveal")),
        "verify" => cmd_verify(&args, flag("--repair")),
        "merge-logs" => cmd_merge_logs(&args, &pos[1..], flag("--dry-run")),
        "import" => cmd_import(&args, &pos[1..], flag("--dry-run"), flag("--force")),
        "import-cloud" => cmd_import_cloud(&args, &pos[1..], flag("--dry-run")),
        "cloud" => cmd_cloud(&args),
        "health" => cmd_health(&args, &pos[1..]),
        "telemetry" => cmd_telemetry(&args, &pos[1..]),
        "report" => cmd_report(&args, pos.get(1).map(|s| s.as_str())),
        "plug-enable" => {
            let n = pos.get(1).and_then(|v| v.parse::<usize>().ok()).unwrap_or(0);
            match ops::plug_enable(&config_path(&args), n, args.iter().any(|a| a == "--force")) { Ok(_) => 0, Err(e) => { eprintln!("ERROR: {e}"); 1 } }
        }
        "setup" => match ops::wizard(&config_path(&args)) { Ok(_) => 0, Err(e) => { eprintln!("{e}"); 1 } },
        "install" => { let cfg = match load_cfg(&args) { Ok(c) => c, Err(e) => fatal(&e) }; match ops::install(&cfg, &config_path(&args)) { Ok(l) => { for x in l { println!("{x}"); } 0 } Err(e) => { eprintln!("ERROR: {e}"); 1 } } }
        "uninstall" => match ops::uninstall() { Ok(l) => { for x in l { println!("{x}"); } 0 } Err(e) => { eprintln!("ERROR: {e}"); 1 } },
        "maintenance" => cmd_maint(&args, &pos[1..]),
        "update" => cmd_update(&args, &pos[1..]),
        "migrate" => { for l in ops::migrate_from_batteryguard() { println!("{l}"); } 0 }
        "doctor" => { let cfg = match load_cfg(&args) { Ok(c) => c, Err(e) => fatal(&e) }; if ops::doctor(&cfg, &config_path(&args)) { println!("\nAll critical checks passed."); 0 } else { println!("\nSome checks FAILED."); 1 } }
        "help" | "-h" | "--help" | "/?" => { print!("{}", HELP); 0 }
        "version" | "--version" => { println!("battery_telemetry {}", env!("CARGO_PKG_VERSION")); 0 }
        other => { eprintln!("unknown command '{other}'\n{HELP}"); 2 }
    };
    std::process::exit(code);
}

const HELP: &str = "battery_telemetry <command> [--config path]
  run [--console] [--debug]   start/stop/status      install/uninstall
  plug-hold <1|2> on|off|auto manual switch for a plug (automatic rules ignore it)   restart   restart the service
  maintenance [on|off]        update <exe|dir> [--sha256 H] [--rollback]
  config list|get|set|edit    setup (wizard)         doctor        migrate
  plug <1|2> [on|off|status]  dashboard [--no-open]  export csv|json [file]
  logs-zip [--reveal]         ZIP all logs into the log folder
  backfill status|run [--force]   find / fetch missing plug history after an outage
  archive [--all]             check-config           secure        hash <file>
  plug-enable <1|2> [--force]   keepon pause <min>|resume|status
  import <history.json> [--dry-run] [--force]   report [out.csv]   (daily summary)
  import-cloud <bt_cloudstats.json> [--dry-run]   cloud   (list the stored Tuya-cloud history per device)
  health [report|json|import [battery-report.xml]|test snapshot|capacity|resistance|import|cancel]
  telemetry [status|probe|import|archive|cancel]
  explain [BT-Xnnn|--markdown]   gen-demo [days]     version   (tray icon preview: battery_tray.exe --png <pct> <out.png>)
Docs: README.md (users)  DEVELOPER.md (developers, error-code table)\n";

// ───────────────────────────── run ─────────────────────────────

/// Load config.ini; if it is broken (hand edit before a reboot/crash) fall back to the last config
/// that was valid (`config.lastgood.ini`, written by the engine) so monitoring still comes up.
fn load_cfg_with_fallback(args: &[String]) -> Result<config::Config, String> {
    match load_cfg(args) {
        Ok(c) => Ok(c),
        Err(e) => {
            let path = config_path(args);
            let good = path.with_file_name("config.lastgood.ini");
            match config::Config::read_text(&good).and_then(|t| config::Config::from_text(&t, &path)) {
                Ok(c) => {
                    eprintln!("[BT-K302] config.ini is invalid ({e}) — using the last good configuration");
                    Ok(c)
                }
                Err(_) => Err(e),
            }
        }
    }
}

type Started = (std::sync::Arc<engine::Shared>, std::sync::mpsc::Sender<engine::Event>, std::thread::JoinHandle<()>);

/// Everything both entry points (foreground `run` and the service) share: maintenance check, config,
/// single-instance guard, logging, engine start.  Returns the guard to keep alive for the process.
fn prepare(args: &[String], console: bool, debug: bool, mode: &'static str) -> Result<(Started, Option<Guard>), String> {
    if ops::in_maintenance(&config_path(args)) {
        return Err("[BT-M801] Maintenance mode is ON (MAINTENANCE file next to config.ini). Not starting. Run: battery_telemetry maintenance off".into());
    }
    let cfg = load_cfg_with_fallback(args)?;
    #[cfg(windows)]
    let guard = match win::single_instance_guard() {
        Some(g) => Some(Guard(g)),
        None => return Err("[BT-I001] Already running (service or another copy, in this or another Windows session).".into()),
    };
    #[cfg(not(windows))]
    let guard = None;
    logger::init(&cfg.log_dir, console, debug || cfg.log_debug);
    std::panic::set_hook(Box::new(|info| {
        log_crit!("PANIC: {info}");
    }));
    let started = engine::start(cfg, mode).map_err(|e| format!("engine start failed: {e}"))?;
    Ok((started, guard))
}

/// Keeps the single-instance mutex handle alive (never closed explicitly; the OS releases it at exit).
#[allow(dead_code)]
struct Guard(#[cfg(windows)] windows_sys::Win32::Foundation::HANDLE, #[cfg(not(windows))] ());
#[cfg(windows)]
unsafe impl Send for Guard {}

fn cmd_run(args: &[String], console: bool, debug: bool) -> i32 {
    #[cfg(windows)]
    if !console { win::detach_console(); }
    #[cfg(windows)]
    alerts::set_popups(true); // foreground mode runs in a user session: message boxes work
    let ((sh, tx, handle), _guard) = match prepare(args, console, debug, "console") {
        Ok(x) => x,
        Err(e) => {
            eprintln!("{e}");
            #[cfg(windows)]
            if !console { alerts::message_box("Battery Telemetry", &e); }
            return if e.contains("BT-M801") { 0 } else if e.contains("BT-I001") { 1 } else { 3 };
        }
    };
    #[cfg(windows)]
    {
        let code = win::run(sh, tx, handle, console);
        logger::log(logger::Level::Info, "Exited cleanly");
        code
    }
    #[cfg(not(windows))]
    {
        // Headless (Linux test harness): graceful stop by creating <log_dir>/STOP.
        let stop = sh.cfg().log_dir.join("STOP");
        let resume = sh.cfg().log_dir.join("RESUME"); // test hook: simulates wake-from-hibernate
        let _ = std::fs::remove_file(&stop);
        while !handle.is_finished() {
            if resume.exists() {
                let _ = std::fs::remove_file(&resume);
                let _ = tx.send(engine::Event::Resume);
            }
            if stop.exists() {
                let _ = std::fs::remove_file(&stop);
                let _ = tx.send(engine::Event::Quit);
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let _ = handle.join();
        0
    }
}

/// Entry point used by the Service Control Manager (`sc start` / boot).  Never run by hand.
fn cmd_service_run(args: &[String]) -> i32 {
    #[cfg(windows)]
    {
        let a = args.to_vec();
        service::run(Box::new(move || {
            let (started, guard) = prepare(&a, false, false, "service")?;
            std::mem::forget(guard); // lives as long as the process
            logger::log(logger::Level::Info, "Started by the Windows Service Control Manager");
            Ok(started)
        }))
    }
    #[cfg(not(windows))]
    { let _ = args; eprintln!("service-run is Windows-only"); 1 }
}

fn cmd_start(args: &[String]) -> i32 {
    #[cfg(windows)]
    {
        match service::state() {
            service::State::Running => { println!("Already running (service)."); return 0; }
            service::State::NotInstalled => {}
            _ => {
                return match service::start(Duration::from_secs(20)) {
                    Ok(_) => { println!("Service started."); 0 }
                    Err(e) => { eprintln!("ERROR: {e}"); 1 }
                };
            }
        }
        // No service installed (e.g. before `install`): foreground fallback, detached.
        if win::is_running() { println!("Already running."); return 0; }
        let exe = std::env::current_exe().unwrap_or_default();
        let mut a: Vec<&str> = vec!["run"];
        if let Some(i) = args.iter().position(|x| x == "--config") {
            a.push("--config");
            if let Some(p) = args.get(i + 1) { a.push(p); }
        }
        match win::spawn_detached(&exe, &a) {
            Ok(_) => { println!("Started in the background (no service installed — run `install` for start-at-boot)."); 0 }
            Err(e) => { eprintln!("start failed: {e}"); 1 }
        }
    }
    #[cfg(not(windows))]
    { let _ = args; eprintln!("start is Windows-only; use `run &`"); 1 }
}

fn cmd_stop() -> i32 {
    #[cfg(windows)]
    {
        if matches!(service::state(), service::State::Running | service::State::StartPending) {
            return match service::stop(Duration::from_secs(25)) {
                Ok(_) => { println!("Service stopped (streams flushed). It will start again at next boot unless you use `maintenance on`."); 0 }
                Err(e) => { eprintln!("ERROR: {e}"); 1 }
            };
        }
        if !win::is_running() { println!("Not running."); return 0; }
        if win::stop_running(Duration::from_secs(15)) { println!("Stopped (streams flushed)."); 0 }
        else { eprintln!("Did not stop within 15 s. Last resort: taskkill /F /IM battery_telemetry.exe"); 1 }
    }
    #[cfg(not(windows))]
    { eprintln!("stop is Windows-only (headless: create <log_dir>/STOP)"); 1 }
}

/// v2.5 battery health.  `report`/`json` analyse the stored history locally (read-only); `import <xml>` appends a
/// saved Windows battery report; `test <name>` / `import` without a file ask the running service.
fn cmd_health(args: &[String], pos: &[&String]) -> i32 {
    let cfg = match load_cfg(args) { Ok(c) => c, Err(e) => fatal(&e) };
    let current = || if cfg.battery_enabled { battery::read_detail().filter(|d| d.full_mwh.is_some()) } else { None };
    let ask = |name: &str| -> i32 {
        if !health::valid_test(name) { eprintln!("unknown test '{name}'. Tests: {}", health::TESTS.iter().map(|t| t.0).collect::<Vec<_>>().join(", ")); return 2; }
        let p = cfg.log_dir.join("control").join(health::REQUEST);
        match std::fs::write(&p, name) {
            Ok(()) => { println!("Requested '{name}' from the service. Results appear in the dashboard (Health) and in `battery_telemetry health`."); 0 }
            Err(e) => { eprintln!("ERROR: cannot write {}: {e}", p.display()); 1 }
        }
    };
    match pos.first().map(|s| s.as_str()).unwrap_or("report") {
        "report" => { print!("{}", health::render_text(&health::analyse(&health::Db::load(&cfg.log_dir), timeutil::now_unix(), current().as_ref()))); 0 }
        "json" => { println!("{}", health::analyse(&health::Db::load(&cfg.log_dir), timeutil::now_unix(), current().as_ref())); 0 }
        "import" => match pos.get(1) {
            None => ask("import"),
            Some(f) => {
                let rep = match std::fs::read(f).map_err(|e| e.to_string()).and_then(|b| health::parse_windows_report(&String::from_utf8_lossy(&b))) { Ok(r) => r, Err(e) => { eprintln!("ERROR: {e}"); return 1; } };
                let recs = health::import_records(&rep, timeutil::now_unix(), &health::known_windows(&cfg.log_dir));
                let mut db = health::Db::load(&cfg.log_dir);
                match db.append(recs) {
                    Ok(n) => { println!("Imported {} new record(s) ({} history entries in the report).", n.saturating_sub(1), rep.history.len()); 0 }
                    Err(e) => { eprintln!("ERROR: {e}"); 1 }
                }
            }
        },
        "test" => ask(pos.get(1).map(|s| s.as_str()).unwrap_or("")),
        other => { eprintln!("unknown health command '{other}' (report | json | import [file] | test <name>)"); 2 }
    }
}

/// v2.6 laptop hardware telemetry.  `status` reads the stored history (read-only); `probe` lists the native sources
/// on this machine; `import` / `archive` / `cancel` ask the running service (one writer for the history files).
fn cmd_telemetry(args: &[String], pos: &[&String]) -> i32 {
    let cfg = match load_cfg(args) { Ok(c) => c, Err(e) => fatal(&e) };
    let ask = |w: &str| -> i32 {
        let p = cfg.log_dir.join("control").join(hw::JOB_REQ);
        match std::fs::write(&p, w) {
            Ok(()) => { println!("Requested '{w}' from the service. Progress appears on the dashboard (Data & archives) and in daemon.log."); 0 }
            Err(e) => { eprintln!("ERROR: cannot write {}: {e}", p.display()); 1 }
        }
    };
    match pos.first().map(|s| s.as_str()).unwrap_or("status") {
        "status" => {
            let info: serde_json::Value = serde_json::from_str(&hw::info_json(&cfg)).unwrap_or_default();
            let od = hw::ohm_dir(&cfg);
            println!("Open Hardware Monitor folder: {}", od.as_ref().map(|p| p.display().to_string()).unwrap_or_else(|| if cfg.telemetry.ohm_auto { "auto (Open Hardware Monitor is not running)".into() } else { "(not set)".into() }));
            let minutes = info["minutes"].as_u64().unwrap_or(0);
            println!("Stored laptop telemetry: {minutes} minutes");
            if let (Some(a), Some(b)) = (info["first"].as_u64(), info["last"].as_u64()) {
                println!("  from {} to {}", timeutil::local_civil(a as u32).stamp(), timeutil::local_civil(b as u32).stamp());
                let imp = info["minutes_imported"].as_u64().unwrap_or(0);
                println!("  imported from history: {imp} · live: {}", minutes - imp.min(minutes));
            }
            if let Some(d) = &od {
                let c = timeutil::local_civil(timeutil::now_unix());
                let (s, errs) = hw::sources(d, (c.year, c.month as u32, c.day as u32));
                println!("Open Hardware Monitor days available: {} ({} in zip archives){}", s.len(), s.iter().filter(|x| matches!(x, hw::Source::Zip(..))).count(),
                    if errs.is_empty() { String::new() } else { format!(" — problems: {}", errs.join("; ")) });
            }
            for (n, b) in hw::archives(&cfg.archive.archive_dir) { println!("  archive {n}: {:.1} MB", b as f64 / 1e6); }
            0
        }
        "probe" => { println!("{}", hwnative::probe()); 0 }
        w @ ("import" | "archive" | "cancel") => ask(w),
        other => { eprintln!("unknown telemetry command '{other}' (status | probe | import | archive | cancel)"); 2 }
    }
}

fn cmd_status(args: &[String]) -> i32 {
    let cfg = match load_cfg(args) { Ok(c) => c, Err(e) => fatal(&e) };
    #[cfg(windows)]
    {
        println!("Service : {}", service::state().label());
        if win::is_running() && service::state() != service::State::Running { println!("Process : running in the foreground"); }
    }
    match status::read(&cfg.log_dir) {
        Some(s) => {
            let age = (timeutil::now_unix() as u64).saturating_sub(s.ts);
            println!("Daemon  : {} (heartbeat {age} s ago, pid {}, v{}, {})", if status::is_stale(&s, timeutil::now_unix() as u64) { "NOT RESPONDING / stopped" } else { "alive" }, s.pid, s.version, s.mode);
            if s.battery_valid {
                println!("Battery : {}% {}", s.pct, if s.charging { "charging" } else if s.ac { "plugged in" } else { "on battery" });
                let d = &s.detail;
                if let (Some(mah), Some(mw)) = (d.rate_mah(), d.rate_mw) {
                    println!("Rate    : {:+} mAh/h ({:+.1} W){}", mah, mw as f64 / 1000.0, d.eta_minutes(s.charging).map(|m| format!(", about {} h {:02} min {}", m / 60, m % 60, if s.charging { "to full" } else { "left" })).unwrap_or_default());
                }
                if let (Some(c), Some(f)) = (d.cap_mah(), d.full_mah()) {
                    println!("Capacity: {c} / {f} mAh now{}{}", d.health_pct().map(|h| format!(", health {h}% of design")).unwrap_or_default(), d.cycles.map(|c| format!(", {c} cycles")).unwrap_or_default());
                }
            }
            for p in &s.plugs {
                println!("Plug {}  : {} — {}{}{}", p.index, p.name, if p.online { "online" } else if !p.checked { "not checked yet (service just started or waiting for the network)" } else { "OFFLINE" },
                    match p.relay { Some(true) => ", relay ON", Some(false) => ", relay OFF", None => "" },
                    p.power_w.map(|w| format!(", {w:.1} W")).unwrap_or_default());
            }
        }
        None => println!("Daemon  : no status.json yet (never started?)"),
    }
    println!("Config  : {}", cfg.path.display());
    println!("Logs    : {}", cfg.log_dir.display());
    for s in Stream::ALL {
        let months = storage::list_months(&cfg.log_dir, s);
        let bytes: u64 = months.iter().filter_map(|m| std::fs::metadata(storage::path_for(&cfg.log_dir, s, m)).ok()).map(|m| m.len()).sum();
        println!("  {:<8} {} month file(s), {} bytes", s.prefix(), months.len(), bytes);
    }
    if let Ok(t) = std::fs::read_to_string(cfg.log_dir.join("daemon.log")) {
        println!("--- last log lines ---");
        let l: Vec<&str> = t.lines().collect();
        for x in &l[l.len().saturating_sub(8)..] { println!("{x}"); }
    }
    0
}

// ───────────────────────────── paths ─────────────────────────────

/// `paths [--get config|log|archive|export|tray]` — shows where everything lives and WHY (which
/// setting decided).  Scripts use `--get` to learn the configured folders instead of guessing.
fn cmd_paths(args: &[String]) -> i32 {
    let cfg_path = config_path(args);
    let cfg = match Config::load(&cfg_path) { Ok(c) => c, Err(e) => fatal(&e) };
    let src = |flag: &str, var: &str, ini: &str| -> String {
        if args.iter().any(|a| a == flag) { format!("flag {flag}") }
        else if std::env::var(var).map_or(false, |v| !v.trim().is_empty()) { format!("environment {var}") }
        else { ini.to_string() }
    };
    let cfg_src = if args.iter().any(|a| a == "--config") { "flag --config" } else if std::env::var("BT_CONFIG").is_ok() { "environment BT_CONFIG" } else { "next to the program (default)" };
    let tray = std::env::var_os("APPDATA").map(|a| PathBuf::from(a).join("BatteryTelemetry").join("tray.ini")).unwrap_or_else(|| PathBuf::from("(Windows only) %APPDATA%\\BatteryTelemetry\\tray.ini"));
    let rows: [(&str, &str, PathBuf, String); 5] = [
        ("config", "Settings file", cfg_path.clone(), cfg_src.to_string()),
        ("log", "Data/log folder", cfg.log_dir.clone(), src("--log-dir", "BT_LOG_DIR", "config.ini [DAEMON] log_directory")),
        ("archive", "Archive folder", cfg.archive.archive_dir.clone(), src("--archive-dir", "BT_ARCHIVE_DIR", "config.ini [ARCHIVAL] archive_directory")),
        ("export", "Exports / dashboard / reports", cfg.export_dir.clone(), src("--export-dir", "BT_EXPORT_DIR", "config.ini [PATHS] export_directory")),
        ("tray", "Taskbar applet settings", tray, "per-user (APPDATA)".to_string()),
    ];
    if let Some(w) = flag_value(args, "--get") {
        // v2.6.1: also the Open Hardware Monitor folder in effect (auto = the running OpenHardwareMonitor.exe)
        if w == "ohm" { return match hw::ohm_dir(&cfg) { Some(p) => { println!("{}", p.display()); 0 } None => { eprintln!("Open Hardware Monitor folder not set and not running"); 1 } }; }
        return match rows.iter().find(|r| r.0 == w) { Some(r) => { println!("{}", r.2.display()); 0 } None => { eprintln!("--get: choose config|log|archive|export|tray|ohm"); 2 } };
    }
    for (_, label, path, why) in &rows { println!("{label:<30} {}\n{:<30} (set by: {why})", path.display(), ""); }
    println!("\nChange them with: config.ini, environment variables BT_CONFIG / BT_LOG_DIR / BT_ARCHIVE_DIR / BT_EXPORT_DIR, or the flags --config / --log-dir / --archive-dir / --export-dir.");
    0
}

// ───────────────────────────── manual plug hold ─────────────────────────────

/// `plug-hold <1|2> on|off|auto` | `plug-hold status` — MANUAL SWITCH.  A held plug is put in that
/// state and then ignored by smart charging, keep-on and every other automatic rule until set back
/// to `auto`.  Goes through control.json (same channel as the tray menu and the dashboard).
fn cmd_plug_hold(args: &[String], pos: &[&String]) -> i32 {
    let cfg = match load_cfg(args) { Ok(c) => c, Err(e) => fatal(&e) };
    let now = timeutil::now_unix() as u64;
    let show = |c: &control::Control| {
        for p in cfg.plugs.iter().filter(|p| p.is_configured()) {
            println!("Plug {} '{}': {}", p.index, p.name, match c.hold[p.index as usize - 1] {
                Some(true) => "HELD ON  (manual — automatic rules ignore this plug)",
                Some(false) => "HELD OFF (manual — automatic rules ignore this plug)",
                None => "automatic" });
        }
    };
    let first = pos.first().map(|s| s.as_str()).unwrap_or("status");
    if first == "status" { show(&control::read(&cfg.log_dir, now)); return 0; }
    let n: usize = match first.parse() { Ok(n @ 1..=2) => n, _ => { eprintln!("usage: plug-hold <1|2> on|off|auto   |   plug-hold status"); return 2; } };
    let Some(h) = pos.get(1).and_then(|s| control::parse_hold(s)) else { eprintln!("usage: plug-hold <1|2> on|off|auto"); return 2 };
    match control::update(&cfg.log_dir, now, |c| c.hold[n - 1] = h) {
        Ok(c) => {
            println!("Plug {n}: {}. The daemon applies it within one poll cycle.", match h { Some(true) => "held ON", Some(false) => "held OFF", None => "back to automatic" });
            show(&c);
            0
        }
        Err(e) => { eprintln!("ERROR: {e}"); 1 }
    }
}

// ───────────────────────────── keep-on pause ─────────────────────────────

/// `keepon pause <minutes>` | `keepon resume` | `keepon status` — temporarily stop the always-on
/// enforcement (e.g. you want to switch the socket off on purpose).  Goes through control.json.
fn cmd_keepon(args: &[String], pos: &[&String]) -> i32 {
    let cfg = match load_cfg(args) { Ok(c) => c, Err(e) => fatal(&e) };
    let now = timeutil::now_unix() as u64;
    let cur = control::read(&cfg.log_dir, now);
    match pos.first().map(|s| s.as_str()).unwrap_or("status") {
        "pause" => {
            let mins: u64 = match pos.get(1).and_then(|m| m.parse().ok()) { Some(m) if m >= 1 => m, _ => { eprintln!("usage: keepon pause <minutes 1..1440>"); return 2; } };
            let secs = (mins * 60).min(control::MAX_PAUSE_SECS);
            match control::update(&cfg.log_dir, now, |c| c.keep_on_pause_until = now + secs) {
                Ok(_) => { println!("Keep-on paused for {} min (until {}). Resume early: keepon resume. The daemon notices within one poll cycle.", secs / 60, timeutil::local_civil((now + secs) as u32).stamp()); 0 }
                Err(e) => { eprintln!("ERROR: {e}"); 1 }
            }
        }
        "resume" => match control::update(&cfg.log_dir, now, |c| c.keep_on_pause_until = 0) {
            Ok(_) => { println!("Keep-on pause cleared; enforcement is active again."); 0 }
            Err(e) => { eprintln!("ERROR: {e}"); 1 }
        },
        "status" => {
            for p in cfg.plugs.iter().filter(|p| p.keep_on) {
                println!("Plug {} '{}': keep-on {} (polled every {} s)", p.index, p.name, if !p.enabled { "configured but plug disabled" } else if cur.keep_on_pause_until > 0 { "PAUSED" } else { "ACTIVE" }, p.interval(cfg.poll_secs));
            }
            if !cfg.plugs.iter().any(|p| p.keep_on) { println!("No plug has keep_on = true."); }
            if cur.keep_on_pause_until > 0 { println!("Paused until {}.", timeutil::local_civil(cur.keep_on_pause_until as u32).stamp()); }
            0
        }
        _ => { eprintln!("usage: keepon pause <minutes> | resume | status"); 2 }
    }
}

// ───────────────────────────── plug ─────────────────────────────

fn cmd_plug(args: &[String], pos: &[&String]) -> i32 {
    let cfg = match load_cfg(args) { Ok(c) => c, Err(e) => fatal(&e) };
    let n: usize = pos.first().and_then(|s| s.parse().ok()).filter(|n| (1..=2).contains(n)).unwrap_or(1);
    let action = pos.get(1).map(|s| s.as_str()).unwrap_or("status");
    let pc = &cfg.plugs[n - 1];
    if !pc.is_configured() {
        eprintln!("Plug {n} is not configured (placeholder or missing ip/device_id/local_key).");
        return 1;
    }
    let per = Duration::from_millis(pc.timeout_ms.max(2000));
    let base = match plug::device_for(pc, plug::version_of(&pc.proto).unwrap_or(tuya::Version::V33)) { Ok(d) => d, Err(e) => fatal(&e) };
    let (ver, dps) = if let Some(v) = plug::version_of(&pc.proto) {
        match base.status(per) { Ok(d) => (v, d), Err(e) => { eprintln!("status failed: {e}"); return 1; } }
    } else {
        match tuya::probe_version(&base, per) { Some(x) => x, None => { eprintln!("no protocol version answered"); return 1; } }
    };
    let dev = plug::device_for(pc, ver).unwrap();
    if action == "on" || action == "off" {
        if let Err(e) = dev.set_switch(&pc.dp_switch, action == "on", per) { eprintln!("switch failed: {e}"); return 1; }
        std::thread::sleep(Duration::from_millis(800));
    }
    let dps = if action == "on" || action == "off" { dev.status(per).unwrap_or(dps) } else { dps };
    let r = plug::reading_from_dps(pc, &dps);
    println!("protocol {}  relay {}  V={:?} mA={:?} W={:?} Wh={:?}  metered={}", ver.label(),
        match r.relay { Some(true) => "ON", Some(false) => "OFF", None => "?" }, r.voltage_dv, r.current_ma, r.power_dw, r.energy_wh, r.metered());
    0
}

// ───────────────────────────── data commands ─────────────────────────────

fn cmd_export(args: &[String], pos: &[&String]) -> i32 {
    let cfg = match load_cfg(args) { Ok(c) => c, Err(e) => fatal(&e) };
    let fmt = pos.first().map(|s| s.as_str()).unwrap_or("csv");
    // v2.6: --from / --to YYYY-MM limit the months; CSV is written one month at a time (bounded memory)
    let lim = |f: &str| flag_value(args, f).and_then(|m| export::norm_month(&m));
    let (from, to) = (lim("--from"), lim("--to"));
    let months: Vec<String> = export::all_months(&cfg.log_dir).into_iter().filter(|m| from.as_ref().map_or(true, |f| m >= f) && to.as_ref().map_or(true, |t| m <= t)).collect();
    if fmt == "json" {
        let rows = export::load(&cfg.log_dir, &months);
        let out = export::to_json(&rows, &cfg);
        match pos.get(1) { Some(p) => { if let Err(e) = std::fs::write(p, out) { fatal(&e.to_string()) } eprintln!("{} rows → {}", rows.len(), p); } None => print!("{out}") }
        return 0;
    }
    use std::io::Write;
    let mut w: Box<dyn Write> = match pos.get(1) {
        Some(p) => Box::new(std::io::BufWriter::new(std::fs::File::create(p).unwrap_or_else(|e| fatal(&format!("{p}: {e}"))))),
        None => Box::new(std::io::BufWriter::new(std::io::stdout())),
    };
    let mut n = 0usize;
    for (k, m) in months.iter().enumerate() {
        let rows = export::load(&cfg.log_dir, std::slice::from_ref(m));
        n += rows.len();
        let csv = export::to_csv(&rows);
        let body = if k == 0 { csv.as_str() } else { csv.split_once('\n').map(|x| x.1).unwrap_or("") };
        if w.write_all(body.as_bytes()).is_err() { return 1; }
    }
    let _ = w.flush();
    if let Some(p) = pos.get(1) { eprintln!("{n} rows → {p}"); }
    0
}

/// `import <file.json> [--dry-run] [--force]` — merge exported cloud history (see history.rs).
fn plug_refs(cfg: &config::Config) -> [Option<String>; 2] {
    let r = |i: usize| { let id = cfg.plugs[i].device_id.trim(); if id.is_empty() || id.starts_with('<') { None } else { Some(cloud::device_ref(id)) } };
    [r(0), r(1)]
}

fn cmd_import_cloud(args: &[String], pos: &[&String], dry: bool) -> i32 {
    let cfg = match load_cfg(args) { Ok(c) => c, Err(e) => fatal(&e) };
    let Some(file) = pos.first() else { fatal("usage: import-cloud <bt_cloudstats.json> [--dry-run]") };
    let meta = std::fs::metadata(file.as_str()).unwrap_or_else(|e| fatal(&format!("{file}: {e}")));
    if meta.len() > cloud::MAX_IMPORT_BYTES { fatal("import file too large") }
    let text = std::fs::read_to_string(file.as_str()).unwrap_or_else(|e| fatal(&format!("{file}: {e}")));
    let (exported, devs, rejected) = match cloud::parse(&text, timeutil::now_unix() as u64) { Ok(x) => x, Err(e) => fatal(&e) };
    match cloud::merge(&cfg.log_dir, if exported > 0 { exported } else { timeutil::now_unix() as u64 }, &devs, &plug_refs(&cfg), dry, timeutil::now_unix() as u64) {
        Ok(r) => {
            println!("{}{} device(s): {} new, {} updated; {} statistic value(s) added, {} corrected; {} event(s) added; {} entry(ies) rejected",
                if dry { "[dry run] " } else { "" }, devs.len(), r.devices_new, r.devices_updated, r.points_added, r.points_replaced, r.events_added, rejected);
            for n in &r.names { println!("  - {n}"); }
            if !dry { println!("Stored in {}  (shown in the dashboard 'Cloud history' and 'Energy' tabs - regenerate it with: dashboard)", cloud::dir(&cfg.log_dir).display()); }
            0
        }
        Err(e) => fatal(&e),
    }
}

fn cmd_cloud(args: &[String]) -> i32 {
    let cfg = match load_cfg(args) { Ok(c) => c, Err(e) => fatal(&e) };
    let devs = cloud::load_all(&cfg.log_dir);
    if devs.is_empty() { println!("No cloud history stored yet. Run BatteryTelemetry_Menu.bat: menu 9 > 2 (Cloud tools > Import Smart Life / Tuya history)."); return 0; }
    for d in &devs {
        let span = |s: &cloud::Series| { let mut k: Vec<&String> = s.values().flat_map(|p| p.keys()).collect(); k.sort(); (k.first().map(|x| x.to_string()).unwrap_or("-".into()), k.last().map(|x| x.to_string()).unwrap_or("-".into()), k.len()) };
        let (dm, dd, dh) = (span(&d.monthly), span(&d.daily), span(&d.hourly));
        println!("{} [{}]  category {}  oldest {}", d.name, if d.plug > 0 { format!("plug {}", d.plug) } else { "other".into() }, d.category, if d.oldest.is_empty() { "?" } else { &d.oldest });
        println!("    monthly {} pts ({}..{})  daily {} pts ({}..{})  hourly {} pts  events {}", dm.2, dm.0, dm.1, dd.2, dd.0, dd.1, dh.2, d.events.len());
        for (m, v) in &d.totals { println!("    lifetime {m} = {v}"); }
    }
    0
}

/// `backfill [status|run]` - plug history gaps after outages (see backfill.rs).
///   status                     list the gaps the service found
///   run [--quiet] [--interactive] [--pause] [--force] [--script F] [--python EXE] [--credentials F]
///                              fetch the gap window from the Tuya cloud (tuya_cloud.py, YOUR credentials file) and drop
///                              the result into <logs>\backfill_inbox, where the service merges it without duplicates
fn cmd_backfill(args: &[String], pos: &[&String]) -> i32 {
    let cfg = match load_cfg_with_fallback(args) { Ok(c) => c, Err(e) => fatal(&e) };
    let flag = |f: &str| args.iter().any(|a| a == f);
    let now = timeutil::now_unix();
    let mut gaps = backfill::read_pending(&cfg.log_dir);
    if gaps.is_empty() { gaps = backfill::combine(&backfill::scan(&cfg.log_dir, now, cfg.backfill.max_age_days, cfg.backfill.min_gap_secs), &[]); }
    let stamp = |t: u32| timeutil::local_civil(t).stamp();
    match pos.first().map(|s| s.as_str()).unwrap_or("status") {
        "status" => {
            if gaps.is_empty() { println!("No gaps in the plug history (min gap {} s, last {} days).", cfg.backfill.min_gap_secs, cfg.backfill.max_age_days); return 0; }
            for g in &gaps { println!("plug {}  {} -> {}  ({} min)  tried {}x{}", g.plug, stamp(g.from), stamp(g.to), (g.to - g.from) / 60, g.tries, if g.tries >= backfill::MAX_TRIES { "  (given up)" } else { "" }); }
            0
        }
        "run" => backfill_run(&cfg, args, gaps, flag("--quiet"), flag("--interactive"), flag("--pause"), flag("--force")),
        o => { eprintln!("unknown backfill command '{o}' (status | run)"); 2 }
    }
}

fn backfill_state_path(log_dir: &std::path::Path) -> PathBuf { backfill::control_dir(log_dir).join("backfill_state.json") }

fn backfill_run(cfg: &config::Config, args: &[String], mut gaps: Vec<backfill::Gap>, quiet: bool, interactive: bool, pause: bool, force: bool) -> i32 {
    use std::io::Write;
    let now = timeutil::now_unix();
    let finish = |code: i32, msg: &str| -> i32 {
        let _ = std::fs::create_dir_all(backfill::control_dir(&cfg.log_dir));
        let _ = std::fs::write(backfill_state_path(&cfg.log_dir), serde_json::json!({ "last_run": now, "ok": code == 0, "msg": msg }).to_string());
        if !quiet { if code == 0 { println!("{msg}"); } else { eprintln!("{msg}"); } }
        if pause { print!("\nPress Enter to close this window..."); let _ = std::io::stdout().flush(); let _ = std::io::stdin().read_line(&mut String::new()); }
        code
    };
    if !cfg.backfill.enabled { return finish(0, "Backfill is switched off ([BACKFILL] enabled = false)."); }
    if quiet && !cfg.backfill.auto_fetch { return 0; }
    if force { for g in gaps.iter_mut() { g.tries = 0; g.last_try = 0; } }
    let Some((from, to)) = backfill::window(&gaps, now) else { return finish(0, "No gaps in the plug history need fetching right now.") };
    // an automatic run backs off after a failure (no internet, no credentials ...)
    if quiet && !force {
        if let Ok(t) = std::fs::read_to_string(backfill_state_path(&cfg.log_dir)) {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&t) {
                if v["ok"] == false && (now as u64).saturating_sub(v["last_run"].as_u64().unwrap_or(0)) < backfill::RETRY_SECS { return 0; }
            }
        }
    }
    let exe_dir = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.to_path_buf())).unwrap_or_else(|| PathBuf::from("."));
    let script = flag_value(args, "--script").map(PathBuf::from).unwrap_or_else(|| exe_dir.join("tuya_cloud.py"));
    if !script.exists() { return finish(4, &format!("tuya_cloud.py not found at {} (use --script)", script.display())); }
    let cred = flag_value(args, "--credentials").map(PathBuf::from).or_else(|| std::env::var_os("BT_TUYA_CONFIG").map(PathBuf::from)).unwrap_or_else(|| {
        let base = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(|| exe_dir.clone());
        let p = base.join("BatteryTelemetry").join("tuya_config.json");
        if p.exists() || !exe_dir.join("tuya_config.json").exists() { p } else { exe_dir.join("tuya_config.json") }
    });
    if !interactive && !cred.exists() {
        return finish(3, &format!("No saved Tuya credentials file ({}). Run the tray item 'Fetch missing plug history now' once and answer 'y' to saving, or create the file by running tuya_cloud.py --save-config.", cred.display()));
    }
    if interactive { if let Some(d) = cred.parent() { let _ = std::fs::create_dir_all(d); } }
    let ts = now;
    let work = cfg.log_dir.join("backfill_work").join(ts.to_string());
    let _ = std::fs::create_dir_all(&work);
    let days = gaps.iter().map(|g| (now.saturating_sub(g.from) / 86_400) + 2).max().unwrap_or(2);
    let mut common: Vec<String> = vec![script.display().to_string(), "--config".into(), cred.display().to_string(), "--start-date".into(), from.clone(), "--end-date".into(), to.clone(),
        "--output-dir".into(), work.display().to_string(), "--hourly-days".into(), days.to_string()];
    if interactive { common.push("--save-config".into()); }
    for (i, flagname) in ["--plug1-id", "--plug2-id"].iter().enumerate() {
        let id = cfg.plugs[i].device_id.trim();
        if !id.is_empty() && !id.starts_with('<') { common.push((*flagname).into()); common.push(id.into()); }
    }
    let pythons: Vec<(String, Vec<String>)> = match flag_value(args, "--python").or_else(|| std::env::var("BT_PYTHON").ok()) {
        Some(p) => vec![(p, vec![])],
        None => vec![("py".into(), vec!["-3".into()]), ("python".into(), vec![]), ("python3".into(), vec![])],
    };
    let log_path = cfg.log_dir.join("backfill_run.log");
    if std::fs::metadata(&log_path).map(|m| m.len() > 1_000_000).unwrap_or(false) { let _ = std::fs::rename(&log_path, cfg.log_dir.join("backfill_run.log.1")); }
    let mut started = None;
    for (exe, pre) in &pythons {
        let mut c = std::process::Command::new(exe);
        c.args(pre).args(&common).current_dir(&work);
        #[cfg(windows)]
        { use std::os::windows::process::CommandExt; if !interactive { c.creation_flags(0x0800_0000); } }
        if interactive { c.stdin(std::process::Stdio::inherit()).stdout(std::process::Stdio::inherit()).stderr(std::process::Stdio::inherit()); }
        else {
            let lf = std::fs::OpenOptions::new().create(true).append(true).open(&log_path);
            c.stdin(std::process::Stdio::null());
            match lf.and_then(|f| f.try_clone().map(|g| (f, g))) { Ok((a, b)) => { c.stdout(a).stderr(b); } Err(_) => { c.stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()); } }
        }
        if !interactive { if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&log_path) { let _ = writeln!(f, "\n==== {} backfill window {from} .. {to} ====", timeutil::local_civil(now).stamp()); } }
        if let Ok(child) = c.spawn() { started = Some(child); break; }
    }
    let Some(mut child) = started else { return finish(5, "Python was not found (tried py -3, python, python3). Install Python 3 or pass --python <exe>.") };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(if interactive { 3 * 3600 } else { 1800 });
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) if std::time::Instant::now() < deadline => std::thread::sleep(std::time::Duration::from_millis(500)),
            _ => { let _ = child.kill(); break None }
        }
    };
    if !status.map_or(false, |s| s.success()) {
        return finish(6, &format!("The Tuya fetch failed or timed out (see {}). It is retried automatically in about {} minutes.", log_path.display(), backfill::RETRY_SECS / 60));
    }
    // hand the results to the service
    let inbox = backfill::inbox(&cfg.log_dir);
    let _ = std::fs::create_dir_all(&inbox);
    let mut found = 0;
    let mut stack = vec![(work.clone(), 0)];
    while let Some((d, depth)) = stack.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() { if depth < 4 { stack.push((p, depth + 1)); } continue; }
            let n = e.file_name().to_string_lossy().to_string();
            if n == "bt_cloudstats.json" || (n.starts_with("bt_history_plug") && n.ends_with(".json")) {
                let part = inbox.join(format!("{ts}_{n}.part"));
                if std::fs::copy(&p, &part).is_ok() && std::fs::rename(&part, inbox.join(format!("{ts}_{n}"))).is_ok() { found += 1; }
            }
        }
    }
    if found == 0 { return finish(7, "The fetch finished but produced no bt_history_plug*.json file (does the window contain data for your plugs?)."); }
    // v2.6: the scratch folder has done its job (its results are in the inbox)
    let _ = std::fs::remove_dir_all(&work);
    finish(0, &format!("Fetched {from} .. {to}: {found} file(s) handed to the service ({}). It merges them within a minute; overlaps and duplicates are skipped.", inbox.display()))
}

/// `logs-zip [--reveal]` - pack all logs into one ZIP inside the log folder (for sending in for diagnosis).
fn cmd_logs_zip(args: &[String], reveal: bool) -> i32 {
    let cfg = match load_cfg_with_fallback(args) { Ok(c) => c, Err(e) => fatal(&e) };
    match logzip::create(&cfg.log_dir, timeutil::now_unix()) {
        Ok(r) => {
            println!("Created {}", r.path.display());
            println!("  {} file(s), {} KB -> {} KB zipped", r.files, r.bytes_in / 1024, r.bytes_out / 1024);
            for s in &r.skipped { println!("  not included: {s}"); }
            #[cfg(windows)]
            if reveal {
                let _ = std::process::Command::new("explorer.exe").arg(format!("/select,{}", r.path.display())).spawn();
            }
            #[cfg(not(windows))]
            let _ = reveal;
            0
        }
        Err(e) => { eprintln!("ERROR: {e}"); 1 }
    }
}

/// `verify [--repair]` - integrity check of every .bin partition (read-only unless --repair).
fn cmd_verify(args: &[String], repair: bool) -> i32 {
    let cfg = match load_cfg(args) { Ok(c) => c, Err(e) => fatal(&e) };
    if repair {
        if let Some(st) = status::read(&cfg.log_dir) {
            if daemon_active(&st) { fatal("the monitoring service is running; stop it first so the repair cannot race with live writes"); }
        }
    }
    let r = maint::verify(&cfg.log_dir, repair);
    println!("Checked {} file(s), {} record(s) in {}", r.files, r.records, cfg.log_dir.display());
    for i in &r.issues { println!("  PROBLEM  {i}"); }
    for f in &r.repaired { println!("  REPAIRED {f}  (original kept as .pre-repair)"); }
    if r.issues.is_empty() { println!("All data files are consistent."); 0 }
    else if repair && r.repaired.len() == r.issues.iter().filter_map(|i| i.split(':').next()).collect::<std::collections::BTreeSet<_>>().len() { println!("Repair finished. Run verify again to confirm."); 0 }
    else { println!("Run `verify --repair` (service stopped) to fix what can be fixed. Nothing is ever deleted: originals are kept."); 1 }
}

/// `merge-logs <other log folder> [--dry-run]` - fold a fallback / copied log folder into the configured one.
fn cmd_merge_logs(args: &[String], pos: &[&String], dry: bool) -> i32 {
    let cfg = match load_cfg(args) { Ok(c) => c, Err(e) => fatal(&e) };
    let Some(src) = pos.first() else { fatal("usage: merge-logs <other log folder> [--dry-run]   (e.g. %ProgramData%\\BatteryTelemetry\\logs_fallback)") };
    if !dry {
        if let Some(st) = status::read(&cfg.log_dir) {
            if daemon_active(&st) { fatal("the monitoring service is running; stop it first so the merge cannot race with live writes"); }
        }
    }
    match maint::merge_logs(std::path::Path::new(src.as_str()), &cfg.log_dir, dry) {
        Ok(lines) => { for l in &lines { println!("  {l}"); } println!("{} file(s) examined. The source folder was not changed.", lines.len()); 0 }
        Err(e) => fatal(&e),
    }
}

/// Is the monitoring service still writing?  A fresh status.json alone is not proof: right after a stop it stays fresh
/// for up to 3 minutes.  On Windows a stopped service (and no foreground daemon) counts as not running.
fn daemon_active(st: &status::Status) -> bool {
    #[cfg(windows)]
    {
        let s = service::state();
        if !win::is_running() && matches!(s, service::State::Stopped | service::State::NotInstalled) { return false; }
    }
    !status::is_stale(st, timeutil::now_unix() as u64)
}

fn cmd_import(args: &[String], pos: &[&String], dry: bool, force: bool) -> i32 {
    let cfg = match load_cfg(args) { Ok(c) => c, Err(e) => fatal(&e) };
    let Some(file) = pos.first() else { fatal("usage: import <history.json> [--dry-run] [--force]") };
    let meta = std::fs::metadata(file.as_str()).unwrap_or_else(|e| fatal(&format!("{file}: {e}")));
    if meta.len() > history::MAX_IMPORT_BYTES { fatal("import file too large") }
    if !dry && !force {
        if let Some(st) = status::read(&cfg.log_dir) {
            if daemon_active(&st) {
                fatal("the monitoring service is running; stop it first (`stop`, or menu 6 > 1 Service > Start or stop) so the import cannot race with live writes — or use --force");
            }
        }
    }
    let text = std::fs::read_to_string(file.as_str()).unwrap_or_else(|e| fatal(&format!("{file}: {e}")));
    let parsed = match history::parse(&text, timeutil::now_unix()) { Ok(p) => p, Err(e) => fatal(&e) };
    match history::merge(&cfg.log_dir, parsed.plug, &parsed.recs, dry) {
        Ok(r) => {
            println!("{}plug {}: {} record(s) {} ({} already present, {} rejected)", if dry { "[dry run] " } else { "" }, parsed.plug, r.added, if dry { "would be added" } else { "added" }, r.already_present, parsed.rejected);
            for (m, n) in &r.months { println!("  {m}: +{n}"); }
            0
        }
        Err(e) => fatal(&e),
    }
}

/// `report [out.csv]` — one row per day: battery range, AC hours, per-plug on/off/offline hours, kWh, switches.
fn cmd_report(args: &[String], out: Option<&str>) -> i32 {
    let cfg = match load_cfg(args) { Ok(c) => c, Err(e) => fatal(&e) };
    let rows = export::load(&cfg.log_dir, &export::all_months(&cfg.log_dir));
    let csv = history::report_csv(&rows);
    let path = out.map(PathBuf::from).unwrap_or_else(|| { let _ = std::fs::create_dir_all(&cfg.export_dir); cfg.export_dir.join("battery_telemetry_report.csv") });
    if let Err(e) = std::fs::write(&path, csv) { fatal(&format!("write {}: {e}", path.display())) }
    println!("{} ({} samples)", path.display(), rows.len());
    0
}

fn cmd_dashboard(args: &[String], open: bool) -> i32 {
    let cfg = match load_cfg(args) { Ok(c) => c, Err(e) => fatal(&e) };
    let tab = flag_value(args, "--tab").unwrap_or_else(|| "overview".into());
    let tab = if ["overview", "health", "battery", "plugs", "laptop", "energy", "cloud", "explorer", "alerts", "data", "settings"].contains(&tab.as_str()) { tab } else { "overview".into() };
    let (html, total) = export::dashboard_session(&cfg, &export::DashOpts { tab });
    let _ = std::fs::create_dir_all(&cfg.export_dir);
    let mut path = flag_value(args, "--out").map(PathBuf::from).unwrap_or_else(|| cfg.export_dir.join("dashboard.html"));
    if std::fs::write(&path, &html).is_err() {
        // export folder not writable: fall back to the user's temp folder (and say so)
        let alt = std::env::temp_dir().join("BatteryTelemetry");
        eprintln!("note: cannot write {} — using {} instead", path.display(), alt.display());
        let _ = std::fs::create_dir_all(&alt);
        path = alt.join("dashboard.html");
        if let Err(e) = std::fs::write(&path, &html) { fatal(&format!("write {}: {e}", path.display())) }
    }
    println!("{} ({} rows)", path.display(), total);
    #[cfg(windows)]
    if open && cfg.visual.auto_launch_browser { win::open_path(&path); }
    let _ = open;
    0
}

/// v2.6: write full-resolution months for the open dashboard (asked for by the page through battery_tray.exe).
/// `view --sid <16 hex> --kind hist|hw --months 2026-10,2026-11` (at most 4 months; only for the current session).
fn cmd_view(args: &[String]) -> i32 {
    let cfg = match load_cfg(args) { Ok(c) => c, Err(e) => fatal(&e) };
    let sid = flag_value(args, "--sid").unwrap_or_default();
    let kind = flag_value(args, "--kind").unwrap_or_default();
    if export::view_session(&cfg).as_deref() != Some(sid.as_str()) { eprintln!("this dashboard page is out of date - reopen the dashboard"); return 2; }
    if !export::VIEW_KINDS.contains(&kind.as_str()) { eprintln!("unknown kind"); return 2; }
    let months: Vec<String> = flag_value(args, "--months").unwrap_or_default().split(',')
        .filter_map(|m| if kind == "cloud" { cloud::valid_ref(m).then(|| m.to_string()) } else { export::norm_month(m) }).take(4).collect();
    let mut rc = 0;
    for m in &months {
        match export::view_write(&cfg, &sid, &kind, m) { Ok(n) => println!("{kind} {m}: {n} records"), Err(e) => { eprintln!("{kind} {m}: {e}"); rc = 1; } }
    }
    rc
}

fn cmd_archive(args: &[String], all: bool) -> i32 {
    let cfg = match load_cfg(args) { Ok(c) => c, Err(e) => fatal(&e) };
    logger::init(&cfg.log_dir, true, false);
    let n = if all {
        let c = timeutil::local_civil(timeutil::now_unix());
        let g = archive::plan(&cfg.log_dir, (c.year, c.month), true);
        archive::run_groups(&cfg, &g, true)
    } else { archive::run(&cfg, true) };
    println!("{n} archive group(s) written");
    0
}

fn cmd_check(args: &[String]) -> i32 {
    match load_cfg(args) {
        Ok(c) => {
            println!("OK  {}", c.path.display());
            for p in &c.plugs {
                println!("  plug {}: enabled={} configured={} proto={:?} ({})", p.index, p.enabled, p.is_configured(), p.proto, p.name);
            }
            println!("  smart charging: enabled={} on≤{} off≥{} emergency≤{}", c.charge.enabled, c.charge.turn_on_below, c.charge.turn_off_above, c.charge.emergency_on_below);
            match archive::find_7z(&c.archive.seven_zip_path) { Some(p) => println!("  7-Zip: {}", p.display()), None => println!("  7-Zip: not found (tar.xz fallback will be used)") }
            0
        }
        Err(e) => { eprintln!("INVALID: {e}"); 1 }
    }
}

/// Deterministic synthetic history: plug 1 metered with smart-charging hysteresis (relay-flip
/// event records included), plug 2 UNMETERED (relay bit only, NA sentinels), plus offline gaps.
fn cmd_demo(args: &[String], pos: &[&String]) -> i32 {
    let cfg = match load_cfg(args) { Ok(c) => c, Err(e) => fatal(&e) };
    let days: u32 = pos.first().and_then(|s| s.parse().ok()).unwrap_or(10).clamp(1, 400);
    let mut st = match Storage::new(&cfg.log_dir) { Ok(s) => s, Err(e) => fatal(&e.to_string()) };
    let step = cfg.poll_secs as u32;
    let end = timeutil::now_unix();
    let start = end - days * 86400;
    let (lo, hi) = (cfg.charge.turn_on_below as f64, cfg.charge.turn_off_above as f64);
    let (mut pct, mut relay, mut wh, mut seed) = (60.0f64, true, 0u32, 12345u32);
    let mut rnd = move || { seed = seed.wrapping_mul(1664525).wrapping_add(1013904223); (seed >> 8) as f64 / 16777216.0 };
    let mut ts = start;
    while ts < end {
        let hour = (ts / 3600) % 24;
        let in_use = (3..14).contains(&hour) || (14..20).contains(&hour); // plugged laptop 'working' hours, UTC-ish
        let drain = if in_use { 0.12 } else { 0.03 } * step as f64 / 30.0; // % per cycle on battery
        let was = relay;
        if relay && pct >= hi { relay = false } else if !relay && pct <= lo { relay = true }
        let ac = relay;
        let charging = ac && pct < 100.0;
        if charging { pct = (pct + 0.26 * step as f64 / 30.0).min(100.0) } else { pct = (pct - drain).max(1.0) }
        let b = BatteryRec { ts, pct: pct.round() as u8, flags: (if ac { BF_AC } else { 0 }) | (if charging { BF_CHARGING } else { 0 }) };
        let _ = st.append(Stream::Battery, ts, &b.encode());
        // plug 1 (metered); offline for ~20 min once a day
        let offline = (ts / 60) % 1440 > 1200 && (ts / 60) % 1440 < 1220 && (ts / 86400) % 2 == 0;
        let p1 = if offline { PlugRec::offline(ts, relay) } else if relay {
            let w = if charging { 62.0 - (pct - 15.0) * 0.35 + rnd() * 3.0 } else { 3.5 + rnd() };
            wh += (w * step as f64 / 3600.0).round() as u32;
            PlugRec { ts, voltage_dv: (2300.0 + rnd() * 20.0) as u16, current_ma: (w / 230.0 * 1000.0) as u16, power_dw: (w * 10.0) as u16, energy_wh: wh, flags: PF_RELAY }
        } else {
            PlugRec { ts, voltage_dv: (2300.0 + rnd() * 20.0) as u16, current_ma: 0, power_dw: 0, energy_wh: wh, flags: 0 }
        };
        if relay != was {
            // exact switch moment: event record 3 s before the cycle sample
            let evt = ts.saturating_sub(3).max(start);
            let ev = PlugRec { ts: evt, voltage_dv: 2300, current_ma: 0, power_dw: if relay { 35 } else { 0 }, energy_wh: wh, flags: if relay { PF_RELAY } else { 0 } };
            let _ = st.append(Stream::Plug1, evt, &ev.encode());
        }
        let _ = st.append(Stream::Plug1, ts, &p1.encode());
        // plug 2 (unmetered): relay only
        let p2 = PlugRec { ts, voltage_dv: NA, current_ma: NA, power_dw: NA, energy_wh: 0, flags: PF_RELAY | PF_NOMETER };
        let _ = st.append(Stream::Plug2, ts, &p2.encode());
        ts += step;
    }
    st.close();
    println!("Generated {days} days of demo data in {}", cfg.log_dir.display());
    0
}

/// Hand a `batterytelemetry:` link to `battery_tray.exe --apply <link> --data <log folder>` (the one handler).
/// The child gets NULL stdio: a link launch has no usable console handles, and inheriting them made spawn fail
/// (found by the Windows CI test).  The console is detached only after the spawn.
fn forward_link(link: &str, args: &[String]) -> i32 {
    use std::process::Stdio;
    let tray = std::env::current_exe().map(|e| e.with_file_name("battery_tray.exe")).unwrap_or_default();
    let data = flag_value(args, "--data").map(PathBuf::from).or_else(|| load_cfg(args).ok().map(|c| c.log_dir));
    let mut c = std::process::Command::new(&tray);
    c.arg("--apply").arg(link.trim().trim_matches('"')).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    if let Some(d) = &data { c.arg("--data").arg(d); }
    let r = c.spawn();
    #[cfg(windows)]
    win::detach_console();
    match r {
        Ok(_) => 0,
        Err(e) => {
            let msg = format!("The dashboard link could not be handled: {} could not be started ({e}).\n\nRe-run Update.cmd or the menu's Install option to repair the installation.", tray.display());
            if let Some(d) = &data { let _ = std::fs::write(d.join("control").join("apply_last.txt"), format!("{} forward FAILED: {e}\r\n", timeutil::now_unix())); }
            if std::env::var_os("BT_NO_DIALOGS").is_none() { alerts::message_box("Battery Telemetry", &msg); }
            1
        }
    }
}

fn report(r: Result<String, String>) -> i32 {
    match r { Ok(m) => { println!("{m}"); 0 } Err(e) => { eprintln!("ERROR: {e}"); 1 } }
}

fn cmd_config(args: &[String], pos: &[&String]) -> i32 {
    let path = config_path(args);
    let sub = pos.first().map(|s| s.as_str()).unwrap_or("list");
    match sub {
        "list" => {
            let text = match std::fs::read_to_string(&path) { Ok(t) => t, Err(e) => fatal(&e.to_string()) };
            let ini = config::Ini::parse(&text);
            let _ = ini;
            for l in text.lines() {
                let t = l.trim();
                if t.starts_with(';') || t.starts_with('#') || t.is_empty() { continue; }
                if t.to_ascii_lowercase().starts_with("local_key") { println!("local_key = ****************"); } else { println!("{l}"); }
            }
            0
        }
        "get" => {
            let Some(p) = pos.get(1) else { fatal("usage: config get SECTION.key") };
            let (s, k) = match cfgedit::split_path(p) { Ok(x) => x, Err(e) => fatal(&e) };
            let text = std::fs::read_to_string(&path).unwrap_or_default();
            match config::Ini::parse(&text).get(s, k) { Some(v) => { if k.eq_ignore_ascii_case("local_key") && !v.contains('<') { println!("****************  (masked; the key is only ever stored in config.ini)"); } else { println!("{v}"); } 0 } None => { eprintln!("(not set — default applies)"); 1 } }
        }
        "set" => {
            let (Some(p), Some(v)) = (pos.get(1), pos.get(2)) else { fatal("usage: config set SECTION.key value") };
            let (s, k) = match cfgedit::split_path(p) { Ok(x) => x, Err(e) => fatal(&e) };
            // "-" = read the value from stdin, so secrets (local_key) never appear in the process
            // list or shell history.
            let owned;
            let v: &String = if v.as_str() == "-" {
                let mut l = String::new();
                let _ = std::io::stdin().read_line(&mut l);
                owned = l.trim_end_matches(['\r', '\n']).to_string();
                &owned
            } else { v };
            match cfgedit::set_and_apply(&path, s, k, v) {
                Ok(c) => {
                    let shown = if k.to_ascii_lowercase().contains("key") { "****".to_string() } else { v.clone() };
                    println!("OK: {s}.{k} = {shown}   (a running daemon applies it within {} s; backup: config.ini.bak)", c.poll_secs);
                    0
                }
                Err(e) => { eprintln!("REJECTED, config.ini unchanged: {e}"); 1 }
            }
        }
        "edit" => {
            #[cfg(windows)]
            { win::open_path(&path); 0 }
            #[cfg(not(windows))]
            { println!("{}", path.display()); 0 }
        }
        "migrate" => cmd_config_migrate(&path, args.iter().any(|a| a == "--dry-run"), flag_value(args, "--sections-from")),
        _ => { eprintln!("usage: config <list|get|set|edit|migrate [--dry-run]>"); 2 }
    }
}

/// `config migrate [--dry-run]` — bring an older config.ini up to the current version WITHOUT touching any value the
/// user set.  Used by the updater (Update.cmd).  Today it only makes the Always-On Socket explicit: a non-charger
/// plug section with no `keep_on` line gets `keep_on = true` written (v2.4 treats a missing line as ON anyway; writing
/// it makes the file say what the service does).  An explicit `keep_on = false` is kept and reported.  Idempotent.
fn cmd_config_migrate(path: &std::path::Path, dry: bool, sections_from: Option<String>) -> i32 {
    let text = match Config::read_text(path) { Ok(t) => t, Err(e) => { eprintln!("ERROR: {e}"); return 1; } };
    let cfg = match Config::from_text(&text, path) { Ok(c) => c, Err(e) => { eprintln!("ERROR: config.ini is not valid, nothing migrated: {e}"); return 1; } };
    let ini = config::Ini::parse(&text);
    let mut new_text = text.clone();
    let mut changes: Vec<String> = vec![];
    for p in &cfg.plugs {
        let sec = format!("SMART_PLUG_{}", p.index);
        let charger = cfg.charge.enabled && p.index == cfg.charge.target_plug;
        match ini.get(&sec, "keep_on") {
            None if !charger && ini.has_section(&sec) => {
                new_text = cfgedit::set_key(&new_text, &sec, "keep_on", "true");
                changes.push(format!("{sec}.keep_on = true   (Always-On Socket made explicit; this was already the effective v2.4 default)"));
            }
            Some(v) if !charger && matches!(v.trim().to_ascii_lowercase().as_str(), "false" | "no" | "0" | "off") =>
                println!("NOTE: plug {} '{}' has keep_on = false in config.ini - kept as you set it (Always-On enforcement stays OFF for it).", p.index, p.name),
            _ => {}
        }
    }
    // v2.6: the [TELEMETRY] section (laptop component power, power-flow model) with its defaults
    if !ini.has_section("TELEMETRY") {
        // `--sections-from <file>` (personal packages): take the section from that file when it has one, so choices
        // made for this user (folder, archiving) arrive with the update; otherwise the template's defaults
        let own = sections_from.and_then(|f| std::fs::read_to_string(f).ok()).filter(|t| t.contains("\n[TELEMETRY]") || t.starts_with("[TELEMETRY]"));
        let from_pkg = own.is_some();
        let tpl_owned = own.unwrap_or_else(|| include_str!("../config.ini").to_string());
        let tpl = tpl_owned.as_str();
        if let Some(i) = tpl.find("[TELEMETRY]") {
            let end = tpl[i + 1..].find("\n[").map(|j| i + 1 + j + 1).unwrap_or(tpl.len());
            if !new_text.ends_with('\n') { new_text.push('\n'); }
            new_text.push('\n');
            new_text.push_str(tpl[i..end].trim_end());
            new_text.push('\n');
            changes.push(if from_pkg { "[TELEMETRY] section added from the package's config.ini (your laptop-telemetry choices)".into() } else { "[TELEMETRY] section added (Open Hardware Monitor found automatically; charger plugged into the Always-On Socket; nothing is archived or deleted by default)".into() });
        }
    }
    if changes.is_empty() {
        println!("config migrate: nothing to change ({} is already current).", path.display());
    } else if dry {
        for c in &changes { println!("would set {c}"); }
    } else {
        match cfgedit::apply(path, &new_text) {
            Ok(_) => for c in &changes { println!("set {c}"); },
            Err(e) => { eprintln!("ERROR: migration not applied, config.ini unchanged: {e}"); return 1; }
        }
    }
    for p in cfg.plugs.iter().filter(|p| p.is_configured()) {
        let charger = cfg.charge.enabled && p.index == cfg.charge.target_plug;
        let ao = if charger { "charger (smart charging)" } else if p.keep_on || changes.iter().any(|c| c.starts_with(&format!("SMART_PLUG_{}", p.index))) { "Always-On: ENABLED" } else { "Always-On: disabled" };
        println!("plug {} '{}': {ao}", p.index, p.name);
    }
    0
}

fn cmd_maint(args: &[String], pos: &[&String]) -> i32 {
    let cfg = match load_cfg(args) { Ok(c) => c, Err(e) => fatal(&e) };
    let path = config_path(args);
    let flag = |f: &str| args.iter().any(|a| a == f);
    match pos.first().map(|s| s.as_str()) {
        Some("on") => { for l in ops::maintenance_on(&cfg, flag("--leave-plug")) { println!("{l}"); } println!("\nSafe to update/replace files now. When done: battery_telemetry maintenance off"); 0 }
        Some("off") => { for l in ops::maintenance_off(&cfg, &path, !flag("--no-start")) { println!("{l}"); } 0 }
        _ => { println!("maintenance mode: {}", if ops::in_maintenance(&path) { "ON" } else { "off" }); 0 }
    }
}

fn cmd_update(args: &[String], pos: &[&String]) -> i32 {
    let cfg = match load_cfg(args) { Ok(c) => c, Err(e) => fatal(&e) };
    let path = config_path(args);
    let flag = |f: &str| args.iter().any(|a| a == f);
    let sha = args.iter().position(|a| a == "--sha256").and_then(|i| args.get(i + 1)).cloned();
    let r = if flag("--rollback") {
        ops::rollback(&cfg, &path)
    } else {
        let Some(src) = pos.first() else { fatal("usage: update <new battery_telemetry.exe | folder> [--no-start] [--leave-plug]  |  update --rollback") };
        ops::update(&cfg, &path, std::path::Path::new(src.as_str()), !flag("--no-start"), flag("--leave-plug"), sha.as_deref())
    };
    match r { Ok(l) => { for x in l { println!("{x}"); } 0 } Err(e) => { eprintln!("UPDATE FAILED: {e}"); 1 } }
}

/// How to run the commands the texts mention (v2.6.1: PowerShell needs `&` / `.\`, Command Prompt does not).
const RUN_HINT: &str = "(Commands: in Command Prompt run them in the program folder, e.g. cd /d \"C:\\Program Files\\BatteryTelemetry\" then battery_telemetry.exe ...; in PowerShell use .\\battery_telemetry.exe ... there, or & \"C:\\Program Files\\BatteryTelemetry\\battery_telemetry.exe\" .... Stopping/starting the service needs an administrator window.)";

fn cmd_explain(_args: &[String], pos: &[&String]) -> i32 {
    if _args.iter().any(|a| a == "--markdown") {
        print!("{}", errcodes::markdown());
        return 0;
    }
    match pos.first() {
        Some(c) => match errcodes::find(c) {
            Some(x) => { print!("{}", errcodes::render(x)); println!("{}", RUN_HINT); 0 }
            None => { eprintln!("unknown code '{c}'. Run `explain` with no argument for the full list."); 1 }
        },
        None => { for c in errcodes::TABLE { println!("{}", errcodes::render(c)); } println!("{}", RUN_HINT); 0 }
    }
}

/// SHA-256 of a file (verify a downloaded build before `update`).
fn cmd_hash(pos: &[&String]) -> i32 {
    let Some(p) = pos.first() else { fatal("usage: hash <file>") };
    match ops::sha256_file(std::path::Path::new(p.as_str())) { Ok(h) => { println!("{h}  {p}"); 0 } Err(e) => { eprintln!("{e}"); 1 } }
}

fn cmd_secure(args: &[String]) -> i32 {
    let cfg = match load_cfg(args) { Ok(c) => c, Err(e) => fatal(&e) };
    for l in ops::secure(&cfg) { println!("{l}"); }
    0
}
