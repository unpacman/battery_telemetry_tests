//! Windows shell glue of the tray applet: hidden window, notification-area icon, menu, balloons.
//! All decisions live in `logic` (tray_main.rs, unit-tested); this file only talks to Win32.
//!
//! Threading: one thread, one message loop.  `APP` is locked only for short, non-blocking sections
//! (never across a call that pumps messages such as `TrackPopupMenu`) so re-entrancy cannot deadlock.

use super::logic::{build_view, Notifier, TrayCfg, View};
use super::{icon, status, timeutil};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use windows_sys::core::GUID;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Power::{GetSystemPowerStatus, RegisterPowerSettingNotification, SYSTEM_POWER_STATUS};
use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
use windows_sys::Win32::System::Threading::CreateMutexW;
use windows_sys::Win32::UI::Shell::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const CLASS: &str = "BatteryTelemetryTrayApplet";
const WM_TRAY: u32 = WM_APP + 1;
/// posted by `battery_tray.exe --apply` to the running applet: re-read tray.ini now
const WM_NUDGE: u32 = WM_APP + 2;
const TIMER_SAFETY: usize = 1;
const SAFETY_MS: u32 = 30_000;
const DEBOUNCE_TIMER: usize = 2;
/// 1 s watcher: notices a changed tray.ini (font/colour edits) or a new status.json (hold buttons, service restart)
/// within about a second instead of waiting for the 30 s safety timer.  Cost: two metadata calls per second.
const TIMER_WATCH: usize = 3;
const WATCH_MS: u32 = 1_000;

const ID_DASH: usize = 1;
const ID_LOGS: usize = 2;
const ID_PAUSE30: usize = 10;
const ID_PAUSE60: usize = 11;
const ID_PAUSE240: usize = 12;
const ID_RESUME: usize = 13;
const ID_N_LOW: usize = 20;
const ID_N_ALERTS: usize = 21;
const ID_N_POWER: usize = 22;
const ID_EDIT_INI: usize = 23;
const ID_SETTINGS: usize = 3;
/// manual switch items: ID_HOLD_BASE + (plug-1)*3 + {0 = automatic, 1 = hold ON, 2 = hold OFF}
const ID_HOLD_BASE: usize = 30;
const ID_RESTART: usize = 40;
const ID_MENU_ADMIN: usize = 41;
const ID_EDIT_CONFIG: usize = 42;
const ID_LOGS_ZIP: usize = 43;
const ID_BACKFILL: usize = 44;
const TIMER_BACKFILL: usize = 4;
/// first automatic backfill check 2 minutes after the applet starts, then every 10 minutes
const BACKFILL_FIRST_MS: u32 = 120_000;
const BACKFILL_EVERY_MS: u32 = 600_000;
const ID_EXIT: usize = 99;
const ID_HW_IMPORT: usize = 45;
const ID_DAEMON_LOG: usize = 46;
/// v2.5 battery-health menu: ID_HEALTH_BASE + index into settings::HEALTH_TESTS; ID_HEALTH_PAGE opens the Health page
const ID_HEALTH_BASE: usize = 60;
const ID_HEALTH_PAGE: usize = 69;

// {5d3e9a59-e9D5-4b00-a6bd-ff34ff516548}
const GUID_ACDC: GUID = GUID { data1: 0x5d3e9a59, data2: 0xe9d5, data3: 0x4b00, data4: [0xa6, 0xbd, 0xff, 0x34, 0xff, 0x51, 0x65, 0x48] };
// {a7ad8041-b45a-4cae-87a3-eecbb468a9e1}
const GUID_PCT: GUID = GUID { data1: 0xa7ad8041, data2: 0xb45a, data3: 0x4cae, data4: [0x87, 0xa3, 0xee, 0xcb, 0xb4, 0x68, 0xa9, 0xe1] };
const PBT_POWERSETTINGCHANGE: usize = 0x8013;

struct App {
    /// fingerprints seen by the 1 s watcher: (tray.ini, status.json) modification times
    watch_sig: (Option<std::time::SystemTime>, Option<std::time::SystemTime>),
    cfg: TrayCfg,
    cfg_mtime: Option<std::time::SystemTime>,
    notifier: Notifier,
    view: Option<View>,
    data_dir: PathBuf,
    exe_dir: PathBuf,
    ini_path: PathBuf,
    state_path: PathBuf,
    last_alert: u64,
    icon: isize, // HICON stored as an integer so App is Send
    light_taskbar: bool,
    taskbar_created: u32,
}
static APP: Mutex<Option<App>> = Mutex::new(None);
static HWND_MAIN: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

fn w(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}
fn hwnd() -> HWND {
    HWND_MAIN.load(std::sync::atomic::Ordering::SeqCst) as HWND
}
fn copy_wide<const N: usize>(dst: &mut [u16; N], s: &str) {
    let mut i = 0;
    for u in s.encode_utf16() {
        if i >= N - 1 { break; }
        dst[i] = u;
        i += 1;
    }
    dst[i] = 0;
}
fn now_s() -> u64 {
    timeutil::now_unix() as u64
}

// ───────────────────────── data gathering ─────────────────────────

/// (pct, ac, charging, minutes_left) straight from Windows; pct 255 = unknown.
fn read_power() -> (u8, bool, bool, Option<u32>) {
    unsafe {
        let mut s: SYSTEM_POWER_STATUS = std::mem::zeroed();
        if GetSystemPowerStatus(&mut s) == 0 || s.BatteryFlag == 128 {
            return (255, s.ACLineStatus == 1, false, None);
        }
        let mins = if s.BatteryLifeTime != u32::MAX { Some(s.BatteryLifeTime / 60) } else { None };
        (s.BatteryLifePercent, s.ACLineStatus == 1, s.BatteryFlag & 8 != 0, mins)
    }
}

