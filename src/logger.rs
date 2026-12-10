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
use std::sync::Mutex;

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
    let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
    let file = OpenOptions::new().create(true).append(true).open(&path).ok();
    *LOGGER.lock().unwrap_or_else(|e| e.into_inner()) = Some(Inner { path, file, size, console, debug });
}

pub fn set_debug(debug: bool) {
    if let Some(i) = LOGGER.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        i.debug = debug;
    }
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
    let mut g = LOGGER.lock().unwrap_or_else(|e| e.into_inner());
    let line = format!("{}  {}  {}\n", local_civil(now_unix()).stamp(), level.tag(), sanitize(msg));
    match g.as_mut() {
        Some(i) => {
            if level == Level::Debug && !i.debug {
                return;
            }
            if i.console {
                print!("{line}");
                let _ = std::io::stdout().flush();
            }
            if i.size + line.len() as u64 > MAX_BYTES {
                rotate(i);
            }
            if let Some(f) = i.file.as_mut() {
                if f.write_all(line.as_bytes()).is_ok() {
                    i.size += line.len() as u64;
                }
            }
        }
        None => {
            if level != Level::Debug {
                eprint!("{line}");
            }
        }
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
