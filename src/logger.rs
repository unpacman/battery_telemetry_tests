//! Tiny size-rotating text logger (no `log`/`tracing` dependency).
//!
//! * `daemon.log` in the log directory; at `MAX_BYTES` it rotates to
//!   `daemon.log.1` .. `.3`.
//! * Optional echo to stdout (`--console`).
//! * Timestamps are local time, same `YYYY-MM-DD HH:MM:SS  LEVEL  message`
//!   shape as the old battery_guard.log so existing tail/grep habits work.

use crate::timeutil::{local_civil, now_unix};
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{sync_channel, SyncSender};
use std::sync::{Mutex, OnceLock};

const MAX_BYTES: u64 = 2 * 1024 * 1024;
const KEEP: u32 = 3;

struct Inner {
    path: PathBuf,
    file: Option<File>,
    size: u64,
    console: bool,
    debug: bool,
}

static LOGGER: Mutex<Option<Inner>> = Mutex::new(None);
/// Flags read lock-free by `log()` (the engine must never wait for the file writer's lock).
static INITED: AtomicBool = AtomicBool::new(false);
static CONSOLE: AtomicBool = AtomicBool::new(false);
static DEBUG: AtomicBool = AtomicBool::new(false);
/// ASYNC MODE (v2.4, the service/daemon): file writes happen on the `logwriter` thread, so a slow or hung log drive
/// can delay or drop log lines but can never stall the engine (and with it charging and the Always-On Socket).
enum Msg { Line(String), Flush(std::sync::mpsc::Sender<()>) }
static ASYNC: OnceLock<SyncSender<Msg>> = OnceLock::new();
static DROPPED: AtomicU64 = AtomicU64::new(0);
const QUEUE: usize = 4096;

/// Switch to asynchronous file writing (idempotent).  Lines that do not fit in the queue are counted and reported.
pub fn start_async() {
    if ASYNC.get().is_some() { return; }
    let (tx, rx) = sync_channel::<Msg>(QUEUE);
    if ASYNC.set(tx).is_err() { return; }
    let _ = std::thread::Builder::new().name("logwriter".into()).stack_size(128 * 1024).spawn(move || {
        while let Ok(m) = rx.recv() {
            match m {
                Msg::Line(line) => {
                    let d = DROPPED.swap(0, Ordering::Relaxed);
                    if d > 0 { write_line(&format!("{}  {}  [BT-S405] {d} log line(s) were dropped while the log drive was not keeping up\n", local_civil(now_unix()).stamp(), Level::Warn.tag())); }
                    write_line(&line);
                }
                Msg::Flush(done) => { let _ = done.send(()); }
            }
        }
    });
}

/// Wait (at most `timeout`) until every queued line is written.  No-op in synchronous mode.
pub fn flush(timeout: std::time::Duration) -> bool {
    let Some(tx) = ASYNC.get() else { return true };
    let (dtx, drx) = std::sync::mpsc::channel();
    if tx.send(Msg::Flush(dtx)).is_err() { return false; }
    drx.recv_timeout(timeout).is_ok()
}