fn taskbar_is_light() -> bool {
    unsafe {
        let key = w(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
        let val = w("SystemUsesLightTheme");
        let mut data: u32 = 0;
        let mut size: u32 = 4;
        let r = RegGetValueW(HKEY_CURRENT_USER, key.as_ptr(), val.as_ptr(), RRF_RT_REG_DWORD, std::ptr::null_mut(), &mut data as *mut u32 as *mut _, &mut size);
        r == 0 && data == 1
    }
}

fn appdata_dir() -> PathBuf {
    let base = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    base.join("BatteryTelemetry")
}


// ───────────────────────── digit rendering (GDI text with a real font) ─────────────────────────

/// Draw `text` with an installed font into a size×size ARGB buffer (straight alpha, colour `rgb`).
///
/// SUPER-SAMPLED, FONT-AGNOSTIC: GDI hinting at 16 px makes thin fonts wobble and every font has different
/// metrics, so the text is drawn 8× larger into a scratch bitmap, the *ink* bounding box is measured, and
/// that box is area-averaged down to fill the icon (full height, condensed up to 28 % when two or three
/// digits need it, never stretched wider than natural).  Result: any installed font fills the icon the same way,
/// edges are smooth grey-scale (no ClearType colour fringes) and the digits are as large as possible.
/// Returns None on any GDI failure (caller falls back to the built-in bitmap font).
fn render_font(text: &str, rgb: u32, size: usize, face: &str, bold: bool) -> Option<Vec<u32>> {
    const SS: usize = 8; // super-sampling factor
    const MIN_CONDENSE: f32 = 0.72; // narrowest allowed digit width relative to natural
    unsafe {
        let dc = CreateCompatibleDC(std::ptr::null_mut());
        if dc.is_null() { return None; }
        // scratch bitmap: wide enough for 3 digits of any font, tall enough for the full em box
        let (bw, bh) = (size * SS * 3, size * SS * 2);
        let mut bmi: BITMAPINFO = std::mem::zeroed();
        bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        bmi.bmiHeader.biWidth = bw as i32;
        bmi.bmiHeader.biHeight = -(bh as i32); // top-down
        bmi.bmiHeader.biPlanes = 1;
        bmi.bmiHeader.biBitCount = 32;
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let bmp = CreateDIBSection(dc, &bmi, DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0);
        if bmp.is_null() || bits.is_null() { DeleteDC(dc); return None; }
        let old_bmp = SelectObject(dc, bmp as _);
        let px = std::slice::from_raw_parts_mut(bits as *mut u32, bw * bh);
        px.fill(0);

        let face_w = w(face);
        let em = (bh as f32 * 0.55) as i32;
        let font = CreateFontW(-em, 0, 0, 0, if bold { FW_BOLD as i32 } else { FW_NORMAL as i32 }, 0, 0, 0,
            DEFAULT_CHARSET as u32, OUT_TT_PRECIS as u32, CLIP_DEFAULT_PRECIS as u32, ANTIALIASED_QUALITY as u32, (DEFAULT_PITCH | FF_DONTCARE) as u32, face_w.as_ptr());
        let mut out = None;
        if !font.is_null() {
            let old_font = SelectObject(dc, font as _);
            SetBkMode(dc, TRANSPARENT as i32);
            SetTextColor(dc, 0x00FF_FFFF);
            let wide: Vec<u16> = text.encode_utf16().collect();
            let pad = (bh / 8) as i32;
            TextOutW(dc, pad, pad, wide.as_ptr(), wide.len() as i32);
            // coverage = green channel (grey-scale anti-aliasing: R=G=B)
            let cov = |x: usize, y: usize| ((px[y * bw + x] >> 8) & 0xFF) as f32 / 255.0;
            let (mut x0, mut y0, mut x1, mut y1) = (bw, bh, 0usize, 0usize);
            for y in 0..bh { for x in 0..bw {
                if (px[y * bw + x] >> 8) & 0xFF > 12 { x0 = x0.min(x); y0 = y0.min(y); x1 = x1.max(x); y1 = y1.max(y); }
            } }
            if x1 > x0 && y1 > y0 {
                let (iw, ih) = ((x1 - x0 + 1) as f32, (y1 - y0 + 1) as f32);
                // target box inside the icon
                let th0 = (size as f32 - 2.0).max(6.0);
                let tw_nat = th0 * iw / ih;
                let (tw, th) = if tw_nat <= size as f32 { (tw_nat, th0) } else {
                    let s = size as f32 / tw_nat;
                    if s >= MIN_CONDENSE { (size as f32, th0) } else { (size as f32, (th0 * s / MIN_CONDENSE).max(6.0)) }
                };
                let (ox, oy) = ((size as f32 - tw) / 2.0, (size as f32 - th) / 2.0);
                let (kx, ky) = (iw / tw, ih / th); // source pixels per destination pixel
                let (r, g, b) = ((rgb >> 16) & 0xFF, (rgb >> 8) & 0xFF, rgb & 0xFF);
                let mut v = vec![0u32; size * size];
                for dy in 0..size { for dx in 0..size {
                    // part of this destination pixel that lies inside the glyph box
                    let (ax0, ax1) = ((dx as f32).max(ox), ((dx + 1) as f32).min(ox + tw));
                    let (ay0, ay1) = ((dy as f32).max(oy), ((dy + 1) as f32).min(oy + th));
                    if ax1 <= ax0 || ay1 <= ay0 { continue; }
                    let (sx0, sx1) = (x0 as f32 + (ax0 - ox) * kx, x0 as f32 + (ax1 - ox) * kx);
                    let (sy0, sy1) = (y0 as f32 + (ay0 - oy) * ky, y0 as f32 + (ay1 - oy) * ky);
                    let (mut sum, mut area) = (0.0f32, 0.0f32);
                    let (ix0, ix1, iy0, iy1) = (sx0.floor() as usize, (sx1.ceil() as usize).min(bw), sy0.floor() as usize, (sy1.ceil() as usize).min(bh));
                    for sy in iy0..iy1 { for sx in ix0..ix1 {
                        let wx = ((sx + 1) as f32).min(sx1) - (sx as f32).max(sx0);
                        let wy = ((sy + 1) as f32).min(sy1) - (sy as f32).max(sy0);
                        if wx > 0.0 && wy > 0.0 { sum += cov(sx, sy) * wx * wy; area += wx * wy; }
                    } }
                    if area <= 0.0 { continue; }
                    let c = (sum / area) * (ax1 - ax0) * (ay1 - ay0); // × share of the pixel covered by the box
                    let a = (c.clamp(0.0, 1.0).powf(0.7) * 255.0).round() as u32; // slight boost keeps thin strokes visible
                    v[dy * size + dx] = (a << 24) | (r << 16) | (g << 8) | b;
                } }
                out = Some(v);
            }
            SelectObject(dc, old_font);
            DeleteObject(font as _);
        }
        SelectObject(dc, old_bmp);
        DeleteObject(bmp as _);
        DeleteDC(dc);
        out
    }
}

fn render_icon_pixels(label: &str, rgb: u32, size: usize, face: &str, bold: bool) -> Vec<u32> {
    render_font(label, rgb, size, face, bold).unwrap_or_else(|| icon::render(label, rgb, size))
}

// ───────────────────────── icon / tray ─────────────────────────

fn make_icon(label: &str, rgb: u32, face: &str, bold: bool) -> HICON {
    unsafe {
        let size = (GetSystemMetrics(SM_CXSMICON).clamp(16, 64)) as usize;
        let px = render_icon_pixels(label, rgb, size, face, bold);
        let bytes = icon::to_bgra_bytes(&px);
        let mut bmi: BITMAPINFO = std::mem::zeroed();
        bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        bmi.bmiHeader.biWidth = size as i32;
        bmi.bmiHeader.biHeight = -(size as i32); // top-down
        bmi.bmiHeader.biPlanes = 1;
        bmi.bmiHeader.biBitCount = 32;
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let color = CreateDIBSection(std::ptr::null_mut(), &bmi, DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0);
        if color.is_null() || bits.is_null() { return std::ptr::null_mut(); }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), bits as *mut u8, bytes.len());
        let stride = ((size + 15) / 16) * 2;
        let zeros = vec![0u8; stride * size];
        let mask = CreateBitmap(size as i32, size as i32, 1, 1, zeros.as_ptr() as *const _);
        let ii = ICONINFO { fIcon: 1, xHotspot: 0, yHotspot: 0, hbmMask: mask, hbmColor: color };
        let h = CreateIconIndirect(&ii);
        DeleteObject(color as _);
        DeleteObject(mask as _);
        h
    }
}

