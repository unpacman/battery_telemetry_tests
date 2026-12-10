//! Windows service wrapper: the core daemon runs as `BatteryTelemetry` (LocalSystem, automatic start)
//! so monitoring and smart charging work BEFORE anyone logs in and come back by themselves after a
//! crash, a power cut or a BSOD.
//!
//! RECOVERY CHAIN (all configured by `install`):
//!   1. SCM "recovery actions": restart after 5 s, 15 s, then every 60 s forever (failure counter
//!      resets after a day without failures).  `FAILURE_ACTIONS_FLAG` makes a non-zero exit code count too.
//!   2. In-process watchdog (see `run`): if the engine thread dies or stops completing cycles for
//!      `max(5 min, 10 ticks)`, the service exits with an error code ⇒ step 1 restarts it.
//!   3. At start the engine detects an unclean previous run (`running.marker`, BT-I002), logs it,
//!      raises an alert for the tray applet and immediately re-enforces plug states.
//!   4. A config.ini that no longer parses falls back to `config.lastgood.ini` (BT-K302).
//!
//! SECURITY: LocalSystem + files that a normal user can edit would be a privilege-escalation path
//! (config.ini → seven_zip_path / log_directory; exe replacement).  `install` therefore refuses to
//! run until the program folder is admin-only writable (ops::secure does that) — see DEVELOPER.md section 9.
//!
//! Non-Windows builds get stubs so the rest of the crate compiles and is testable on Linux.

use std::path::Path;

pub const SERVICE_NAME: &str = "BatteryTelemetry";
pub const DISPLAY_NAME: &str = "Battery & Smart-Plug Telemetry";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    NotInstalled,
    Stopped,
    StartPending,
    StopPending,
    Running,
    Other(u32),
}

impl State {
    pub fn label(self) -> &'static str {
        match self {
            State::NotInstalled => "not installed",
            State::Stopped => "stopped",
            State::StartPending => "starting",
            State::StopPending => "stopping",
            State::Running => "running",
            State::Other(_) => "other",
        }
    }
}

