//! v2.4 THREAD SPLIT — the engine thread does no file I/O.
//!
//!   engine : battery (Win32 call), plug polls (network, hard deadline), charging + Always-On decisions,
//!            switch threads.  Never opens a file, never waits on a lock that a file-writing thread holds.
//!   disk   : every write to the log folder (records, status.json, live.js, live_now.js, cliff.json, alerts),
//!            the backfill gap scan + merges, the free-space check.  Bounded job queue.
//!   ctl    : every READ of what other programs write to steer us (control.json = holds/pause,
//!            settings_request.json = dashboard Apply, poll_now.req, config.ini).  Delivers results as events.
//!
//! Why: before v2.4 all of this ran on the engine thread.  On 2026-12-06 09:41 the engine stalled for 305 s while the
//! laptop was awake (BT-E904) shortly after a 10-minute gap scan over the plug files on D:; the user's drive is known
//! to be failing.  A stalled engine stops smart charging and Always-On enforcement together.  Now a slow or hung
//! drive delays/drops *logging* (BT-S405/BT-S406) but plug control keeps running.

use crate::engine::Event;
use crate::live::{Live, Requests};
use crate::storage::Storage;
use crate::timeutil::now_unix;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, Sender, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Everything the disk thread owns.
pub struct DiskCtx {
    pub storage: Storage,
    pub live: Live,
    pub last_status_pub: Option<(Instant, crate::status::Status)>,
    pub last_gap_scan: Option<Instant>,
    pub known_gaps: usize,
    pub last_disk_check: Option<Instant>,
    pub last_disk_alert: Option<Instant>,
    /// v2.5 battery-health store (loaded lazily on the disk thread) and when health.js was last written
    pub health: Option<crate::health::Db>,
    pub health_pub: Option<Instant>,
    pub health_dirty: bool,
}

type Job = Box<dyn FnOnce(&mut DiskCtx) + Send>;
enum Msg { Job(Job), Close(Sender<()>) }

/// Progress counters the engine reads (lock-free) to detect a stuck drive.
#[derive(Default)]
pub struct Health {
    /// unix seconds the current job started (0 = idle)
    pub busy_since: AtomicU64,
    pub done: AtomicU64,
    pub dropped: AtomicU64,
}

const QUEUE: usize = 2048;

#[derive(Clone)]
pub struct Disk {
    tx: SyncSender<Msg>,
    pub health: Arc<Health>,
}

static GLOBAL: OnceLock<Mutex<Option<Disk>>> = OnceLock::new();

impl Disk {
    pub fn start(ctx: DiskCtx) -> Result<Disk, String> {
        let (tx, rx) = sync_channel::<Msg>(QUEUE);
        let health = Arc::new(Health::default());
        let h = health.clone();
        std::thread::Builder::new().name("disk".into()).stack_size(1024 * 1024).spawn(move || disk_loop(rx, ctx, h)).map_err(|e| e.to_string())?;
        let d = Disk { tx, health };
        let _ = crate::status::OFFLOAD.set(offload_boxed);
        *GLOBAL.get_or_init(|| Mutex::new(None)).lock().unwrap_or_else(|e| e.into_inner()) = Some(d.clone());
        Ok(d)
    }

    /// Queue a job.  Never blocks: when the queue is full (drive hung for minutes) the job is dropped and counted.
    pub fn run(&self, f: impl FnOnce(&mut DiskCtx) + Send + 'static) -> bool {
        match self.tx.try_send(Msg::Job(Box::new(f))) {
            Ok(()) => true,
            Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => { self.health.dropped.fetch_add(1, Ordering::Relaxed); false }
        }
    }

    /// How long the current job has been running (None = idle).
    pub fn busy_for(&self) -> Option<Duration> {
        let b = self.health.busy_since.load(Ordering::Relaxed);
        if b == 0 { None } else { Some(Duration::from_secs((now_unix() as u64).saturating_sub(b))) }
    }

    /// Flush and close the data files; waits at most `timeout` (a hung drive must not hang the service stop).
    pub fn close(&self, timeout: Duration) -> bool {
        let (dtx, drx) = std::sync::mpsc::channel();
        let deadline = Instant::now() + timeout;
        let mut msg = Msg::Close(dtx);
        loop {
            match self.tx.try_send(msg) {
                Ok(()) => break,
                Err(TrySendError::Full(m)) if Instant::now() < deadline => { msg = m; std::thread::sleep(Duration::from_millis(20)); }
                Err(_) => return false,
            }
        }
        drx.recv_timeout(deadline.saturating_duration_since(Instant::now())).is_ok()
    }
}

/// TEST HOOK (debug builds only): `BT_TEST_DISK_STALL=<after_s>:<secs>` makes the disk thread hang for `secs` seconds
/// once, `after_s` seconds after start — simulates a failing drive (tests/e2e_alwayson.py A6).
#[cfg(debug_assertions)]
fn test_stall(started: Instant, done: &mut bool) {
    if *done { return; }
    let Some((a, b)) = std::env::var("BT_TEST_DISK_STALL").ok().and_then(|v| { let (a, b) = v.split_once(':')?; Some((a.parse::<u64>().ok()?, b.parse::<u64>().ok()?)) }) else { *done = true; return };
    if started.elapsed() >= Duration::from_secs(a) { *done = true; std::thread::sleep(Duration::from_secs(b)); }
}