fn nid(extra_flags: u32) -> NOTIFYICONDATAW {
    let mut n: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
    n.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    n.hWnd = hwnd();
    n.uID = 1;
    n.uFlags = extra_flags;
    n
}

fn tray_set(add: bool, icon_h: HICON, tip: &str) {
    let mut n = nid(NIF_ICON | NIF_TIP | NIF_MESSAGE);
    n.uCallbackMessage = WM_TRAY;
    n.hIcon = icon_h;
    copy_wide(&mut n.szTip, tip);
    unsafe { Shell_NotifyIconW(if add { NIM_ADD } else { NIM_MODIFY }, &n) };
}

fn balloon(title: &str, text: &str, urgent: bool) {
    let mut n = nid(NIF_INFO);
    copy_wide(&mut n.szInfoTitle, title);
    copy_wide(&mut n.szInfo, text);
    n.dwInfoFlags = if urgent { NIIF_WARNING } else { NIIF_INFO } | NIIF_RESPECT_QUIET_TIME;
    unsafe { Shell_NotifyIconW(NIM_MODIFY, &n) };
}

// ───────────────────────── refresh ─────────────────────────

/// Re-read everything, redraw only what changed, raise notifications.  Never blocks.
fn refresh(force_add: bool) {
    let Ok(mut g) = APP.try_lock() else { return };
    let Some(app) = g.as_mut() else { return };

    // settings file (cheap mtime check)
    let mt = std::fs::metadata(&app.ini_path).and_then(|m| m.modified()).ok();
    if mt != app.cfg_mtime {
        app.cfg_mtime = mt;
        if let Ok(t) = std::fs::read_to_string(&app.ini_path) { app.cfg = TrayCfg::parse(&t); }
        super::apply::publish_live(&app.data_dir, &app.cfg, now_s()); // dashboard Settings tab shows the live values
    }
    let (pct, ac, charging, mins) = read_power();
    let st = status::read(&app.data_dir);
    let now = now_s();
    let mut cfg = app.cfg.clone();
    if app.light_taskbar && cfg.discharging_rgb == 0xFFFFFF { cfg.discharging_rgb = 0x111111; } // readable on a light taskbar
    let v = build_view(&cfg, pct, ac, charging, mins, st.as_ref(), now);

    let notices = app.notifier.step(&cfg, pct, ac);
    let changed = app.view.as_ref() != Some(&v);
    if changed || force_add {
        let old = app.icon as HICON;
        let new_icon = make_icon(&v.label, v.rgb, &v.font, v.font_bold);
        if !new_icon.is_null() {
            tray_set(force_add || old.is_null(), new_icon, &v.tooltip);
            app.icon = new_icon as isize;
            if !old.is_null() { unsafe { DestroyIcon(old) }; }
        }
        app.view = Some(v);
    }
    for n in notices { balloon(&n.title, &n.text, n.urgent); }

    // daemon alerts
    if cfg.notify_alerts {
        let new: Vec<_> = status::alerts_since(&app.data_dir, app.last_alert).into_iter().filter(|a| now.saturating_sub(a.ts) < 24 * 3600).take(3).collect();
        for a in &new {
            balloon(&a.title, &a.msg, a.sev != "info");
        }
        if let Some(last) = new.last() {
            app.last_alert = last.id;
            let _ = std::fs::write(&app.state_path, last.id.to_string());
        }
    }
}

// ───────────────────────── actions ─────────────────────────

fn open(path: &Path) {
    unsafe {
        let verb = w("open");
        let p = w(&path.to_string_lossy());
        ShellExecuteW(std::ptr::null_mut(), verb.as_ptr(), p.as_ptr(), std::ptr::null(), std::ptr::null(), SW_SHOWNORMAL as i32);
    }
}