fn write_line(line: &str) {
    let mut g = LOGGER.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(i) = g.as_mut() {
        if i.size + line.len() as u64 > MAX_BYTES { rotate(i); }
        if let Some(f) = i.file.as_mut() {
            if f.write_all(line.as_bytes()).is_ok() { i.size += line.len() as u64; }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Level {
    Debug,
    Info,
    Warn,
    Error,
    Critical,
}

impl Level {
    fn tag(self) -> &'static str {
        match self {
            Level::Debug => "DEBUG   ",
            Level::Info => "INFO    ",
            Level::Warn => "WARNING ",
            Level::Error => "ERROR   ",
            Level::Critical => "CRITICAL",
        }
    }
}

pub fn init(dir: &std::path::Path, console: bool, debug: bool) {
    let _ = std::fs::create_dir_all(dir);
    let path = dir.join("daemon.log");
    // v2.6.1: logs written before 2.6.1 have no byte-order mark; a single damaged block (crash on a failing disk)
    // then makes editors fall back to a legacy code page for the WHOLE file (≤ shows as "â‰¤").  Start a fresh log
    // instead: the old one is kept as daemon.log.1 (normal rotation).
    let has_bom = { use std::io::Read; let mut h = [0u8; 3]; std::fs::File::open(&path).and_then(|mut f| f.read_exact(&mut h)).map(|_| h == [0xEF, 0xBB, 0xBF]).unwrap_or(false) };
    if !has_bom && std::fs::metadata(&path).map(|m| m.len() > 0).unwrap_or(false) {
        for n in (1..KEEP).rev() { let _ = std::fs::rename(path.with_extension(format!("log.{n}")), path.with_extension(format!("log.{}", n + 1))); }
        let _ = std::fs::rename(&path, path.with_extension("log.1"));
    }
    let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
    let mut file = OpenOptions::new().create(true).append(true).open(&path).ok();
    // v2.6.1: a new log starts with the UTF-8 byte-order mark, so every editor (including older Notepad) shows
    // symbols such as ≤ ≥ ⚠ — correctly instead of guessing a legacy code page
    let mut size = size;
    if size == 0 { if let Some(f) = file.as_mut() { use std::io::Write; if f.write_all(b"\xEF\xBB\xBF").is_ok() { size = 3; } } }
    let damaged = size > 3 && tail_damaged(&path);
    if ASYNC.get().is_some() { flush(std::time::Duration::from_secs(2)); } // re-init (fallback folder): drain the old file first
    *LOGGER.lock().unwrap_or_else(|e| e.into_inner()) = Some(Inner { path, file, size, console, debug });
    CONSOLE.store(console, Ordering::Relaxed);
    DEBUG.store(debug, Ordering::Relaxed);
    INITED.store(true, Ordering::Relaxed);
    if damaged { crate::log_warn!("The end of daemon.log before this start contains unreadable bytes (an unclean shutdown or a disk problem wrote garbage there); the log continues normally from here."); }
}

/// Unreadable bytes near the end of the log (NULs or invalid UTF-8): left behind by a crash on a failing disk.
fn tail_damaged(path: &std::path::Path) -> bool {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut f) = std::fs::File::open(path) else { return false };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    let take = len.min(16 * 1024);
    if f.seek(SeekFrom::Start(len - take)).is_err() { return false; }
    let mut b = vec![0u8; take as usize];
    if f.read_exact(&mut b).is_err() { return false; }
    // start at a line boundary so a cut multi-byte character is not mistaken for damage
    let start = if take < len { b.iter().position(|x| *x == b'\n').map(|i| i + 1).unwrap_or(0) } else { 0 };
    let b = &b[start..];
    b.contains(&0) || std::str::from_utf8(b).is_err()
}

pub fn set_debug(debug: bool) {
    DEBUG.store(debug, Ordering::Relaxed);
}

fn rotate(i: &mut Inner) {
    i.file = None;
    for n in (1..KEEP).rev() {
        let from = i.path.with_extension(format!("log.{n}"));
        let to = i.path.with_extension(format!("log.{}", n + 1));
        let _ = std::fs::rename(from, to);
    }
    let _ = std::fs::rename(&i.path, i.path.with_extension("log.1"));
    i.file = OpenOptions::new().create(true).append(true).open(&i.path).ok();
    i.size = 0;
    if let Some(f) = i.file.as_mut() { use std::io::Write; if f.write_all(b"\xEF\xBB\xBF").is_ok() { i.size = 3; } }
}

/// SECURITY (log injection): text that originates outside the process (device replies, file
/// names, config values) may contain newlines/control characters that could forge log lines.
/// Every log call is flattened to ONE line, control characters are replaced and the length is capped.
pub fn sanitize(msg: &str) -> String {
    let mut out = String::with_capacity(msg.len().min(2100));
    for c in msg.chars() {
        if out.len() >= 2000 {
            out.push('…');
            break;
        }
        match c {
            '\n' | '\r' => out.push_str(" ⏎ "),
            '\t' => out.push(' '),
            c if c.is_control() => out.push('?'),
            c => out.push(c),
        }
    }
    out
}

static LIMITED: Mutex<Vec<(String, std::time::Instant, u32)>> = Mutex::new(Vec::new());

/// Log `msg` at most once per `every` for a given `key`; suppressed repeats are counted and reported
/// with the next line.  Stops a persistent fault (disk full, plug dead) from flooding/rotating away the log.
pub fn log_limited(level: Level, key: &str, every: std::time::Duration, msg: &str) {
    let mut g = LIMITED.lock().unwrap_or_else(|e| e.into_inner());
    let now = std::time::Instant::now();
    if let Some(e) = g.iter_mut().find(|e| e.0 == key) {
        if now.duration_since(e.1) < every {
            e.2 += 1;
            return;
        }
        let n = e.2;
        e.1 = now;
        e.2 = 0;
        drop(g);
        let extra = if n > 0 { format!(" (+{n} identical suppressed)") } else { String::new() };
        log(level, &format!("{msg}{extra}"));
    } else {
        if g.len() > 64 {
            g.clear(); // bounded memory
        }
        g.push((key.to_string(), now, 0));
        drop(g);
        log(level, msg);
    }
}

pub fn log(level: Level, msg: &str) {
    if !INITED.load(Ordering::Relaxed) {
        if level != Level::Debug { eprint!("{}  {}  {}\n", local_civil(now_unix()).stamp(), level.tag(), sanitize(msg)); }
        return;
    }
    if level == Level::Debug && !DEBUG.load(Ordering::Relaxed) { return; }
    let line = format!("{}  {}  {}\n", local_civil(now_unix()).stamp(), level.tag(), sanitize(msg));
    if CONSOLE.load(Ordering::Relaxed) {
        print!("{line}");
        let _ = std::io::stdout().flush();
    }
    match ASYNC.get() {
        Some(tx) => { if tx.try_send(Msg::Line(line)).is_err() { DROPPED.fetch_add(1, Ordering::Relaxed); } }
        None => write_line(&line),
    }
}

#[macro_export]
macro_rules! log_info { ($($a:tt)*) => { $crate::logger::log($crate::logger::Level::Info, &format!($($a)*)) } }
#[macro_export]
macro_rules! log_warn { ($($a:tt)*) => { $crate::logger::log($crate::logger::Level::Warn, &format!($($a)*)) } }
#[macro_export]
macro_rules! log_error { ($($a:tt)*) => { $crate::logger::log($crate::logger::Level::Error, &format!($($a)*)) } }
#[macro_export]
macro_rules! log_crit { ($($a:tt)*) => { $crate::logger::log($crate::logger::Level::Critical, &format!($($a)*)) } }
#[macro_export]
macro_rules! log_debug { ($($a:tt)*) => { $crate::logger::log($crate::logger::Level::Debug, &format!($($a)*)) } }

#[cfg(test)]
mod tests {
    use super::sanitize;
    #[test]
    fn newlines_cannot_forge_log_lines() {
        let s = sanitize("ok\n2026-01-01 00:00:00  CRITICAL  forged\r\x1b[31mred\x00");
        assert!(!s.contains('\n') && !s.contains('\r') && !s.contains('\x1b') && !s.contains('\0'), "{s:?}");
    }
    #[test]
    fn long_messages_are_capped() {
        assert!(sanitize(&"a".repeat(100_000)).len() < 2100);
    }
}
