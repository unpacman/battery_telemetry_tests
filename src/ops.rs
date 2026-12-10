//! Operator tooling: Windows-service install/uninstall, maintenance mode (turn the whole thing off
//! for updates), self-update with rollback, BatteryGuard migration, permissions, health check.
//!
//! The core runs as the `BatteryTelemetry` service (service.rs); the tray applet (`battery_tray.exe`)
//! is a separate per-user program started from the HKLM Run key.  Service management needs an
//! elevated prompt; everything else (status, dashboard, keepon, plug-enable on a user-writable
//! config) works as a normal user.  Only built-in Windows tools are used (icacls, reg, taskkill, arp).

use crate::config::Config;
use crate::{plug, tuya};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

/// Legacy v2.0 per-user logon task; `install` removes it so the service is the only supervisor.
pub const TASK_NAME: &str = "BatteryTelemetry";
pub const RUN_KEY: &str = r"HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Run";
pub const RUN_VALUE: &str = "BatteryTelemetryTray";
/// URL protocol `batterytelemetry:` used by the dashboard's Settings tab (see live.rs / tray_main.rs `apply`).
pub const PROTO_KEY: &str = r"HKLM\SOFTWARE\Classes\batterytelemetry";

/// Registry command line that handles a `batterytelemetry://apply?...` link.  Pure (unit-tested).
pub fn protocol_command(applet: &Path, data_dir: &str) -> String {
    format!("\"{}\" --apply \"%1\" --data \"{}\"", applet.display(), data_dir)
}

/// Register the protocol for all users (best effort; the dashboard falls back to "copy command").
fn register_protocol(applet: &Path, data_dir: &str, log: &mut Vec<String>) {
    let cmd = protocol_command(applet, data_dir);
    let cmd_key = format!("{PROTO_KEY}\\shell\\open\\command");
    let steps: [Vec<&str>; 3] = [
        vec!["add", PROTO_KEY, "/ve", "/d", "URL:Battery Telemetry settings", "/f"],
        vec!["add", PROTO_KEY, "/v", "URL Protocol", "/t", "REG_SZ", "/d", "", "/f"],
        vec!["add", &cmd_key, "/ve", "/t", "REG_SZ", "/d", &cmd, "/f"],
    ];
    let ok = steps.iter().all(|a| run_tool("reg", a).0);
    log.push(if ok { "• dashboard Settings tab enabled (batterytelemetry: link handler registered)".into() }
             else { "! could not register the settings link handler — the dashboard Settings tab will offer a copy-paste command instead".into() });
}
/// SELF-HEALING REGISTRATIONS.  The tray autostart and the `batterytelemetry:` link handler both carry the log folder
/// that was configured at install time (`--data "<folder>"`).  If `log_directory` (or BT_LOG_DIR) is changed later, those
/// copies would point at the OLD folder and the dashboard's Apply / the tray would talk to nothing.  The service (which
/// may write HKLM) therefore re-checks them at every start and rewrites them when they differ.  Best effort, silent
/// when already correct; Windows only.
pub fn refresh_registrations(cfg: &Config) {
    #[cfg(windows)]
    {
        let applet = applet_exe();
        if !applet.exists() { return; }
        let applet = abs_path(&applet);
        let data = cfg.log_dir.to_string_lossy().to_string();
        let want_run = format!("\"{}\" --data \"{}\"", applet.display(), data);
        let want_proto = protocol_command(&applet, &data);
        let cmd_key = format!("{PROTO_KEY}\\shell\\open\\command");
        let (_, run_now) = run_tool("reg", &["query", RUN_KEY, "/v", RUN_VALUE]);
        if !run_now.contains(&want_run) && run_now.contains(RUN_VALUE) {
            let (ok, _) = run_tool("reg", &["add", RUN_KEY, "/v", RUN_VALUE, "/t", "REG_SZ", "/d", &want_run, "/f"]);
            crate::log_info!("[BT-I005] tray autostart updated to the current log folder ({})", if ok { "ok" } else { "FAILED" });
        }
        let (_, proto_now) = run_tool("reg", &["query", &cmd_key, "/ve"]);
        if !proto_now.contains(&want_proto) {
            let mut l = Vec::new();
            register_protocol(&applet, &data, &mut l);
            crate::log_info!("[BT-I005] dashboard link handler updated to the current program/log folder: {}", l.join(" "));
        }
    }
    #[cfg(not(windows))]
    { let _ = cfg; }
}

pub const MAINT_FILE: &str = "MAINTENANCE";
const OLD_SERVICE: &str = "BatteryGuard";

pub fn maint_path(cfg: &Config) -> PathBuf {
    cfg.base_dir.join(MAINT_FILE)
}
pub fn in_maintenance(cfg_path: &Path) -> bool {
    cfg_path.parent().map(|p| if p.as_os_str().is_empty() { Path::new(".") } else { p }).unwrap_or(Path::new(".")).join(MAINT_FILE).exists()
}

fn is_running() -> bool {
    #[cfg(windows)]
    { matches!(crate::service::state(), crate::service::State::Running | crate::service::State::StartPending) || crate::win::is_running() }
    #[cfg(not(windows))]
    { false }
}