/// Runs `battery_telemetry.exe <args>` (same folder as this applet) with no window.
/// MANUAL history fetch: a visible console so the Tuya credentials can be typed (hidden input) when no credentials file
/// has been saved yet; it stays open until Enter so the result can be read.
fn backfill_now(exe_dir: &Path) {
    use std::os::windows::process::CommandExt;
    let exe = exe_dir.join("battery_telemetry.exe");
    let _ = std::process::Command::new(exe).args(["backfill", "run", "--interactive", "--force", "--pause"]).creation_flags(0x0000_0010).spawn(); // CREATE_NEW_CONSOLE
}

fn daemon_cmd(exe_dir: &Path, args: &[&str]) {
    use std::os::windows::process::CommandExt;
    let exe = exe_dir.join("battery_telemetry.exe");
    let _ = std::process::Command::new(exe).args(args).creation_flags(0x0800_0000)
        .stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn();
}

/// RESTART THE MONITORING SERVICE.  Runs on its own thread (stop+start can take ~30 s).
/// 1) `battery_telemetry restart` as the current user — works when `install` granted the logged-in
///    user start/stop rights on the service; 2) otherwise the same command through a UAC prompt.
fn restart_service(exe_dir: PathBuf) {
    std::thread::spawn(move || {
        use std::os::windows::process::CommandExt;
        let exe = exe_dir.join("battery_telemetry.exe");
        let direct = std::process::Command::new(&exe).arg("restart").creation_flags(0x0800_0000)
            .stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null())
            .status().map(|s| s.success()).unwrap_or(false);
        if direct { return; }
        unsafe {
            let (verb, file, args, dir) = (w("runas"), w(&exe.to_string_lossy()), w("restart"), w(&exe_dir.to_string_lossy()));
            let r = ShellExecuteW(std::ptr::null_mut(), verb.as_ptr(), file.as_ptr(), args.as_ptr(), dir.as_ptr(), SW_HIDE as i32) as usize;
            if r <= 32 {
                let (t, m) = (w("Battery Telemetry"), w("The service could not be restarted (the administrator prompt was declined or failed).\n\nOpen a Command Prompt as Administrator in the program folder and run:  battery_telemetry restart"));
                MessageBoxW(std::ptr::null_mut(), m.as_ptr(), t.as_ptr(), MB_OK | MB_ICONWARNING);
            }
        }
    });
}

/// Opens the control menu (BatteryTelemetry_Menu.bat) elevated: Windows shows the UAC prompt.  Nothing is bypassed.
fn open_menu_admin(exe_dir: &Path) {
    let bat = exe_dir.join("BatteryTelemetry_Menu.bat");
    unsafe {
        if !bat.exists() {
            MessageBoxW(std::ptr::null_mut(), w(&format!("BatteryTelemetry_Menu.bat was not found in\n{}", exe_dir.display())).as_ptr(), w("Battery Telemetry").as_ptr(), MB_OK | MB_ICONWARNING);
            return;
        }
        let (verb, file, dir) = (w("runas"), w(&bat.to_string_lossy()), w(&exe_dir.to_string_lossy()));
        let r = ShellExecuteW(std::ptr::null_mut(), verb.as_ptr(), file.as_ptr(), std::ptr::null(), dir.as_ptr(), SW_SHOWNORMAL as i32) as usize;
        if r <= 32 && r != 5 { // 5 = access denied = UAC prompt declined: not an error worth a message box
            MessageBoxW(std::ptr::null_mut(), w("The control menu could not be started.").as_ptr(), w("Battery Telemetry").as_ptr(), MB_OK | MB_ICONWARNING);
        }
    }
}

/// Opens config.ini (next to the program) in Notepad.  The daemon notices the saved file within ~1 s.
/// v2.6.1: open one of the named places (dashboard "Open" / "Show in folder" buttons, tray Tools).  Folders open in
/// Explorer; files open with their usual program, or with `select` Explorer opens the folder with the file selected.
/// Paths that depend on config.ini come from `battery_telemetry.exe paths --get …` (same rules as the service).
fn open_target(exe_dir: &Path, data_dir: &Path, name: &str, select: bool) {
    use std::os::windows::process::CommandExt;
    let get = |what: &str| -> Option<PathBuf> {
        let o = std::process::Command::new(exe_dir.join("battery_telemetry.exe")).args(["paths", "--get", what]).creation_flags(0x0800_0000)
            .stdin(std::process::Stdio::null()).output().ok()?;
        let s = String::from_utf8_lossy(&o.stdout).trim().to_string();
        (o.status.success() && !s.is_empty()).then(|| PathBuf::from(s))
    };
    let p: Option<PathBuf> = match name {
        "logs" => Some(data_dir.to_path_buf()),
        "daemon_log" => Some(data_dir.join("daemon.log")),
        "alert_log" => Some(data_dir.join("ALERT.txt")),
        "config" => { if !select { edit_config(exe_dir); return; } Some(exe_dir.join("config.ini")) }
        "program" => Some(exe_dir.to_path_buf()),
        "exports" => get("export"),
        "archives" => get("archive"),
        "ohm" => get("ohm"),
        "view" => get("export").map(|e| e.join("view")),
        "dashboard" => get("export").map(|e| e.join("dashboard.html")),
        "backups" => Some(PathBuf::from(std::env::var("ProgramData").unwrap_or_else(|_| r"C:\ProgramData".into())).join("BatteryTelemetry").join("backups")),
        _ => None,
    };
    let Some(p) = p else { return };
    if select && p.is_file() {
        let _ = std::process::Command::new("explorer.exe").raw_arg(format!("/select,\"{}\"", p.display())).spawn();
    } else if p.exists() {
        open(&p);
    } else if let Some(parent) = p.parent().filter(|d| d.exists()) {
        open(parent);
    }
}