#[cfg(windows)]
mod imp {
    use super::*;
    use crate::engine::{self, Event, Shared};
    use crate::{log_crit, log_error, log_info, log_warn};
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicIsize, AtomicU32, Ordering};
    use std::sync::mpsc::Sender;
    use std::sync::{Arc, Condvar, Mutex, OnceLock};
    use std::thread::JoinHandle;
    use std::time::{Duration, Instant};
    use windows_sys::Win32::Foundation::*;
    use windows_sys::Win32::System::Services::*;

    type Prepared = (Arc<Shared>, Sender<Event>, JoinHandle<()>);
    type Prepare = Box<dyn FnOnce() -> Result<Prepared, String> + Send>;

    const PBT_APMSUSPEND: u32 = 0x0004;
    const PBT_APMRESUMESUSPEND: u32 = 0x0007;
    const PBT_APMRESUMEAUTOMATIC: u32 = 0x0012;

    static STATUS_HANDLE: AtomicIsize = AtomicIsize::new(0);
    static CHECKPOINT: AtomicU32 = AtomicU32::new(1);
    static PREPARE: Mutex<Option<Prepare>> = Mutex::new(None);
    static SHARED: OnceLock<(Arc<Shared>, Mutex<Sender<Event>>)> = OnceLock::new();
    static STOP: (Mutex<bool>, Condvar) = (Mutex::new(false), Condvar::new());
    static EXIT_CODE: AtomicU32 = AtomicU32::new(0);

    fn w(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    fn report(state: u32, accepted: u32, exit: u32, wait_hint: u32) {
        let h = STATUS_HANDLE.load(Ordering::SeqCst);
        if h == 0 {
            return;
        }
        let pending = state == SERVICE_START_PENDING || state == SERVICE_STOP_PENDING;
        let st = SERVICE_STATUS {
            dwServiceType: SERVICE_WIN32_OWN_PROCESS,
            dwCurrentState: state,
            dwControlsAccepted: if pending { 0 } else { accepted },
            dwWin32ExitCode: exit,
            dwServiceSpecificExitCode: 0,
            dwCheckPoint: if pending { CHECKPOINT.fetch_add(1, Ordering::SeqCst) } else { 0 },
            dwWaitHint: wait_hint,
        };
        unsafe {
            SetServiceStatus(h as SERVICE_STATUS_HANDLE, &st);
        }
    }

    fn request_stop() {
        let (m, c) = &STOP;
        *m.lock().unwrap_or_else(|e| e.into_inner()) = true;
        c.notify_all();
    }

    /// Runs on an SCM thread.  A panic must never unwind into the SCM (UB), hence catch_unwind.
    unsafe extern "system" fn handler(control: u32, event: u32, _data: *mut c_void, _ctx: *mut c_void) -> u32 {
        let r = std::panic::catch_unwind(|| match control {
            SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN => {
                report(SERVICE_STOP_PENDING, 0, 0, 20_000);
                request_stop();
                NO_ERROR
            }
            SERVICE_CONTROL_POWEREVENT => {
                if let Some((sh, tx)) = SHARED.get() {
                    match event {
                        // Windows waits for this handler, so keep the plug-OFF budget short (2 s).
                        PBT_APMSUSPEND => engine::handle_suspend(sh, Duration::from_millis(2000)),
                        PBT_APMRESUMESUSPEND | PBT_APMRESUMEAUTOMATIC => {
                            // The wall clock jumped over the sleep: the engine has not had a chance to run yet.
                            sh.heartbeat.store(crate::timeutil::now_unix() as u64, Ordering::Relaxed);
                            let _ = tx.lock().unwrap_or_else(|e| e.into_inner()).send(Event::Resume);
                        }
                        _ => {}
                    }
                }
                NO_ERROR
            }
            SERVICE_CONTROL_INTERROGATE => NO_ERROR,
            _ => ERROR_CALL_NOT_IMPLEMENTED,
        });
        r.unwrap_or(NO_ERROR)
    }

    unsafe extern "system" fn service_main(_argc: u32, _argv: *mut *mut u16) {
        let name = w(SERVICE_NAME);
        let h = RegisterServiceCtrlHandlerExW(name.as_ptr(), Some(handler), std::ptr::null());
        if h.is_null() {
            return;
        }
        STATUS_HANDLE.store(h as isize, Ordering::SeqCst);
        report(SERVICE_START_PENDING, 0, 0, 15_000);
        let code = std::panic::catch_unwind(run_inner).unwrap_or(1);
        EXIT_CODE.store(code, Ordering::SeqCst);
        report(SERVICE_STOPPED, 0, if code == 0 { 0 } else { ERROR_SERVICE_SPECIFIC_ERROR }, 0);
    }

    /// Returns 0 for a clean stop, non-zero ⇒ SCM applies the recovery actions (restart).
    fn run_inner() -> u32 {
        let Some(prepare) = PREPARE.lock().unwrap_or_else(|e| e.into_inner()).take() else { return 1 };
        let (sh, tx, handle) = match prepare() {
            Ok(x) => x,
            Err(e) => {
                crate::logger::log(crate::logger::Level::Critical, &format!("service start failed: {e}"));
                return 1;
            }
        };
        let _ = SHARED.set((sh.clone(), Mutex::new(tx.clone())));
        report(SERVICE_RUNNING, SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN | SERVICE_ACCEPT_POWEREVENT, 0, 0);
        log_info!("Service running (pid {}); recovery actions restart it on failure", std::process::id());

        let mut code = 0;
        let (m, c) = &STOP;
        let mut stopped = m.lock().unwrap_or_else(|e| e.into_inner());
        let started = Instant::now();
        let mut last_loop = crate::timeutil::now_unix() as u64;
        loop {
            if *stopped {
                break;
            }
            if handle.is_finished() {
                log_crit!("[BT-E902] engine thread ended unexpectedly — exiting so Windows restarts the service");
                code = 2;
                break;
            }
            // WATCHDOG: the engine stamps `heartbeat` after every cycle.
            let cfg = sh.cfg();
            let limit = (10 * engine::tick_secs(&cfg)).max(300);
            let now_w = crate::timeutil::now_unix() as u64;
            // SLEEP-AWARE: this loop wakes every 5 s.  If the wall clock moved far more than that, the machine was
            // suspended (or the clock was stepped) - the engine was frozen with us, so that time is not "no progress".
            // (Before 2.2.1 this raised false BT-E904 kills right after resume, aborting in-flight plug commands.)
            let gap = now_w.saturating_sub(last_loop);
            last_loop = now_w;
            if gap > 30 {
                log_info!("[BT-I006] wall clock advanced {gap}s between watchdog checks (sleep/hibernate or clock change) - watchdog baseline reset");
                sh.heartbeat.store(now_w, Ordering::Relaxed);
                stopped = c.wait_timeout(stopped, Duration::from_secs(5)).unwrap_or_else(|e| e.into_inner()).0;
                continue;
            }
            let age = now_w.saturating_sub(sh.heartbeat.load(Ordering::Relaxed));
            if started.elapsed() > Duration::from_secs(limit) && age > limit {
                log_crit!("[BT-E904] engine made no progress for {age}s (limit {limit}s) — exiting so Windows restarts the service");
                code = 3;
                break;
            }
            stopped = c.wait_timeout(stopped, Duration::from_secs(5)).unwrap_or_else(|e| e.into_inner()).0;
        }
        drop(stopped);
        report(SERVICE_STOP_PENDING, 0, 0, 20_000);
        sh.stop.store(true, Ordering::SeqCst);
        let _ = tx.send(Event::Quit);
        // Bounded join: a wedged engine must not keep the service from stopping.
        let end = Instant::now() + Duration::from_secs(15);
        while !handle.is_finished() && Instant::now() < end {
            report(SERVICE_STOP_PENDING, 0, 0, 20_000);
            std::thread::sleep(Duration::from_millis(200));
        }
        if handle.is_finished() {
            let _ = handle.join();
        } else {
            log_warn!("engine did not stop within 15 s — exiting anyway");
        }
        log_info!("Service stopped (code {code})");
        code
    }

    /// Called from `battery_telemetry service-run` (started by the SCM).  Blocks until the service ends.
    pub fn run(prepare: Prepare) -> i32 {
        *PREPARE.lock().unwrap_or_else(|e| e.into_inner()) = Some(prepare);
        let name = w(SERVICE_NAME);
        let table = [
            SERVICE_TABLE_ENTRYW { lpServiceName: name.as_ptr() as *mut u16, lpServiceProc: Some(service_main) },
            SERVICE_TABLE_ENTRYW { lpServiceName: std::ptr::null_mut(), lpServiceProc: None },
        ];
        let ok = unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) };
        if ok == 0 {
            let e = unsafe { GetLastError() };
            if e == ERROR_FAILED_SERVICE_CONTROLLER_CONNECT {
                eprintln!("`service-run` is started by Windows, not by hand. Use: battery_telemetry start   (or run --console to test in a window)");
            } else {
                eprintln!("StartServiceCtrlDispatcher failed ({e})");
            }
            return 1;
        }
        EXIT_CODE.load(Ordering::SeqCst) as i32
    }

    // ───────────────────────── management (needs Administrator) ─────────────────────────

    struct Handle(SC_HANDLE);
    impl Drop for Handle {
        fn drop(&mut self) {
            unsafe { CloseServiceHandle(self.0) };
        }
    }

    fn err(what: &str) -> String {
        let e = unsafe { GetLastError() };
        if e == ERROR_ACCESS_DENIED {
            format!("{what}: access denied (Windows error 5) — run this command from an Administrator prompt (the menu does this for you)")
        } else {
            format!("{what}: Windows error {e}")
        }
    }

    fn scm(access: u32) -> Result<Handle, String> {
        let h = unsafe { OpenSCManagerW(std::ptr::null(), std::ptr::null(), access) };
        if h.is_null() { Err(err("cannot open the Service Control Manager")) } else { Ok(Handle(h)) }
    }

    fn open(m: &Handle, access: u32) -> Result<Handle, String> {
        let n = w(SERVICE_NAME);
        let h = unsafe { OpenServiceW(m.0, n.as_ptr(), access) };
        if h.is_null() {
            let e = unsafe { GetLastError() };
            if e == ERROR_SERVICE_DOES_NOT_EXIST { Err("not installed".into()) } else { Err(err("cannot open the service")) }
        } else {
            Ok(Handle(h))
        }
    }

    pub fn state() -> State {
        let Ok(m) = scm(SC_MANAGER_CONNECT) else { return State::NotInstalled };
        let Ok(s) = open(&m, SERVICE_QUERY_STATUS) else { return State::NotInstalled };
        let mut st: SERVICE_STATUS = unsafe { std::mem::zeroed() };
        if unsafe { QueryServiceStatus(s.0, &mut st) } == 0 {
            return State::Other(0);
        }
        match st.dwCurrentState {
            SERVICE_RUNNING => State::Running,
            SERVICE_STOPPED => State::Stopped,
            SERVICE_START_PENDING => State::StartPending,
            SERVICE_STOP_PENDING => State::StopPending,
            x => State::Other(x),
        }
    }

    pub fn install(exe: &Path, cfg_path: &Path) -> Result<String, String> {
        let (e, c) = (exe.to_string_lossy().to_string(), cfg_path.to_string_lossy().to_string());
        if e.contains('"') || c.contains('"') {
            return Err("paths must not contain a double quote".into());
        }
        // Quoted binary path (prevents the classic unquoted-service-path hijack).
        let bin = format!("\"{e}\" service-run --config \"{c}\"");
        let m = scm(SC_MANAGER_ALL_ACCESS)?;
        let (name, disp, bin_w) = (w(SERVICE_NAME), w(DISPLAY_NAME), w(&bin));
        let mut created = false;
        let mut h = unsafe {
            CreateServiceW(m.0, name.as_ptr(), disp.as_ptr(), SERVICE_ALL_ACCESS, SERVICE_WIN32_OWN_PROCESS, SERVICE_AUTO_START,
                SERVICE_ERROR_NORMAL, bin_w.as_ptr(), std::ptr::null(), std::ptr::null_mut(), std::ptr::null(), std::ptr::null(), std::ptr::null())
        };
        if h.is_null() {
            if unsafe { GetLastError() } != ERROR_SERVICE_EXISTS {
                return Err(err("CreateService failed"));
            }
            // Re-install: update the existing definition (path, start type) in place.
            let s = open(&m, SERVICE_ALL_ACCESS)?;
            let ok = unsafe { ChangeServiceConfigW(s.0, SERVICE_NO_CHANGE, SERVICE_AUTO_START, SERVICE_NO_CHANGE, bin_w.as_ptr(), std::ptr::null(),
                std::ptr::null_mut(), std::ptr::null(), std::ptr::null(), std::ptr::null(), disp.as_ptr()) };
            if ok == 0 {
                return Err(err("ChangeServiceConfig failed"));
            }
            h = s.0;
            std::mem::forget(s); // re-wrapped below
        } else {
            created = true;
        }
        let svc = Handle(h);
        // Description
        let mut desc = w("Logs battery and Tuya smart-plug telemetry, runs smart charging and keeps always-on plugs on. Starts at boot, before login. Tray applet: battery_tray.exe.");
        let d = SERVICE_DESCRIPTIONW { lpDescription: desc.as_mut_ptr() };
        unsafe { ChangeServiceConfig2W(svc.0, SERVICE_CONFIG_DESCRIPTION, &d as *const _ as *const c_void) };
        // Recovery: restart after 5 s, 15 s, then every 60 s; reset the failure count after 1 day.
        let mut acts = [
            SC_ACTION { Type: SC_ACTION_RESTART, Delay: 5_000 },
            SC_ACTION { Type: SC_ACTION_RESTART, Delay: 15_000 },
            SC_ACTION { Type: SC_ACTION_RESTART, Delay: 60_000 },
        ];
        let fa = SERVICE_FAILURE_ACTIONSW { dwResetPeriod: 86_400, lpRebootMsg: std::ptr::null_mut(), lpCommand: std::ptr::null_mut(), cActions: 3, lpsaActions: acts.as_mut_ptr() };
        let ok1 = unsafe { ChangeServiceConfig2W(svc.0, SERVICE_CONFIG_FAILURE_ACTIONS, &fa as *const _ as *const c_void) };
        // Also treat "stopped with a non-zero exit code" as a failure (our watchdog exits that way).
        let fl = SERVICE_FAILURE_ACTIONS_FLAG { fFailureActionsOnNonCrashFailures: 1 };
        let ok2 = unsafe { ChangeServiceConfig2W(svc.0, SERVICE_CONFIG_FAILURE_ACTIONS_FLAG, &fl as *const _ as *const c_void) };
        let mut msg = format!("Service '{SERVICE_NAME}' {}: automatic start at boot (before login), runs as LocalSystem.", if created { "created" } else { "updated" });
        if ok1 == 0 || ok2 == 0 {
            msg.push_str("\n! could not set the crash-recovery actions — set them in services.msc → Recovery");
        } else {
            msg.push_str("\n• crash recovery: restart after 5 s / 15 s / then every 60 s");
        }
        Ok(msg)
    }

    pub fn uninstall() -> Result<(), String> {
        let m = scm(SC_MANAGER_ALL_ACCESS)?;
        let s = match open(&m, SERVICE_ALL_ACCESS) { Ok(s) => s, Err(e) if e == "not installed" => return Ok(()), Err(e) => return Err(e) };
        let mut st: SERVICE_STATUS = unsafe { std::mem::zeroed() };
        unsafe { ControlService(s.0, SERVICE_CONTROL_STOP, &mut st) };
        if unsafe { DeleteService(s.0) } == 0 {
            return Err(err("DeleteService failed"));
        }
        Ok(())
    }

    pub fn start(timeout: Duration) -> Result<(), String> {
        let m = scm(SC_MANAGER_CONNECT)?;
        let s = open(&m, SERVICE_START | SERVICE_QUERY_STATUS)?;
        if unsafe { StartServiceW(s.0, 0, std::ptr::null()) } == 0 {
            let e = unsafe { GetLastError() };
            if e != ERROR_SERVICE_ALREADY_RUNNING {
                // Error 5 here usually does NOT mean "you are not admin" (CreateService just succeeded): it means the
                // Service Control Manager could not launch the exe as SYSTEM (file permissions on the exe, or an
                // antivirus block).  Say so, and tell the user exactly where to look.
                return Err(format!("{} — the Service Control Manager could not launch {} as SYSTEM. Look at: (1) Event Viewer → Windows Logs → System → source 'Service Control Manager' (event 7000/7009); (2) Windows Security → Virus & threat protection → Protection history (a blocked battery_telemetry.exe); (3) run `icacls \"{}\"` — SYSTEM and Administrators must have (F) or (RX). Then retry with `battery_telemetry start`.",
                    err("StartService failed"), "battery_telemetry.exe", std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_default()));
            }
        }
        wait_state(&s, SERVICE_RUNNING, timeout)
    }

    pub fn stop(timeout: Duration) -> Result<(), String> {
        let m = scm(SC_MANAGER_CONNECT)?;
        let s = open(&m, SERVICE_STOP | SERVICE_QUERY_STATUS)?;
        let mut st: SERVICE_STATUS = unsafe { std::mem::zeroed() };
        if unsafe { ControlService(s.0, SERVICE_CONTROL_STOP, &mut st) } == 0 {
            let e = unsafe { GetLastError() };
            if e == ERROR_SERVICE_NOT_ACTIVE {
                return Ok(());
            }
            return Err(err("stop failed"));
        }
        wait_state(&s, SERVICE_STOPPED, timeout)
    }

    fn wait_state(s: &Handle, want: u32, timeout: Duration) -> Result<(), String> {
        let end = Instant::now() + timeout;
        loop {
            let mut st: SERVICE_STATUS = unsafe { std::mem::zeroed() };
            if unsafe { QueryServiceStatus(s.0, &mut st) } != 0 && st.dwCurrentState == want {
                return Ok(());
            }
            if want == SERVICE_RUNNING && st.dwCurrentState == SERVICE_STOPPED {
                return Err("the service stopped right after starting — see logs\\daemon.log".into());
            }
            if Instant::now() > end {
                return Err(format!("timed out after {} s waiting for the service", timeout.as_secs()));
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    }

    /// Enable/disable automatic start (maintenance mode keeps it disabled so nothing can start it).
    pub fn set_start_enabled(enabled: bool) -> Result<(), String> {
        let m = scm(SC_MANAGER_CONNECT)?;
        let s = open(&m, SERVICE_CHANGE_CONFIG)?;
        let t = if enabled { SERVICE_AUTO_START } else { SERVICE_DISABLED };
        let ok = unsafe { ChangeServiceConfigW(s.0, SERVICE_NO_CHANGE, t, SERVICE_NO_CHANGE, std::ptr::null(), std::ptr::null(), std::ptr::null_mut(),
            std::ptr::null(), std::ptr::null(), std::ptr::null(), std::ptr::null()) };
        if ok == 0 { Err(err("ChangeServiceConfig failed")) } else { Ok(()) }
    }

    #[allow(unused)]
    fn _unused(_: ()) {
        log_error!("");
    }
}

#[cfg(windows)]
pub use imp::*;

#[cfg(not(windows))]
mod stub {
    use super::*;
    use std::time::Duration;
    pub fn state() -> State { State::NotInstalled }
    pub fn install(_: &Path, _: &Path) -> Result<String, String> { Err("the Windows service is Windows-only".into()) }
    pub fn uninstall() -> Result<(), String> { Err("Windows only".into()) }
    pub fn start(_: Duration) -> Result<(), String> { Err("Windows only".into()) }
    pub fn stop(_: Duration) -> Result<(), String> { Err("Windows only".into()) }
    pub fn set_start_enabled(_: bool) -> Result<(), String> { Err("Windows only".into()) }
}
#[cfg(not(windows))]
pub use stub::*;