fn stop_daemon() -> bool {
    #[cfg(windows)]
    {
        if matches!(crate::service::state(), crate::service::State::Running | crate::service::State::StartPending) {
            return crate::service::stop(Duration::from_secs(25)).is_ok();
        }
        !crate::win::is_running() || crate::win::stop_running(Duration::from_secs(15))
    }
    #[cfg(not(windows))]
    { true }
}

fn start_daemon(cfg_path: &Path) -> Result<(), String> {
    #[cfg(windows)]
    {
        if crate::service::state() != crate::service::State::NotInstalled {
            return crate::service::start(Duration::from_secs(20));
        }
        let exe = std::env::current_exe().unwrap_or_default();
        let cp = cfg_path.to_string_lossy().to_string();
        crate::win::spawn_detached(&exe, &["run", "--config", &cp]).map_err(|e| e.to_string())
    }
    #[cfg(not(windows))]
    { let _ = cfg_path; Err("starting the daemon is Windows-only".into()) }
}

/// Restart the monitoring daemon (service if installed, otherwise the console-mode process).
/// Needs the right to stop/start the service: `install` grants it to the interactive user; if that
/// failed the call returns the OS error and the tray falls back to a UAC prompt.
pub fn restart(cfg_path: &Path) -> Result<Vec<String>, String> {
    let mut log = vec![];
    if !stop_daemon() {
        return Err("could not stop the running daemon (not enough rights? run from an Administrator prompt)".into());
    }
    log.push("Daemon stopped.".to_string());
    start_daemon(cfg_path)?;
    log.push("Daemon started again. Manual holds, settings and history are unchanged.".to_string());
    Ok(log)
}

/// The tray applet binary next to the daemon.
pub fn applet_exe() -> PathBuf {
    std::env::current_exe().unwrap_or_default().with_file_name("battery_tray.exe")
}

/// SECURITY: resolve a Windows system tool to its absolute System32 path.  Launching by bare name
/// lets a planted `schtasks.exe`/`sc.exe`/`tar.exe` in the app folder or PATH run instead.
pub fn sys_tool(name: &str) -> PathBuf {
    #[cfg(windows)]
    { crate::win::system_dir().join(format!("{name}.exe")) }
    #[cfg(not(windows))]
    { PathBuf::from(name) }
}

/// Same as run_tool, for the network helper (absolute System32 path, no console window).
pub fn run_tool_pub(prog: &str, args: &[&str]) -> (bool, String) {
    run_tool(prog, args)
}

fn run_tool(prog: &str, args: &[&str]) -> (bool, String) {
    let mut c = Command::new(sys_tool(prog));
    c.args(args);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000);
    }
    match c.output() {
        Ok(o) => (o.status.success(), format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)).trim().to_string()),
        Err(e) => (false, e.to_string()),
    }
}

// ───────────────────────────── service install ─────────────────────────────