fn edit_config(exe_dir: &Path) {
    let ini = exe_dir.join("config.ini");
    unsafe {
        // config.ini under C:\Program Files is writable by administrators only: Notepad opened normally could show the
        // file but fail to save it ("Access denied").  Ask for elevation exactly when the file is not writable.
        let writable = std::fs::OpenOptions::new().append(true).open(&ini).is_ok();
        let (verb, file, args) = (w(if writable { "open" } else { "runas" }), w("notepad.exe"), w(&format!("\"{}\"", ini.display())));
        ShellExecuteW(std::ptr::null_mut(), verb.as_ptr(), file.as_ptr(), args.as_ptr(), std::ptr::null(), SW_SHOWNORMAL as i32);
    }
}

/// Dark or light context menus to match the dashboard ([VISUALIZER] theme = auto | dark | light).  Uses uxtheme's
/// SetPreferredAppMode / FlushMenuThemes (ordinals 135 / 136, Windows 10 1903+); silently does nothing elsewhere.
fn apply_menu_theme(exe_dir: &Path) {
    let text = std::fs::read_to_string(exe_dir.join("config.ini")).unwrap_or_default();
    let mut sec = String::new();
    let mut theme = "auto".to_string();
    for l in text.lines() {
        let l = l.trim();
        if l.starts_with('[') { sec = l.trim_matches(|c| c == '[' || c == ']').to_ascii_uppercase(); continue; }
        if sec == "VISUALIZER" { if let Some((k, v)) = l.split_once('=') { if k.trim().eq_ignore_ascii_case("theme") { theme = v.trim().to_ascii_lowercase(); } } }
    }
    let mode: i32 = match theme.as_str() { "dark" => 2, "light" => 3, _ => 1 };
    unsafe {
        let lib = windows_sys::Win32::System::LibraryLoader::LoadLibraryW(w("uxtheme.dll").as_ptr());
        if lib.is_null() { return; }
        let set = windows_sys::Win32::System::LibraryLoader::GetProcAddress(lib, 135usize as *const u8);
        let flush = windows_sys::Win32::System::LibraryLoader::GetProcAddress(lib, 136usize as *const u8);
        if let (Some(set), Some(flush)) = (set, flush) {
            let set: unsafe extern "system" fn(i32) -> i32 = std::mem::transmute(set);
            let flush: unsafe extern "system" fn() = std::mem::transmute(flush);
            set(mode);
            flush();
        }
    }
}

fn save_cfg(app: &App) {
    let _ = std::fs::create_dir_all(appdata_dir());
    let _ = std::fs::write(&app.ini_path, app.cfg.to_text());
}