fn disk_loop(rx: Receiver<Msg>, mut ctx: DiskCtx, h: Arc<Health>) {
    #[cfg(debug_assertions)]
    let (started, mut stalled) = (Instant::now(), false);
    while let Ok(m) = rx.recv() {
        match m {
            Msg::Job(f) => {
                h.busy_since.store(now_unix() as u64, Ordering::Relaxed);
                #[cfg(debug_assertions)]
                test_stall(started, &mut stalled);
                if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(&mut ctx))).is_err() {
                    crate::log_error!("[BT-E901] internal error in a disk job (recovered)");
                }
                h.busy_since.store(0, Ordering::Relaxed);
                h.done.fetch_add(1, Ordering::Relaxed);
            }
            Msg::Close(done) => {
                ctx.storage.close();
                let _ = done.send(());
                // keep serving: a restarted engine in the same process (tests) may still queue jobs
            }
        }
    }
    ctx.storage.close();
}

fn offload_boxed(f: Box<dyn FnOnce() + Send>) { offload(f) }

/// File writes requested from the ENGINE thread (alerts, status alerts) are handed to the disk worker; every other
/// thread (CLI, tray, service control handler) writes synchronously as before.
pub fn offload(f: impl FnOnce() + Send + 'static) {
    if std::thread::current().name() == Some("engine") {
        if let Some(d) = GLOBAL.get().and_then(|g| g.lock().unwrap_or_else(|e| e.into_inner()).clone()) {
            d.run(move |_| f());
            return;
        }
    }
    f();
}

// ───────────────────────────── ctl thread ─────────────────────────────

/// What the ctl thread tells the engine.
pub enum Ctl {
    /// control.json changed (holds / keep-on pause)
    Control(crate::control::Control),
    /// config.ini changed (accepted or rejected)
    Config(crate::config::Reload),
    /// the dashboard asked for an immediate poll
    PollNow,
    /// a battery-health diagnostic was requested (dashboard, tray menu or CLI); the name is validated
    HealthTest(String),
}

type FileSig = Option<(std::time::SystemTime, u64)>;
fn file_sig(p: &std::path::Path) -> FileSig {
    std::fs::metadata(p).ok().and_then(|m| m.modified().ok().map(|t| (t, m.len())))
}

pub const CTL_TICK: Duration = Duration::from_secs(1);

/// Spawn the ctl thread.  `initial_ctl_sig` is the signature of control.json the engine already read at start (so
/// an unchanged file is not reported again).
pub fn spawn_ctl(sh: Arc<crate::engine::Shared>, tx: Sender<Event>, mut req: Requests, cfg_path: PathBuf, stop: Arc<AtomicBool>) -> Result<(), String> {
    let mut watcher = crate::config::ConfigWatcher::new(&cfg_path);
    let mut sig: FileSig = file_sig(&crate::control::path(&sh.cfg().log_dir));
    std::thread::Builder::new().name("ctl".into()).stack_size(512 * 1024).spawn(move || {
        while !stop.load(Ordering::Relaxed) && !sh.stop.load(Ordering::Relaxed) {
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let cfg = sh.cfg();
                let now = now_unix() as u64;
                // 1. dashboard Apply (writes config.ini / control.json itself; both are picked up below)
                if crate::live::request_path(&cfg.log_dir).exists() {
                    req.process(&cfg, now);
                }
                // 2. config.ini (hand edit, `config set`, dashboard Apply) — includes the 250 ms race guard
                match watcher.poll() {
                    crate::config::Reload::Unchanged => {}
                    other => { let _ = tx.send(Event::Ctl(Ctl::Config(other))); }
                }
                // 3. holds / keep-on pause
                let s = file_sig(&crate::control::path(&cfg.log_dir));
                if s != sig {
                    sig = s;
                    let _ = tx.send(Event::Ctl(Ctl::Control(crate::control::read(&cfg.log_dir, now))));
                }
                // 4. "Poll now"
                let pn = cfg.log_dir.join("control").join("poll_now.req");
                if pn.exists() && std::fs::remove_file(&pn).is_ok() {
                    let _ = tx.send(Event::Ctl(Ctl::PollNow));
                }
                // 5. battery-health diagnostic request (one word: the test name)
                let hr = cfg.log_dir.join("control").join(crate::health::REQUEST);
                if hr.exists() {
                    let name = std::fs::read_to_string(&hr).unwrap_or_default().trim().to_ascii_lowercase();
                    if std::fs::remove_file(&hr).is_ok() {
                        if crate::health::valid_test(&name) { let _ = tx.send(Event::Ctl(Ctl::HealthTest(name))); }
                        else { crate::log_warn!("[BT-W720] ignored an unknown battery-health test request '{}'", name.chars().take(20).collect::<String>()); }
                    }
                }
            }));
            if r.is_err() { crate::log_error!("[BT-E901] internal error in the control-file watcher (recovered)"); }
            std::thread::sleep(CTL_TICK);
        }
    }).map(|_| ()).map_err(|e| e.to_string())
}