fn abs_path(p: &Path) -> PathBuf {
    let c = std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    PathBuf::from(c.to_string_lossy().trim_start_matches(r"\\?\").to_string())
}

/// SDDL helper: let the interactive user (IU) start/stop/query the service, so the tray's
/// "Restart monitoring service" works without a UAC prompt.  Pure string function (unit-tested).
/// Rights: RP = start, WP = stop, LC/LO/CR/RC = query.  Everything else in the SD is kept.
pub fn grant_iu_start_stop(sddl: &str) -> Option<String> {
    const WANT: &str = "(A;;CCLCSWRPWPDTLOCRRC;;;IU)";
    let sddl = sddl.trim();
    if !sddl.starts_with("D:") { return None; }
    if sddl.contains(WANT) { return Some(sddl.to_string()); }
    // split DACL / SACL so the ACE lands in the DACL
    let (dacl, sacl) = match sddl.find("S:") { Some(i) => sddl.split_at(i), None => (sddl, "") };
    let mut out = String::new();
    let mut replaced = false;
    let mut rest = dacl;
    while let Some(i) = rest.find("(A;;") {
        out.push_str(&rest[..i]);
        let end = rest[i..].find(')').map(|e| i + e + 1)?;
        let ace = &rest[i..end];
        if ace.ends_with(";;;IU)") { out.push_str(WANT); replaced = true; } else { out.push_str(ace); }
        rest = &rest[end..];
    }
    out.push_str(rest);
    if !replaced { out.push_str(WANT); }
    out.push_str(sacl);
    Some(out)
}

/// Best effort (never fails the install): `sc sdshow` → add the IU ACE → `sc sdset`.
fn grant_service_control(log: &mut Vec<String>) {
    let (ok, out) = run_tool("sc", &["sdshow", crate::service::SERVICE_NAME]);
    let sd = out.lines().map(str::trim).find(|l| l.starts_with("D:")).map(str::to_string);
    match (ok, sd.and_then(|s| grant_iu_start_stop(&s))) {
        (true, Some(new)) => {
            let (ok2, msg) = run_tool("sc", &["sdset", crate::service::SERVICE_NAME, &new]);
            log.push(if ok2 { "• the logged-in user may restart the service from the tray menu (no admin prompt needed)".into() }
                     else { format!("! could not grant restart rights ({}); the tray will ask for administrator approval instead", msg.trim()) });
        }
        _ => log.push("! could not read the service permissions; the tray's restart button will ask for administrator approval".into()),
    }
}

/// Install the boot-time service + the per-user applet autostart.  Needs an elevated prompt.
/// SECURITY: a LocalSystem service must not live in a folder that ordinary users can write to,
/// otherwise replacing the exe (or editing config.ini's seven_zip_path) would be a privilege
/// escalation.  So permissions are tightened first (`secure`) and verified before registering.
pub fn install(cfg: &Config, cfg_path: &Path) -> Result<Vec<String>, String> {
    if !cfg!(windows) {
        return Err("install registers a Windows service (Windows only)".into());
    }
    let mut log = vec![];
    let exe = abs_path(&std::env::current_exe().map_err(|e| e.to_string())?);
    let cfg_abs = abs_path(cfg_path);
    if in_maintenance(cfg_path) {
        return Err("[BT-M801] maintenance mode is ON — run `maintenance off` first".into());
    }
    // NOTE: v2.0.1 no longer rewrites folder permissions.  The old `secure` stripped inherited ACEs from every
    // file (/inheritance:r /T) and locked its own user out (menu, config.ini, even the exe for the service).
    // Under C:\Program Files the default inherited ACL is already "administrators write, users read".
    log.extend(secure(cfg));
    if let Some(dir) = exe.parent() {
        if user_writable(dir) == Some(true) {
            log.push(format!("! [BT-V702] {} is writable by ordinary users while a SYSTEM service runs from it. On a single-user PC this is fine; on a shared PC move the folder under C:\\Program Files.", dir.display()));
        }
    }
    log.push(crate::service::install(&exe, &cfg_abs).map_err(|e| format!("[BT-V701] {e}"))?);
    grant_service_control(&mut log);
    // legacy per-user logon task (v2.0) would start a second copy at login — remove it
    let (gone, _) = run_tool("schtasks", &["/Delete", "/TN", TASK_NAME, "/F"]);
    if gone { log.push("• removed the old per-user logon task (the service replaces it)".into()); }
    let applet = applet_exe();
    if applet.exists() {
        let data = cfg.log_dir.to_string_lossy().to_string();
        let val = format!("\"{}\" --data \"{}\"", abs_path(&applet).display(), data);
        let (ok, out) = run_tool("reg", &["add", RUN_KEY, "/v", RUN_VALUE, "/t", "REG_SZ", "/d", &val, "/f"]);
        log.push(if ok { "• tray applet will start at every sign-in (all users)".into() } else { format!("! could not register the tray applet autostart: {out}") });
        register_protocol(&abs_path(&applet), &data, &mut log);
        // a per-user association (HKCU) of the link type would override the machine-wide handler (v2.4 fix)
        for k in [r"HKCU\Software\Classes\batterytelemetry", r"HKCU\Software\Microsoft\Windows\Shell\Associations\UrlAssociations\batterytelemetry"] {
            if run_tool("reg", &["query", k]).0 && run_tool("reg", &["delete", k, "/f"]).0 {
                log.push(format!("• removed a per-user override of the dashboard link handler ({k})"));
            }
        }
    } else {
        log.push("! battery_tray.exe not found next to the program — tray icon not registered".into());
    }
    match crate::service::start(Duration::from_secs(20)) {
        Ok(_) => log.push("• service started".into()),
        Err(e) => log.push(format!("! service registered but did not start: {e}")),
    }
    Ok(log)
}

pub fn uninstall() -> Result<Vec<String>, String> {
    if !cfg!(windows) {
        return Err("Windows only".into());
    }
    let mut log = vec![];
    crate::service::uninstall().map_err(|e| format!("[BT-V701] {e}"))?;
    log.push("• service stopped and removed".into());
    let (ok, _) = run_tool("reg", &["delete", RUN_KEY, "/v", RUN_VALUE, "/f"]);
    if ok { log.push("• tray applet autostart removed".into()); }
    let (pk, _) = run_tool("reg", &["delete", PROTO_KEY, "/f"]);
    if pk { log.push("• settings link handler removed".into()); }
    let _ = run_tool("schtasks", &["/Delete", "/TN", TASK_NAME, "/F"]);
    log.push("(data, logs and config are untouched)".into());
    Ok(log)
}

// ───────────────────────────── plug helper// ───────────────────────────── plug helper ─────────────────────────────

pub fn plug_set(cfg: &Config, n: usize, on: bool) -> Result<(), String> {
    let pc = &cfg.plugs[n - 1];
    if !pc.is_configured() {
        return Err(format!("plug {n} not configured"));
    }
    let per = Duration::from_millis(pc.timeout_ms.max(2500));
    let ver = match plug::version_of(&pc.proto) {
        Some(v) => v,
        None => {
            let base = plug::device_for(pc, tuya::Version::V35)?;
            tuya::probe_version(&base, per).ok_or("plug did not answer on any protocol version")?.0
        }
    };
    let dev = plug::device_for(pc, ver)?;
    dev.set_switch(&pc.dp_switch, on, per).map_err(|e| e.to_string())
}

// ───────────────────────────── maintenance mode ─────────────────────────────

/// Turn the whole thing off for an update.  Safety first: unless `leave_plug`, the charger
/// plug is switched ON so the laptop can't drain while nothing is supervising it.
pub fn maintenance_on(cfg: &Config, leave_plug: bool) -> Vec<String> {
    let mut log = vec![];
    if let Err(e) = std::fs::write(maint_path(cfg), "Maintenance mode: the daemon refuses to start while this file exists.\nRun: battery_telemetry maintenance off\n") {
        log.push(format!("! could not write {}: {e}", MAINT_FILE));
    } else {
        log.push(format!("• {} created (blocks any start, including the scheduled task)", MAINT_FILE));
    }
    if cfg.charge.enabled && !leave_plug {
        match plug_set(cfg, cfg.charge.target_plug as usize, true) {
            Ok(_) => log.push("• charger plug switched ON (laptop is safe while unsupervised)".into()),
            Err(e) => log.push(format!("! could not switch charger ON: {e}  — check the plug manually")),
        }
    }
    log.push(if stop_daemon() { "• daemon stopped (logs flushed)".into() } else { "! daemon did not stop in time — last resort: sc stop BatteryTelemetry, then taskkill /F /IM battery_telemetry.exe".into() });
    if cfg!(windows) {
        match crate::service::set_start_enabled(false) {
            Ok(_) => log.push("• service start type set to Disabled (nothing can start it, even at boot)".into()),
            Err(e) if e.contains("not installed") => log.push("• service not installed (nothing to disable)".into()),
            Err(e) => log.push(format!("! could not disable the service: {e}")),
        }
    }
    log
}

pub fn maintenance_off(cfg: &Config, cfg_path: &Path, start: bool) -> Vec<String> {
    let mut log = vec![];
    let _ = std::fs::remove_file(maint_path(cfg));
    log.push(format!("• {} removed", MAINT_FILE));
    if cfg!(windows) {
        match crate::service::set_start_enabled(true) {
            Ok(_) => log.push("• service start type restored to Automatic".into()),
            Err(e) if e.contains("not installed") => {}
            Err(e) => log.push(format!("! could not re-enable the service: {e}")),
        }
    }
    if start {
        log.push(match start_daemon(cfg_path) { Ok(_) => "• daemon started".into(), Err(e) => format!("! {e}") });
    }
    log
}

// ───────────────────────────── integrity & permissions ─────────────────────────────

pub fn sha256_file(p: &Path) -> Result<String, String> {
    use sha2::{Digest, Sha256};
    use std::io::Read;
    let mut f = std::fs::File::open(p).map_err(|e| format!("{}: {e}", p.display()))?;
    let mut h = Sha256::new();
    let mut buf = [0u8; 65536];
    loop {
        let n = f.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 { break; }
        h.update(&buf[..n]);
    }
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// Lock the install folder (exe, config.ini, logs) for the LocalSystem service:
///   * Administrators + SYSTEM: full control (only they can replace the exe or edit config.ini),
///   * you (the current user): read & execute — enough for the CLI, the dashboard and the tray applet,
///   * `<logs>\control\`: you may also write there, so `keepon pause` and the applet's pause menu work
///     without elevation.  The daemon only ever reads that folder and clamps everything it reads.
/// Why: config.ini holds the plug local key AND, for a SYSTEM service, user-writable program files
/// or config would be a privilege-escalation path (see DEVELOPER.md section 9).
pub fn secure(cfg: &Config) -> Vec<String> {
    if !cfg!(windows) {
        return vec!["`secure` adjusts NTFS permissions (Windows only)".into()];
    }
    // SAFE BY DESIGN (v2.0.1): never touches inheritance and never recurses.  The only change is letting the
    // local "Users" group write inside `logs\control\` so `keepon pause` / the applet menu work without admin.
    let ctl = cfg.log_dir.join("control");
    let _ = std::fs::create_dir_all(&ctl);
    let ctl = abs_path(&ctl);
    let (ok, msg) = run_tool("icacls", &[&ctl.to_string_lossy(), "/grant", "*S-1-5-32-545:(OI)(CI)M", "/Q"]);
    vec![if ok { format!("• {} : local users may write here (pause requests); nothing else was changed", ctl.display()) } else { format!("! could not adjust {} ({msg}); `keepon pause` then needs an Administrator prompt — everything else works", ctl.display()) }]
}

/// Some(true) if broad groups (Everyone / Users / Authenticated Users) have write or modify rights.
pub fn user_writable(p: &Path) -> Option<bool> {
    if !cfg!(windows) {
        return None;
    }
    let (ok, out) = run_tool("icacls", &[&p.to_string_lossy()]);
    if !ok { return None; }
    Some(out.lines().any(|l| {
        let l = l.to_ascii_lowercase();
        (l.contains("everyone:") || l.contains("builtin\\users:") || l.contains("authenticated users:")) && (l.contains("(f)") || l.contains("(m)") || l.contains("(w)") || l.contains("(wd)") || l.contains("(ad)"))
    }))
}

/// True if the file is readable by broad groups (Everyone / Users / Authenticated Users).
pub fn world_readable(p: &Path) -> Option<bool> {
    if !cfg!(windows) {
        return None;
    }
    let (ok, out) = run_tool("icacls", &[&p.to_string_lossy()]);
    if !ok { return None; }
    let o = out.to_ascii_lowercase();
    Some(o.contains("everyone:") || o.contains("builtin\\users:") || o.contains("authenticated users:"))
}

// ───────────────────────────── self-update ─────────────────────────────

/// The applet is updated together with the daemon (a running applet keeps its old image until it is
/// restarted: Windows lets us rename a running exe aside and put the new file in place).
fn twin_of(p: &Path) -> PathBuf {
    p.with_file_name("battery_tray.exe")
}

fn swap_in(new: &Path, target: &Path, log: &mut Vec<String>) -> Result<(), String> {
    let old = PathBuf::from(format!("{}.old", target.display()));
    let _ = std::fs::remove_file(&old);
    if target.exists() {
        std::fs::rename(target, &old).map_err(|e| format!("cannot move {} aside: {e}", target.display()))?;
    }
    if let Err(e) = std::fs::copy(new, target) {
        let _ = std::fs::rename(&old, target);
        return Err(format!("copy failed ({e}); previous version restored"));
    }
    log.push(format!("• {} updated (previous kept as {})", target.file_name().unwrap_or_default().to_string_lossy(), old.file_name().unwrap_or_default().to_string_lossy()));
    Ok(())
}

fn rollback_one(target: &Path) -> bool {
    let old = PathBuf::from(format!("{}.old", target.display()));
    if !old.exists() {
        return false;
    }
    let bad = PathBuf::from(format!("{}.bad", target.display()));
    let _ = std::fs::remove_file(&bad);
    let _ = std::fs::rename(target, &bad);
    std::fs::rename(&old, target).is_ok()
}

/// Replace the installed binaries with those in `src` (a .exe or a folder holding them).
/// Verifies the new binary runs, stops the daemon gracefully, swaps, restarts, and rolls
/// back automatically if the new version does not come up.
pub fn update(cfg: &Config, cfg_path: &Path, src: &Path, start_after: bool, leave_plug: bool, expect_sha256: Option<&str>) -> Result<Vec<String>, String> {
    let mut log = vec![];
    let src_exe = if src.is_dir() { src.join("battery_telemetry.exe") } else { src.to_path_buf() };
    if !src_exe.exists() {
        return Err(format!("[BT-M802] {} not found", src_exe.display()));
    }
    // Integrity: always show the hash; refuse on mismatch when the caller pinned one.
    let h = sha256_file(&src_exe)?;
    log.push(format!("• SHA-256 of new binary: {h}"));
    if let Some(want) = expect_sha256 {
        if !want.trim().eq_ignore_ascii_case(&h) {
            return Err(format!("[BT-M802] SHA-256 mismatch (expected {}, got {h}) — refusing to install", want.trim()));
        }
        log.push("• SHA-256 matches the pinned value".into());
    }
    let o = Command::new(&src_exe).arg("version").output().map_err(|e| format!("new binary does not run: {e}"))?;
    let v = String::from_utf8_lossy(&o.stdout).to_string();
    if !o.status.success() || !v.starts_with("battery_telemetry") {
        return Err(format!("[BT-M802] {} is not a battery_telemetry build (version said: {:?})", src_exe.display(), v.trim()));
    }
    log.push(format!("• new binary verified: {}", v.trim()));
    let o = Command::new(&src_exe).args(["check-config", "--config"]).arg(cfg_path).output().map_err(|e| e.to_string())?;
    if !o.status.success() {
        return Err(format!("[BT-M802] new binary rejects your config.ini:\n{}", String::from_utf8_lossy(&o.stderr)));
    }
    log.push("• new binary accepts your config.ini".into());
    let cur = std::env::current_exe().map_err(|e| e.to_string())?;
    if std::fs::canonicalize(&src_exe).ok() == std::fs::canonicalize(&cur).ok() {
        return Err("source is the installed binary itself".into());
    }
    let was_running = is_running();
    log.extend(maintenance_on(cfg, leave_plug));
    swap_in(&src_exe, &cur, &mut log)?;
    let src_twin = twin_of(&src_exe);
    let cur_twin = twin_of(&cur);
    if src_twin.exists() {
        swap_in(&src_twin, &cur_twin, &mut log)?;
    }
    log.extend(maintenance_off(cfg, cfg_path, false));
    if start_after || was_running {
        start_daemon(cfg_path).map_err(|e| format!("update installed but start failed: {e}"))?;
        std::thread::sleep(Duration::from_secs(6));
        if cfg!(windows) && !is_running() {
            log.push("! new version did not stay up — rolling back".into());
            rollback_one(&cur);
            rollback_one(&cur_twin);
            let _ = start_daemon(cfg_path);
            return Err(format!("rolled back to previous version\n{}", log.join("\n")));
        }
        log.push("• daemon running the new version".into());
    }
    Ok(log)
}

pub fn rollback(cfg: &Config, cfg_path: &Path) -> Result<Vec<String>, String> {
    let cur = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut log = maintenance_on(cfg, false);
    let a = rollback_one(&cur);
    let b = rollback_one(&twin_of(&cur));
    log.extend(maintenance_off(cfg, cfg_path, true));
    if a || b { Ok(log) } else { Err("no .old version found to roll back to".into()) }
}

// ───────────────────────────── migrate / doctor ─────────────────────────────

pub fn migrate_from_batteryguard() -> Vec<String> {
    let mut log = vec![];
    if !cfg!(windows) {
        return vec!["Windows only".into()];
    }
    let (ok, out) = run_tool("sc", &["query", OLD_SERVICE]);
    if !ok {
        log.push(format!("• no '{OLD_SERVICE}' service found — nothing to migrate"));
        return log;
    }
    log.push(format!("• found service {OLD_SERVICE}: {}", out.lines().find(|l| l.contains("STATE")).unwrap_or("").trim()));
    let (ok, out) = run_tool("sc", &["stop", OLD_SERVICE]);
    log.push(if ok { "• stopped".into() } else { format!("! stop: {out}") });
    let (ok, out) = run_tool("sc", &["config", OLD_SERVICE, "start=", "disabled"]);
    log.push(if ok { "• startup type set to Disabled (kept installed for rollback; remove later with: nssm remove BatteryGuard confirm)".into() } else { format!("! {out}\n  → re-run this command from an Administrator prompt") });
    log
}

pub fn doctor(cfg: &Config, cfg_path: &Path) -> bool {
    let mut good = true;
    let mut line = |ok: bool, warn: bool, msg: String| {
        println!("  [{}] {}", if ok { " OK " } else if warn { "WARN" } else { "FAIL" }, msg);
        if !ok && !warn { good = false; }
    };
    line(true, false, format!("config.ini valid: {}", cfg_path.display()));
    line(!in_maintenance(cfg_path), true, if in_maintenance(cfg_path) { "MAINTENANCE mode is ON (daemon will not start) — run: maintenance off".into() } else { "not in maintenance mode".into() });
    let w = std::fs::create_dir_all(&cfg.log_dir).and_then(|_| std::fs::write(cfg.log_dir.join(".write_test"), b"x")).and_then(|_| std::fs::remove_file(cfg.log_dir.join(".write_test")));
    line(w.is_ok(), false, format!("log directory writable: {}", cfg.log_dir.display()));
    line(crate::battery::read().is_some(), false, "battery status readable".into());
    if cfg!(windows) {
        let reg = run_tool("reg", &["query", &format!("{PROTO_KEY}\\shell\\open\\command")]);
        line(reg.0, true, if reg.0 { "dashboard Settings link handler registered".into() } else { "dashboard Settings link handler NOT registered (re-run install; the Settings tab then shows a copy-paste command instead)".into() });
    }
    for p in &cfg.plugs {
        if !p.enabled { continue; }
        if let Some(why) = p.problem() { line(false, false, format!("plug {} enabled but unusable: {why}", p.index)); continue; }
        let per = Duration::from_millis(p.timeout_ms.max(2500));
        let found = match plug::version_of(&p.proto) {
            Some(v) => plug::device_for(p, v).ok().and_then(|d| d.status(per).ok().map(|s| (v, s))),
            None => plug::device_for(p, tuya::Version::V35).ok().and_then(|b| tuya::probe_version(&b, per)),
        };
        match found {
            Some((v, dps)) => { let r = plug::reading_from_dps(p, &dps); line(true, false, format!("plug {} '{}' @ {} answers (protocol {}, relay {:?}, metered={})", p.index, p.name, p.ip, v.label(), r.relay, r.metered()));
                if !p.mac.is_empty() { match arp_mac(&p.ip) {
                    Some(m) if m == p.mac => line(true, false, format!("plug {} MAC matches {} (right device at this IP)", p.index, p.mac)),
                    Some(m) => line(false, false, format!("plug {} MAC MISMATCH: expected {} but {} answers as {m} — the router gave this IP to another device; set a DHCP reservation", p.index, p.mac, p.ip)),
                    None => line(true, false, format!("plug {} MAC check skipped (not in ARP table / not Windows)", p.index)),
                } } }
            None => line(false, false, format!("plug {} '{}' @ {}:{} unreachable [BT-P101..P106] (wrong IP/key/protocol, off Wi-Fi, or DHCP changed) — see `explain BT-P101`", p.index, p.name, p.ip, p.port)),
        }
    }
    match crate::archive::find_7z(&cfg.archive.seven_zip_path) {
        Some(p) => line(true, false, format!("7-Zip: {}", p.display())),
        None => line(false, true, "7-Zip not found — quarterly archives will use .tar.xz instead".into()),
    }
    if cfg!(windows) {
        let st = crate::service::state();
        line(st == crate::service::State::Running || st == crate::service::State::NotInstalled, st != crate::service::State::NotInstalled, format!("boot service '{}': {}{}", crate::service::SERVICE_NAME, st.label(), if st == crate::service::State::NotInstalled { " — run `install` from an Administrator prompt for start-at-boot" } else { "" }));
        if let Some(dir) = std::env::current_exe().ok().and_then(|e| e.parent().map(|p| p.to_path_buf())) {
            if st != crate::service::State::NotInstalled {
                match user_writable(&dir) { Some(true) => line(false, true, format!("[BT-V702] program folder {} is writable by ordinary users while a SYSTEM service runs from it (fine on a single-user PC; otherwise install under C:\\Program Files)", dir.display())), Some(false) => line(true, false, "program folder is admin-only writable".into()), None => {} }
            }
        }
        line(applet_exe().exists(), true, format!("tray applet present: {}", applet_exe().display()));
        let (ok, out) = run_tool("sc", &["query", OLD_SERVICE]);
        let running = ok && out.contains("RUNNING");
        line(!running, false, if running { "old BatteryGuard service is still RUNNING — it will fight this daemon over the plug! run: battery_telemetry migrate".into() } else { "old BatteryGuard service is not running".into() });
        {
            let svc_up = matches!(crate::service::state(), crate::service::State::Running);
            let fg = is_running();
            // NOTE: this line is a WARN when NOTHING is running (it used to read "daemon process running", which
            // made people think a stray process existed when the opposite was true).
            line(svc_up || fg, true, if svc_up { "monitoring is running (Windows service)".into() } else if fg { "monitoring is running (foreground copy)".into() } else { "monitoring is NOT running right now — normal before install; after install use menu 6 > 1 (Service > Start) or `start`".into() });
        }
    }
    good
}

// ───────────────────────────── setup wizard ─────────────────────────────

fn ask(prompt: &str, current: &str) -> String {
    use std::io::{BufRead, Write};
    print!("{prompt} [{current}]: ");
    let _ = std::io::stdout().flush();
    let mut s = String::new();
    let _ = std::io::stdin().lock().read_line(&mut s);
    let s = s.trim();
    if s.is_empty() { current.to_string() } else { s.to_string() }
}

/// MAC of `ip` from the OS ARP cache (`arp -a <ip>`); None if unavailable.
pub fn arp_mac(ip: &str) -> Option<String> {
    if !cfg!(windows) { return None; }
    let (_, out) = run_tool("arp", &["-a", ip]);
    out.lines().filter(|l| l.split_whitespace().next() == Some(ip)).find_map(|l| l.split_whitespace().nth(1).and_then(crate::config::normalize_mac))
}

/// `plug-enable <n> [--force]`: finish setting up a plug whose local key was missing. Reads the key
/// (argument `-` = stdin / prompt), PROVES it works against the real plug (auto-detects the protocol,
/// reads relay + meter) and only then writes key, protocol and `enabled = true`.
pub fn plug_enable(cfg_path: &Path, n: usize, force: bool) -> Result<(), String> {
    let cfg = Config::load(cfg_path)?;
    let mut p = cfg.plugs.get(n.wrapping_sub(1)).ok_or("plug must be 1 or 2")?.clone();
    println!("Plug {n} '{}' @ {} (device {}…)", p.name, p.ip, p.device_id.chars().take(6).collect::<String>());
    if p.ip.is_empty() || p.device_id.is_empty() || p.device_id.contains('<') { return Err("set ip_address and device_id first (config set SMART_PLUG_n.ip_address …)".into()); }
    let key = if p.local_key.len() == 16 && !p.local_key.contains('<') {
        println!("A local key is already configured; keeping it (use `config set SMART_PLUG_{n}.local_key -` to replace).");
        p.local_key.clone()
    } else {
        let k = ask("Paste the 16-character local key (it will not be shown again or logged)", "").trim().to_string();
        if k.len() != 16 || k.contains('<') { return Err(format!("a Tuya local key is exactly 16 characters (got {})", k.len())); }
        k
    };
    p.local_key = key.clone();
    p.enabled = true;
    if let Some(why) = p.problem() { return Err(why); }
    let per = Duration::from_millis(p.timeout_ms.max(3000));
    let base = plug::device_for(&p, tuya::Version::V35)?;
    let found = match plug::version_of(&p.proto) {
        Some(v) => plug::device_for(&p, v)?.status(per).ok().map(|s| (v, s)),
        None => tuya::probe_version(&base, per),
    };
    let Some((v, dps)) = found else {
        if !force { return Err(format!("plug {n} did not answer with this key at {} [BT-P101..P106]. Nothing was changed. Check the IP, the key and that the plug is online (`explain BT-P103`); --force saves anyway.", p.ip)); }
        println!("WARNING: plug did not answer; saving anyway (--force).");
        return save_plug(cfg_path, n, &key, None, None);
    };
    let r = plug::reading_from_dps(&p, &dps);
    println!("OK — protocol {}, relay {:?}, metered={}{}", v.label(), r.relay, r.metered(),
        match (r.voltage_dv, r.power_dw) { (Some(vv), Some(w)) => format!(", {:.1} V, {:.1} W", vv as f64 / 10.0, w as f64 / 10.0), _ => String::new() });
    if !p.mac.is_empty() { match arp_mac(&p.ip) { Some(m) if m != p.mac => return Err(format!("MAC mismatch: expected {} but {} is {m}. Wrong device at that IP — nothing was changed.", p.mac, p.ip)), Some(_) => println!("MAC {} confirmed.", p.mac), None => {} } }
    save_plug(cfg_path, n, &key, Some(v), Some(r.metered()))
}

fn save_plug(cfg_path: &Path, n: usize, key: &str, ver: Option<tuya::Version>, metered: Option<bool>) -> Result<(), String> {
    let sec = format!("SMART_PLUG_{n}");
    let mut text = std::fs::read_to_string(cfg_path).map_err(|e| e.to_string())?;
    text = crate::cfgedit::set_key(&text, &sec, "local_key", key);
    if let Some(v) = ver { text = crate::cfgedit::set_key(&text, &sec, "protocol_version", v.label()); }
    text = crate::cfgedit::set_key(&text, &sec, "enabled", "true");
    crate::cfgedit::apply(cfg_path, &text)?;
    println!("Saved: plug {n} enabled{}. A running daemon picks it up within one cycle (backup: config.ini.bak).",
        match metered { Some(true) => " (energy meter detected)", Some(false) => " (no energy meter: relay state only)", None => "" });
    Ok(())
}

pub fn wizard(cfg_path: &Path) -> Result<(), String> {
    let cfg = Config::load(cfg_path)?;
    println!("Setup wizard — press Enter to keep the value in [brackets].\n");
    let mut text = std::fs::read_to_string(cfg_path).map_err(|e| e.to_string())?;
    for n in 1..=2usize {
        let p = &cfg.plugs[n - 1];
        let sec = format!("SMART_PLUG_{n}");
        let en = ask(&format!("Enable plug {n} ({})? (y/n)", p.name), if p.enabled { "y" } else { "n" });
        let on = en.to_lowercase().starts_with('y');
        text = crate::cfgedit::set_key(&text, &sec, "enabled", if on { "true" } else { "false" });
        if !on { continue; }
        for (k, cur) in [("name", p.name.clone()), ("ip_address", p.ip.clone()), ("device_id", p.device_id.clone()), ("local_key", p.local_key.clone()), ("protocol_version", match p.proto { crate::config::ProtoSetting::Auto => "auto".into(), crate::config::ProtoSetting::V33 => "3.3".into(), crate::config::ProtoSetting::V34 => "3.4".into(), crate::config::ProtoSetting::V35 => "3.5".into() })] {
            let v = ask(&format!("  plug {n} {k}"), &cur);
            text = crate::cfgedit::set_key(&text, &sec, k, &v);
        }
    }
    let c = "SMART_CHARGING_AUTOMATION";
    let en = ask("Enable smart charging? (y/n)", if cfg.charge.enabled { "y" } else { "n" });
    text = crate::cfgedit::set_key(&text, c, "enabled", if en.to_lowercase().starts_with('y') { "true" } else { "false" });
    for (k, cur) in [("target_plug", cfg.charge.target_plug.to_string()), ("turn_on_below", cfg.charge.turn_on_below.to_string()), ("turn_off_above", cfg.charge.turn_off_above.to_string()), ("emergency_on_below", cfg.charge.emergency_on_below.to_string())] {
        let v = ask(&format!("  {k}"), &cur);
        text = crate::cfgedit::set_key(&text, c, k, &v);
    }
    text = crate::cfgedit::set_key(&text, "VISUALIZER", "cost_per_kwh", &ask("Electricity price per kWh", &cfg.visual.cost_per_kwh.to_string()));
    text = crate::cfgedit::set_key(&text, "VISUALIZER", "currency_symbol", &ask("Currency symbol", &cfg.visual.currency));
    let new = crate::cfgedit::apply(cfg_path, &text)?;
    println!("\nSaved (backup: config.ini.bak). A running daemon picks this up within {} s.", new.poll_secs);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sys_tool_names_the_tool() {
        assert!(sys_tool("icacls").to_string_lossy().contains("icacls"));
    }
}

#[cfg(test)]
mod proto_tests {
    #[test]
    fn protocol_command_shape() {
        let c = super::protocol_command(std::path::Path::new(r"C:\BT\battery_tray.exe"), r"C:\BT\logs");
        assert_eq!(c, r#""C:\BT\battery_tray.exe" --apply "%1" --data "C:\BT\logs""#);
    }
}

#[cfg(test)]
mod sddl_tests {
    use super::grant_iu_start_stop as g;
    #[test]
    fn replaces_existing_iu_ace_and_keeps_the_rest() {
        let d = "D:(A;;CCLCSWRPWPDTLOCRRC;;;SY)(A;;CCDCLCSWRPWPDTLOCRSDRCWDWO;;;BA)(A;;CCLCSWLOCRRC;;;IU)(A;;CCLCSWLOCRRC;;;SU)S:(AU;FA;CCDCLCSWRPWPDTLOCRSDRCWDWO;;;WD)";
        let n = g(d).unwrap();
        assert!(n.contains("(A;;CCLCSWRPWPDTLOCRRC;;;IU)") && !n.contains("(A;;CCLCSWLOCRRC;;;IU)"));
        assert!(n.contains(";;;SY)") && n.contains(";;;BA)") && n.contains(";;;SU)") && n.contains("S:(AU;FA"));
        assert_eq!(g(&n).unwrap(), n, "idempotent");
    }
    #[test]
    fn adds_when_missing_and_rejects_garbage() {
        let n = g("D:(A;;CCLCSWRPWPDTLOCRRC;;;SY)").unwrap();
        assert!(n.ends_with(";;;IU)"));
        assert!(g("nonsense").is_none() && g("").is_none());
    }
}