fn show_menu() {
    // snapshot state, then release the lock before the modal menu loop
    let (cfg, view, exe_dir, data_dir, ini) = {
        let g = APP.lock().unwrap_or_else(|e| e.into_inner());
        let Some(a) = g.as_ref() else { return };
        (a.cfg.clone(), a.view.clone().unwrap_or_default(), a.exe_dir.clone(), a.data_dir.clone(), a.ini_path.clone())
    };
    // v2.6: the menu follows the dashboard's theme setting ([VISUALIZER] theme in config.ini; auto = Windows)
    apply_menu_theme(&exe_dir);
    unsafe {
        let m = CreatePopupMenu();
        let add = |h: HMENU, flags: u32, id: usize, text: &str| { let t = w(text); AppendMenuW(h, flags, id, t.as_ptr()); };
        let sep = |h: HMENU| { AppendMenuW(h, MF_SEPARATOR, 0, std::ptr::null()); };
        let sub = |parent: HMENU, child: HMENU, text: &str| { let t = w(text); AppendMenuW(parent, MF_POPUP, child as usize, t.as_ptr()); };
        let radio = |b: bool| if b { MF_STRING | MF_CHECKED } else { MF_STRING };
        // live readings — clicking one opens the dashboard
        let live = status::read(&data_dir);
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        for line in super::logic::menu_lines(live.as_ref(), now, view.pct, view.ac, view.charging, view.minutes) { add(m, MF_STRING, ID_DASH, &line); }
        sep(m);
        add(m, MF_STRING | MF_DEFAULT, ID_DASH, "Open dashboard");
        // one submenu per plug: the same three choices as the dashboard (shared control.json)
        let plugs: Vec<(u8, String, Option<bool>, bool, String)> = match &live {
            Some(s) if !s.plugs.is_empty() => s.plugs.iter().map(|p| (p.index, p.name.clone(), p.hold, p.keep_on, p.always_on.clone())).collect(),
            _ => vec![(1, "Plug 1".into(), None, false, String::new()), (2, "Plug 2".into(), None, true, String::new())],
        };
        for (idx, name, hold, keep_on, ao) in plugs.iter().filter(|p| (1..=2).contains(&p.0)) {
            let sm = CreatePopupMenu();
            let base = ID_HOLD_BASE + (*idx as usize - 1) * 3;
            add(sm, radio(hold.is_none()), base, "Automatic");
            add(sm, radio(*hold == Some(true)), base + 1, "Hold ON");
            add(sm, radio(*hold == Some(false)), base + 2, "Hold OFF");
            if *keep_on {
                sep(sm);
                let pm = CreatePopupMenu();
                add(pm, MF_STRING, ID_PAUSE30, "30 minutes");
                add(pm, MF_STRING, ID_PAUSE60, "1 hour");
                add(pm, MF_STRING, ID_PAUSE240, "4 hours");
                add(pm, MF_STRING, ID_RESUME, "Resume now");
                sub(sm, pm, "Pause protection");
            }
            let state = match hold { Some(true) => "held ON", Some(false) => "held OFF", None => "auto" };
            let prot = if *keep_on { match ao.as_str() { "on" => " · protected", "restoring" | "unreachable" => " · ⚠", "paused" => " · paused", _ => "" } } else { "" };
            sub(m, sm, &format!("{name} ({state}{prot})"));
        }
        let hm = CreatePopupMenu();
        add(hm, MF_STRING, ID_HEALTH_PAGE, "Open health page");
        sep(hm);
        add(hm, MF_STRING, ID_HEALTH_BASE, "Quick check");
        add(hm, MF_STRING, ID_HEALTH_BASE + 1, "Import Windows battery report");
        add(hm, MF_STRING, ID_HEALTH_BASE + 2, "Capacity check (next discharge)");
        add(hm, MF_STRING, ID_HEALTH_BASE + 3, "Resistance check (10 min)");
        add(hm, MF_STRING, ID_HEALTH_BASE + 4, "Cancel checks");
        sub(m, hm, "Battery health");
        let tm = CreatePopupMenu();
        add(tm, MF_STRING, ID_SETTINGS, "Settings");
        add(tm, MF_STRING, ID_LOGS, "Open data folder");
        add(tm, MF_STRING, ID_DAEMON_LOG, "Open daemon.log (service log)");
        add(tm, MF_STRING, ID_EDIT_CONFIG, "Edit config.ini");
        add(tm, MF_STRING, ID_MENU_ADMIN, "Control menu (administrator)…");
        sep(tm);
        add(tm, MF_STRING, ID_BACKFILL, "Fetch missing plug history");
        add(tm, MF_STRING, ID_HW_IMPORT, "Import laptop telemetry history");
        add(tm, MF_STRING, ID_LOGS_ZIP, "Create logs ZIP");
        add(tm, MF_STRING, ID_RESTART, "Restart monitoring service");
        sub(m, tm, "Tools");
        let nm = CreatePopupMenu();
        add(nm, radio(!cfg.notify_low.is_empty()), ID_N_LOW, "Low battery");
        add(nm, radio(cfg.notify_alerts), ID_N_ALERTS, "Service alerts");
        add(nm, radio(cfg.notify_power_change), ID_N_POWER, "Charger plugged / unplugged");
        sep(nm);
        add(nm, MF_STRING, ID_EDIT_INI, "Edit levels…");
        sub(m, nm, "Notifications");
        sep(m);
        add(m, MF_STRING, ID_EXIT, "Exit");

        let mut pt = POINT { x: 0, y: 0 };
        GetCursorPos(&mut pt);
        SetForegroundWindow(hwnd()); // required or the menu will not dismiss on outside click
        let cmd = TrackPopupMenu(m, TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN, pt.x, pt.y, 0, hwnd(), std::ptr::null()) as usize;
        PostMessageW(hwnd(), WM_NULL, 0, 0);
        DestroyMenu(m);

        match cmd {
            ID_DASH => daemon_cmd(&exe_dir, &["dashboard"]),
            ID_SETTINGS => daemon_cmd(&exe_dir, &["dashboard", "--tab", "settings"]),
            ID_RESTART => restart_service(exe_dir.clone()),
            ID_MENU_ADMIN => open_menu_admin(&exe_dir),
            ID_EDIT_CONFIG => edit_config(&exe_dir),
            ID_LOGS_ZIP => daemon_cmd(&exe_dir, &["logs-zip", "--reveal"]),
            ID_BACKFILL => backfill_now(&exe_dir),
            ID_HW_IMPORT => {
                let _ = std::fs::write(data_dir.join("control").join("hw_job.req"), "import");
                balloon("Laptop telemetry", "History import requested. Progress shows on the dashboard (Data & archives).", false);
            }
            ID_HEALTH_PAGE => daemon_cmd(&exe_dir, &["dashboard", "--tab", "health"]),
            c if (ID_HEALTH_BASE..ID_HEALTH_BASE + super::settings::HEALTH_TESTS.len()).contains(&c) => {
                let name = super::settings::HEALTH_TESTS[c - ID_HEALTH_BASE];
                let _ = std::fs::write(data_dir.join("control").join("health_test.req"), name);
                balloon("Battery health", &format!("'{name}' requested. Results appear on the dashboard's Health page."), false);
            }
            c if (ID_HOLD_BASE..ID_HOLD_BASE + 6).contains(&c) => {
                let (plug, mode) = ((c - ID_HOLD_BASE) / 3 + 1, (c - ID_HOLD_BASE) % 3);
                let plug = plug.to_string();
                daemon_cmd(&exe_dir, &["plug-hold", &plug, ["auto", "on", "off"][mode]]);
            }
            ID_LOGS => open(&data_dir),
            ID_DAEMON_LOG => open_target(&exe_dir, &data_dir, "daemon_log", false),
            ID_PAUSE30 => daemon_cmd(&exe_dir, &["keepon", "pause", "30"]),
            ID_PAUSE60 => daemon_cmd(&exe_dir, &["keepon", "pause", "60"]),
            ID_PAUSE240 => daemon_cmd(&exe_dir, &["keepon", "pause", "240"]),
            ID_RESUME => daemon_cmd(&exe_dir, &["keepon", "resume"]),
            ID_N_LOW | ID_N_ALERTS | ID_N_POWER => {
                let mut g = APP.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(a) = g.as_mut() {
                    match cmd {
                        ID_N_LOW => a.cfg.notify_low = if a.cfg.notify_low.is_empty() { vec![20, 10, 5] } else { vec![] },
                        ID_N_ALERTS => a.cfg.notify_alerts = !a.cfg.notify_alerts,
                        _ => a.cfg.notify_power_change = !a.cfg.notify_power_change,
                    }
                    save_cfg(a);
                    a.cfg_mtime = std::fs::metadata(&a.ini_path).and_then(|m| m.modified()).ok();
                }
            }
            ID_EDIT_INI => {
                {
                    let g = APP.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(a) = g.as_ref() { if !a.ini_path.exists() { save_cfg(a); } }
                }
                open(&ini);
            }
            ID_EXIT => { DestroyWindow(hwnd()); }
            _ => {}
        }
    }
}

// ───────────────────────── window procedure ─────────────────────────

