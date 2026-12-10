//! Windows glue for FOREGROUND mode (`run`, `run --console`) plus process-level helpers.
//!
//! The production daemon is a Windows service (service.rs) and has no window at all.  This module
//! exists so `battery_telemetry run` still works from a prompt for testing/debugging: it creates one
//! hidden top-level window whose only jobs are
//!   * receiving `WM_POWERBROADCAST` (suspend → charger plug OFF, resume → re-enforce),
//!   * receiving `WM_CLOSE` (graceful stop: `battery_telemetry stop` / Ctrl+C / log-off).
//! The tray icon moved to the separate applet (`tray_main.rs` → battery_tray.exe).

use crate::engine::{self, Event, Shared};
use crate::log_info;
use std::sync::atomic::{AtomicIsize, AtomicU32, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use std::path::PathBuf;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::System::Console::{FreeConsole, SetConsoleCtrlHandler, CTRL_BREAK_EVENT, CTRL_CLOSE_EVENT, CTRL_C_EVENT};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Power::RegisterSuspendResumeNotification;
use windows_sys::Win32::System::Threading::CreateMutexW;
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const CLASS_NAME: &str = "BatteryTelemetryHiddenWindow";
// SECURITY/RACE: "Global\\" makes the guard span ALL Windows sessions (the service lives in session 0,
// a foreground copy in the user's session), so two instances can never fight over the same plug.
const MUTEX_NAME: &str = "Global\\BatteryTelemetry.SingleInstance.v2";
// WM_POWERBROADCAST wParam values
const PBT_APMSUSPEND: usize = 0x0004;
const PBT_APMRESUMESUSPEND: usize = 0x0007;
const PBT_APMRESUMEAUTOMATIC: usize = 0x0012;

struct Ui {
    sh: Arc<Shared>,
    tx: Mutex<Sender<Event>>,
    engine: Mutex<Option<JoinHandle<()>>>,
    last_suspend: Mutex<Option<Instant>>,
    last_resume: Mutex<Option<Instant>>,
}

static UI: OnceLock<Ui> = OnceLock::new();
static HWND_MAIN: AtomicIsize = AtomicIsize::new(0);
static CLOSING: AtomicU32 = AtomicU32::new(0);

fn w(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn hwnd() -> HWND {
    HWND_MAIN.load(Ordering::SeqCst) as HWND
}

// ───────────────────────── process-level helpers ─────────────────────────

/// Detach from the console we were started in (so `run` does not hold a cmd window).
/// Absolute path of %SystemRoot%\System32 (from the OS, not from an environment variable that
/// a user/malware could change).  Used so we never launch `schtasks`/`sc`/`tar` by bare name.
pub fn system_dir() -> PathBuf {
    use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;
    let mut buf = [0u16; 260];
    let n = unsafe { GetSystemDirectoryW(buf.as_mut_ptr(), buf.len() as u32) } as usize;
    if n == 0 || n >= buf.len() {
        PathBuf::from(r"C:\Windows\System32")
    } else {
        PathBuf::from(String::from_utf16_lossy(&buf[..n]))
    }
}

/// SECURITY: restrict DLL search to System32 for everything loaded from now on
/// (defence against DLL planting in the app/current folder).  Best effort.
pub fn harden_process() {
    use windows_sys::Win32::System::LibraryLoader::{SetDefaultDllDirectories, LOAD_LIBRARY_SEARCH_SYSTEM32};
    unsafe {
        SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32);
    }
}

pub fn detach_console() {
    unsafe {
        FreeConsole();
    }
}

/// Returns None if another instance already owns the mutex.
pub fn single_instance_guard() -> Option<HANDLE> {
    unsafe {
        let name = w(MUTEX_NAME);
        let h = CreateMutexW(std::ptr::null(), 0, name.as_ptr());
        if h.is_null() || GetLastError() == ERROR_ALREADY_EXISTS {
            return None;
        }
        Some(h)
    }
}

pub fn find_running_window() -> Option<HWND> {
    unsafe {
        let c = w(CLASS_NAME);
        let h = FindWindowW(c.as_ptr(), std::ptr::null());
        if h.is_null() { None } else { Some(h) }
    }
}

/// Ask a running instance to shut down cleanly (WM_CLOSE → streams fsynced, tray icon removed).
pub fn stop_running(timeout: Duration) -> bool {
    let Some(h) = find_running_window() else { return false };
    unsafe {
        PostMessageW(h, WM_CLOSE, 0, 0);
    }
    let end = Instant::now() + timeout;
    while Instant::now() < end {
        if find_running_window().is_none() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    false
}

pub fn open_path(path: &std::path::Path) {
    unsafe {
        let verb = w("open");
        let p = w(&path.to_string_lossy());
        ShellExecuteW(std::ptr::null_mut(), verb.as_ptr(), p.as_ptr(), std::ptr::null(), std::ptr::null(), SW_SHOWNORMAL as i32);
    }
}

pub fn spawn_detached(exe: &std::path::Path, args: &[&str]) -> std::io::Result<()> {
    use std::os::windows::process::CommandExt;
    std::process::Command::new(exe)
        .args(args)
        .creation_flags(0x0000_0008 | 0x0800_0000) // DETACHED_PROCESS | CREATE_NO_WINDOW
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map(|_| ())
}

pub fn is_running() -> bool {
    find_running_window().is_some()
}

unsafe extern "system" fn console_ctrl(kind: u32) -> BOOL {
    if kind == CTRL_C_EVENT || kind == CTRL_BREAK_EVENT || kind == CTRL_CLOSE_EVENT {
        PostMessageW(hwnd(), WM_CLOSE, 0, 0);
        return 1;
    }
    0
}

fn shutdown_engine(ui: &Ui) {
    if CLOSING.swap(1, Ordering::SeqCst) == 1 {
        return;
    }
    ui.sh.stop.store(true, Ordering::SeqCst);
    let _ = ui.tx.lock().unwrap_or_else(|e| e.into_inner()).send(Event::Quit);
    if let Some(h) = ui.engine.lock().unwrap_or_else(|e| e.into_inner()).take() {
        let _ = h.join();
    }
}

/// FFI boundary guard: unwinding out of a window procedure is undefined behaviour, so any panic
/// inside our handler is caught here, logged, and the message falls back to the default handler.
unsafe extern "system" fn wndproc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match std::panic::catch_unwind(|| wndproc_inner(h, msg, wp, lp)) {
        Ok(r) => r,
        Err(_) => {
            crate::log_error!("[BT-E901] internal error in window handler (msg 0x{msg:X}) — recovered");
            DefWindowProcW(h, msg, wp, lp)
        }
    }
}

unsafe fn wndproc_inner(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let Some(ui) = UI.get() else { return DefWindowProcW(h, msg, wp, lp) };
    match msg {
        WM_POWERBROADCAST => {
            match wp {
                PBT_APMSUSPEND => {
                    // Both the legacy broadcast and RegisterSuspendResumeNotification may deliver this.
                    let mut ls = ui.last_suspend.lock().unwrap_or_else(|e| e.into_inner());
                    if ls.map(|t| t.elapsed() > Duration::from_secs(10)).unwrap_or(true) {
                        *ls = Some(Instant::now());
                        drop(ls);
                        engine::handle_suspend(&ui.sh, Duration::from_millis(3500));
                    }
                }
                PBT_APMRESUMESUSPEND | PBT_APMRESUMEAUTOMATIC => {
                    let mut lr = ui.last_resume.lock().unwrap_or_else(|e| e.into_inner());
                    if lr.map(|t| t.elapsed() > Duration::from_secs(10)).unwrap_or(true) {
                        *lr = Some(Instant::now());
                        let _ = ui.tx.lock().unwrap_or_else(|e| e.into_inner()).send(Event::Resume);
                    }
                }
                _ => {}
            }
            1 // TRUE: allow the power transition
        }
        WM_QUERYENDSESSION => 1,
        WM_ENDSESSION => {
            if wp != 0 {
                shutdown_engine(ui);
            }
            0
        }
        WM_CLOSE => {
            log_info!("Shutdown requested — closing streams");
            shutdown_engine(ui);
            DestroyWindow(h);
            0
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(h, msg, wp, lp),
    }
}

/// Create the hidden window and run the message loop until WM_QUIT.  Returns the exit code.
pub fn run(sh: Arc<Shared>, tx: Sender<Event>, engine_handle: JoinHandle<()>, console_mode: bool) -> i32 {
    unsafe {
        let _ = UI.set(Ui {
            sh,
            tx: Mutex::new(tx),
            engine: Mutex::new(Some(engine_handle)),
            last_suspend: Mutex::new(None),
            last_resume: Mutex::new(None),
        });
        let hinst = GetModuleHandleW(std::ptr::null());
        let class = w(CLASS_NAME);
        let mut wc: WNDCLASSW = std::mem::zeroed();
        wc.lpfnWndProc = Some(wndproc);
        wc.hInstance = hinst;
        wc.lpszClassName = class.as_ptr();
        if RegisterClassW(&wc) == 0 {
            crate::log_warn!("RegisterClassW failed ({})", GetLastError());
            return 3;
        }
        let title = w("Battery Telemetry");
        let h = CreateWindowExW(0, class.as_ptr(), title.as_ptr(), WS_OVERLAPPED, 0, 0, 0, 0,
            std::ptr::null_mut(), std::ptr::null_mut(), hinst, std::ptr::null());
        if h.is_null() {
            crate::log_warn!("CreateWindowExW failed ({})", GetLastError());
            return 3;
        }
        HWND_MAIN.store(h as isize, Ordering::SeqCst);
        // Modern, reliable suspend/resume notifications (Win8+) in addition to the legacy broadcast.
        let _ = RegisterSuspendResumeNotification(h as HANDLE, DEVICE_NOTIFY_WINDOW_HANDLE);
        if console_mode {
            SetConsoleCtrlHandler(Some(console_ctrl), 1);
        }
        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        msg.wParam as i32
    }
}