unsafe extern "system" fn wndproc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // A panic must never unwind through the Win32 boundary.
    let r = std::panic::catch_unwind(|| match msg {
        WM_TRAY => {
            match (lp as u32) & 0xFFFF {
                WM_RBUTTONUP | WM_CONTEXTMENU => show_menu(),
                WM_LBUTTONDBLCLK => {
                    let dir = APP.lock().ok().and_then(|g| g.as_ref().map(|a| a.exe_dir.clone()));
                    if let Some(d) = dir { daemon_cmd(&d, &["dashboard"]); }
                }
                _ => {}
            }
            Some(0)
        }
        WM_NUDGE => { refresh(false); Some(0) }
        WM_POWERBROADCAST => {
            // battery %/AC change events arrive in bursts: coalesce with a short one-shot timer
            let _ = wp; // PBT_POWERSETTINGCHANGE / PBT_APMPOWERSTATUSCHANGE / resume — all mean "re-read"
            SetTimer(h, DEBOUNCE_TIMER, 400, None);
            Some(1)
        }
        WM_TIMER => {
            if wp == DEBOUNCE_TIMER { KillTimer(h, DEBOUNCE_TIMER); }
            if wp == TIMER_BACKFILL {
                // AUTOMATIC backfill: the command exits at once when there is nothing to fetch or a recent attempt failed
                SetTimer(h, TIMER_BACKFILL, BACKFILL_EVERY_MS, None);
                let dir = APP.lock().ok().and_then(|g| g.as_ref().map(|a| a.exe_dir.clone()));
                if let Some(d) = dir { daemon_cmd(&d, &["backfill", "run", "--quiet"]); }
                return Some(0);
            }
            if wp == TIMER_WATCH {
                // cheap: only refresh when one of the two files really changed
                let changed = match APP.try_lock() {
                    Ok(mut g) => g.as_mut().map_or(false, |a| {
                        let sig = (
                            std::fs::metadata(&a.ini_path).and_then(|m| m.modified()).ok(),
                            std::fs::metadata(status::status_path(&a.data_dir)).and_then(|m| m.modified()).ok(),
                        );
                        let c = sig != a.watch_sig;
                        a.watch_sig = sig;
                        c
                    }),
                    Err(_) => false,
                };
                if changed { refresh(false); }
                return Some(0);
            }
            refresh(false);
            Some(0)
        }
        WM_SETTINGCHANGE => {
            let light = taskbar_is_light();
            if let Ok(mut g) = APP.try_lock() { if let Some(a) = g.as_mut() { if a.light_taskbar != light { a.light_taskbar = light; a.view = None; } } }
            SetTimer(h, DEBOUNCE_TIMER, 400, None);
            Some(0)
        }
        WM_DESTROY => {
            let n = nid(0);
            Shell_NotifyIconW(NIM_DELETE, &n);
            PostQuitMessage(0);
            Some(0)
        }
        _ => {
            let tbc = APP.try_lock().ok().and_then(|g| g.as_ref().map(|a| a.taskbar_created)).unwrap_or(0);
            if tbc != 0 && msg == tbc { refresh(true); Some(0) } else { None }
        }
    });
    match r {
        Ok(Some(v)) => v,
        _ => DefWindowProcW(h, msg, wp, lp),
    }
}

/// `battery_tray.exe --png <pct> <out.png> [--charging] [--size N] [--font NAME] [--regular]` — render the icon
/// exactly as the taskbar will, without starting the applet (used to preview fonts).
fn preview(args: &[String]) -> bool {
    let Some(i) = args.iter().position(|a| a == "--png") else { return false };
    let pct: u8 = args.get(i + 1).and_then(|v| v.parse().ok()).unwrap_or(50);
    let Some(out) = args.get(i + 2) else { return true };
    let cfg = TrayCfg::default();
    let size: usize = args.iter().position(|a| a == "--size").and_then(|j| args.get(j + 1)).and_then(|v| v.parse().ok()).unwrap_or(32).clamp(16, 128);
    let font = args.iter().position(|a| a == "--font").and_then(|j| args.get(j + 1)).cloned().unwrap_or(cfg.font.clone());
    let rgb = icon::pick_color(pct, args.iter().any(|a| a == "--charging"), cfg.low_threshold, cfg.charging_rgb, cfg.discharging_rgb, cfg.low_rgb);
    let px = render_icon_pixels(&icon::label(pct), rgb, size, &font, !args.iter().any(|a| a == "--regular"));
    let _ = icon::write_png(Path::new(out), &px, size, size, (256 / size).max(1), 0x202020);
    true
}

/// `battery_tray.exe --apply "<batterytelemetry:// link>" [--data <log dir>]` - the handler Windows runs when the
/// dashboard's Settings tab presses Apply.  Silent on success (the page shows the confirmation); a message box on error.
fn apply_link(args: &[String]) -> bool {
    let Some(i) = args.iter().position(|a| a == "--apply") else { return false };
    let url = args.get(i + 1).cloned().unwrap_or_default();
    let exe_dir = std::env::current_exe().ok().and_then(|p| p.parent().map(|p| p.to_path_buf())).unwrap_or_default();
    let data_dir = args.iter().position(|a| a == "--data").and_then(|j| args.get(j + 1)).map(PathBuf::from).unwrap_or_else(|| exe_dir.join("logs"));
    // v2.4: every dashboard link leaves a one-line record (token masked) - before, a refused link was only a dialog
    let note = |what: &str| {
        let (head, q) = url.split_once('?').unwrap_or((url.as_str(), ""));
        let masked = format!("{head}?{}", q.split('&').map(|p| if p.starts_with("n=") { "n=****" } else { p }).collect::<Vec<_>>().join("&"));
        let _ = std::fs::write(data_dir.join("control").join("apply_last.txt"), format!("{} {what}\r\n{}\r\n", now_s(), masked.chars().take(300).collect::<String>()));
    };
    // v2.6: the dashboard asks for full-resolution months of its own session (see export::view_*)
    if let Some(r) = super::settings::parse_view(&url) {
        note(&match &r { Ok((_, k, m)) => format!("view: {k} {}", m.join(",")), Err(e) => format!("view REFUSED: {e}") });
        if let Ok((sid, kind, months)) = r {
            use std::os::windows::process::CommandExt;
            let _ = std::process::Command::new(exe_dir.join("battery_telemetry.exe")).args(["view", "--sid", &sid, "--kind", &kind, "--months", &months.join(",")]).creation_flags(0x0800_0000).spawn();
        }
        return true;
    }
    if let Some(r) = super::apply::handle_action(&url, &data_dir) {
        note(&match &r { Ok(a) => format!("action ok: {a:?}"), Err(e) => format!("action REFUSED: {e}") });
        match r {
            Ok(super::settings::Action::Menu) => open_menu_admin(&exe_dir),
            Ok(super::settings::Action::EditConfig) => edit_config(&exe_dir),
            Ok(super::settings::Action::OpenLogs) => open(&data_dir),
            Ok(super::settings::Action::PollNow) | Ok(super::settings::Action::Health(_)) | Ok(super::settings::Action::Telemetry(_)) => {}
            Ok(super::settings::Action::Open(i, select)) => open_target(&exe_dir, &data_dir, super::settings::OPEN_TARGETS.get(i as usize).copied().unwrap_or(""), select),
            // v2.4 "Update history": regenerate the dashboard page (the page reloads itself a few seconds later)
            Ok(super::settings::Action::Rebuild) => {
                use std::os::windows::process::CommandExt;
                let _ = std::process::Command::new(exe_dir.join("battery_telemetry.exe")).args(["dashboard", "--no-open"]).creation_flags(0x0800_0000).spawn();
            }
            Err(e) => if std::env::var_os("BT_NO_DIALOGS").is_none() { unsafe { MessageBoxW(std::ptr::null_mut(), w(&format!("The action was not performed.\n\n{e}")).as_ptr(), w("Battery Telemetry").as_ptr(), MB_OK | MB_ICONWARNING); } },
        }
        return true;
    }
    let r = super::apply::handle(&url, &data_dir, &appdata_dir().join("tray.ini"), now_s());
    note(&match &r { Ok(o) => format!("apply handed over: {} service key(s), {} tray key(s)", o.daemon_keys, o.tray_keys), Err(e) => format!("apply REFUSED: {e}") });
    match r {
        Ok(o) => unsafe {
            if o.tray_keys > 0 {
                // tell the running applet to re-read tray.ini immediately
                let h = FindWindowW(w(CLASS).as_ptr(), std::ptr::null());
                if !h.is_null() { PostMessageW(h, WM_NUDGE, 0, 0); }
            }
        },
        // BT_NO_DIALOGS (unattended tests): the outcome is in control/apply_last.txt only
        Err(e) => if std::env::var_os("BT_NO_DIALOGS").is_none() { unsafe {
            MessageBoxW(std::ptr::null_mut(), w(&format!("The setting was not applied.\n\n{e}")).as_ptr(), w("Battery Telemetry").as_ptr(), MB_OK | MB_ICONWARNING);
        } },
    }
    true
}

pub fn run() {
    let all: Vec<String> = std::env::args().collect();
    if preview(&all) || apply_link(&all) { return; }
    unsafe {
        // DLL-planting hardening: load system DLLs only from System32 (same as the daemon)
        windows_sys::Win32::System::LibraryLoader::SetDefaultDllDirectories(windows_sys::Win32::System::LibraryLoader::LOAD_LIBRARY_SEARCH_SYSTEM32);
        SetProcessDPIAware();
        // one applet per user session
        let name = w("Local\\BatteryTelemetryTray.v1");
        let m = CreateMutexW(std::ptr::null(), 0, name.as_ptr());
        if m.is_null() || GetLastError() == ERROR_ALREADY_EXISTS { return; }

        let args: Vec<String> = std::env::args().collect();
        let exe_dir = std::env::current_exe().ok().and_then(|p| p.parent().map(|p| p.to_path_buf())).unwrap_or_default();
        let data_dir = args.iter().position(|a| a == "--data").and_then(|i| args.get(i + 1)).map(PathBuf::from).unwrap_or_else(|| exe_dir.join("logs"));
        let ini_path = appdata_dir().join("tray.ini");
        let state_path = appdata_dir().join("tray_state.txt");
        let cfg = std::fs::read_to_string(&ini_path).map(|t| TrayCfg::parse(&t)).unwrap_or_default();
        super::apply::publish_live(&data_dir, &cfg, now_s());
        // first run: do not replay old alerts; later runs: continue after the last one shown
        let last_alert = std::fs::read_to_string(&state_path).ok().and_then(|t| t.trim().parse::<u64>().ok())
            .unwrap_or_else(|| status::alerts_since(&data_dir, 0).iter().map(|a| a.id).max().unwrap_or(0));
        let tbc = RegisterWindowMessageW(w("TaskbarCreated").as_ptr());
        *APP.lock().unwrap() = Some(App {
            watch_sig: (None, None), cfg, cfg_mtime: std::fs::metadata(&ini_path).and_then(|m| m.modified()).ok(), notifier: Notifier::default(), view: None,
            data_dir, exe_dir, ini_path, state_path, last_alert, icon: 0, light_taskbar: taskbar_is_light(), taskbar_created: tbc,
        });

        let hinst = GetModuleHandleW(std::ptr::null());
        let class = w(CLASS);
        let mut wc: WNDCLASSW = std::mem::zeroed();
        wc.lpfnWndProc = Some(wndproc);
        wc.hInstance = hinst;
        wc.lpszClassName = class.as_ptr();
        if RegisterClassW(&wc) == 0 { return; }
        let title = w("Battery Telemetry tray");
        let h = CreateWindowExW(0, class.as_ptr(), title.as_ptr(), WS_OVERLAPPED, 0, 0, 0, 0, std::ptr::null_mut(), std::ptr::null_mut(), hinst, std::ptr::null());
        if h.is_null() { return; }
        HWND_MAIN.store(h as isize, std::sync::atomic::Ordering::SeqCst);
        let _ = RegisterPowerSettingNotification(h as HANDLE, &GUID_ACDC, DEVICE_NOTIFY_WINDOW_HANDLE);
        let _ = RegisterPowerSettingNotification(h as HANDLE, &GUID_PCT, DEVICE_NOTIFY_WINDOW_HANDLE);
        SetTimer(h, TIMER_SAFETY, SAFETY_MS, None);
        SetTimer(h, TIMER_WATCH, WATCH_MS, None);
        SetTimer(h, TIMER_BACKFILL, BACKFILL_FIRST_MS, None);
        refresh(true);

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}
