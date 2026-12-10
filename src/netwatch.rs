//! LAN readiness gate, Wi-Fi auto-repair and plug identity (MAC) verification.
//!
//! WHY: after boot, a crash-restart or wake-from-hibernate the Wi-Fi card can take a long while to
//! associate.  Polling plugs during that window only produces error spam and false "offline" alerts.
//! So plug communication is held back until the machine really has a usable LAN, and while it does not,
//! a tiny helper thread nudges the adapter along (escalating, rate-limited) until it is connected.
//! "Connected" means a directly connected IPv4 subnet that contains at least one configured plug —
//! NO internet is required.
//!
//! SAFETY NETS
//!  * fail-open: after `max_wait_seconds` the gate opens anyway ("degraded", BT-N304) so a wrong
//!    heuristic can never block smart charging or always-on enforcement forever;
//!  * hysteresis: closing needs 3 consecutive not-ready probes, opening needs 2 + a settle delay;
//!  * only built-in tools, absolute System32 paths, adapter names validated before use.
//!
//! IDENTITY: `verify_identity` resolves the plug's MAC through ARP (`SendARP`) and compares it with
//! `[SMART_PLUG_n] mac`.  A mismatch means the router handed that IP to another device; the plug is
//! then neither polled nor commanded (BT-P108) — this is what keeps plug 1's commands from ever
//! reaching plug 2 (or any other device) after a DHCP shuffle.

#[allow(unused_imports)]
use crate::config::{normalize_mac, PlugCfg};
use crate::engine::Shared;
use crate::{log_info, log_warn};
use std::net::Ipv4Addr;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Adapter {
    pub name: String,
    pub wifi: bool,
    pub up: bool,
    pub addrs: Vec<(Ipv4Addr, u8)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Readiness {
    Ready(String),
    NoAdapterUp,
    NoAddress(String),
    NoSharedSubnet,
}

impl Readiness {
    pub fn is_ready(&self) -> bool {
        matches!(self, Readiness::Ready(_))
    }
    pub fn reason(&self) -> String {
        match self {
            Readiness::Ready(a) => format!("adapter '{a}' is connected"),
            Readiness::NoAdapterUp => "no network adapter is up/connected yet".into(),
            Readiness::NoAddress(a) => format!("adapter '{a}' is up but has no valid IPv4 address yet (waiting for DHCP)"),
            Readiness::NoSharedSubnet => "no connected subnet contains any configured plug IP".into(),
        }
    }
}

fn in_subnet(ip: Ipv4Addr, net: Ipv4Addr, prefix: u8) -> bool {
    let p = prefix.min(32) as u32;
    let mask = if p == 0 { 0 } else { u32::MAX << (32 - p) };
    (u32::from(ip) & mask) == (u32::from(net) & mask)
}

pub(crate) fn usable(a: Ipv4Addr) -> bool {
    !a.is_unspecified() && !a.is_link_local() && !a.is_multicast() && !a.is_broadcast()
}

/// Pure decision: is there a LAN we can talk to the plugs on?  `plugs` = configured plug IPs
/// (empty ⇒ nothing to wait for ⇒ ready).
pub fn lan_ready(ads: &[Adapter], plugs: &[Ipv4Addr]) -> Readiness {
    if plugs.is_empty() {
        return Readiness::Ready("(no plug configured)".into());
    }
    let up: Vec<&Adapter> = ads.iter().filter(|a| a.up && !crate::rescue::is_virtual(&a.name)).collect();
    if up.is_empty() {
        return Readiness::NoAdapterUp;
    }
    let mut no_addr: Option<&Adapter> = None;
    for a in &up {
        let good: Vec<&(Ipv4Addr, u8)> = a.addrs.iter().filter(|(ip, _)| usable(*ip)).collect();
        if good.is_empty() {
            no_addr = no_addr.or(Some(a));
            continue;
        }
        if good.iter().any(|(ip, pre)| plugs.iter().any(|p| in_subnet(*p, *ip, *pre))) {
            return Readiness::Ready(a.name.clone());
        }
    }
    match no_addr {
        Some(a) => Readiness::NoAddress(a.name.clone()),
        None => Readiness::NoSharedSubnet,
    }
}

// ───────────────────────────── repair ladder (pure) ─────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Repair {
    Nothing,
    /// `ipconfig /renew "<adapter>"`
    Renew(String),
    /// `sc start WlanSvc`
    StartWlanSvc,
    /// disable → enable the Wi-Fi adapter
    ResetAdapter(String),
}

#[derive(Debug, Default)]
pub struct RepairState {
    pub last_action: Option<Instant>,
    pub renews: u32,
    pub svc_starts: u32,
    pub resets: u32,
    /// start of the current 5-minute escalation round
    pub round_started: Option<Instant>,
    /// escalation rounds started and adapter restarts done during this outage (limits, see next_repair)
    pub rounds: u32,
    pub total_resets: u32,
}

pub const MIN_BETWEEN_ACTIONS: Duration = Duration::from_secs(40);
const ROUND: Duration = Duration::from_secs(300);
/// After this many rounds the escalation slows down to one round per SLOW_ROUND, and the Wi-Fi adapter is restarted at
/// most MAX_RESETS times per outage (2026-11-20: it was restarted ~50 times in 4 hours, which only hurts).
const FAST_ROUNDS: u32 = 3;
const SLOW_ROUND: Duration = Duration::from_secs(1800);
const MAX_RESETS: u32 = 3;

/// Adapter names go to `netsh`/`ipconfig` — only accept plain printable names.
pub fn safe_name(n: &str) -> bool {
    !n.is_empty() && n.len() <= 64 && n.chars().all(|c| c.is_alphanumeric() || matches!(c, ' ' | '.' | '_' | '-' | '(' | ')'))
}

/// What to try next given how long we have been waiting.  Pure; the caller executes and records.
pub fn next_repair(waited: Duration, st: &mut RepairState, ads: &[Adapter]) -> Repair {
    if let Some(t) = st.last_action {
        if t.elapsed() < MIN_BETWEEN_ACTIONS {
            return Repair::Nothing;
        }
    }
    // a new escalation round every 5 minutes so "keep trying until connected" really continues
    let round_len = if st.rounds >= FAST_ROUNDS { SLOW_ROUND } else { ROUND };
    if st.round_started.map_or(true, |t| t.elapsed() >= round_len) {
        st.round_started = Some(Instant::now());
        st.rounds += 1;
        st.renews = 0;
        st.svc_starts = 0;
        st.resets = 0;
    }
    let w = waited.as_secs();
    let wifi: Vec<&Adapter> = ads.iter().filter(|a| a.wifi && safe_name(&a.name)).collect();
    if w >= 25 && st.renews == 0 {
        if let Some(a) = wifi.iter().find(|a| a.up) {
            st.renews += 1;
            return Repair::Renew(a.name.clone());
        }
    }
    if w >= 50 && st.svc_starts == 0 {
        st.svc_starts += 1;
        return Repair::StartWlanSvc;
    }
    if w >= 80 && st.resets == 0 && st.total_resets < MAX_RESETS {
        if let Some(a) = wifi.first() {
            st.resets += 1;
            st.total_resets += 1;
            return Repair::ResetAdapter(a.name.clone());
        }
    }
    Repair::Nothing
}

// ───────────────────────────── adapters (platform) ─────────────────────────────

#[cfg(windows)]
pub fn adapters() -> Vec<Adapter> {
    use windows_sys::Win32::NetworkManagement::IpHelper::*;
    use windows_sys::Win32::Networking::WinSock::{AF_INET, SOCKADDR_IN};
    let mut size: u32 = 32 * 1024;
    let mut buf: Vec<u8> = vec![0; size as usize];
    let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
    for _ in 0..3 {
        let r = unsafe { GetAdaptersAddresses(AF_INET as u32, flags, std::ptr::null(), buf.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH, &mut size) };
        if r == 111 {
            buf = vec![0; size as usize]; // ERROR_BUFFER_OVERFLOW: grow and retry
            continue;
        }
        if r != 0 {
            return vec![];
        }
        let mut out = vec![];
        let mut p = buf.as_ptr() as *const IP_ADAPTER_ADDRESSES_LH;
        let mut guard = 0;
        while !p.is_null() && guard < 256 {
            guard += 1;
            let a = unsafe { &*p };
            let name = unsafe {
                let mut n = 0usize;
                while n < 128 && *a.FriendlyName.add(n) != 0 { n += 1; }
                String::from_utf16_lossy(std::slice::from_raw_parts(a.FriendlyName, n))
            };
            let mut addrs = vec![];
            let mut u = a.FirstUnicastAddress;
            let mut g2 = 0;
            while !u.is_null() && g2 < 64 {
                g2 += 1;
                let ua = unsafe { &*u };
                let sa = ua.Address.lpSockaddr;
                if !sa.is_null() && unsafe { (*sa).sa_family } == AF_INET {
                    let sin = unsafe { &*(sa as *const SOCKADDR_IN) };
                    let raw = unsafe { sin.sin_addr.S_un.S_addr };
                    addrs.push((Ipv4Addr::from(raw.to_ne_bytes()), ua.OnLinkPrefixLength));
                }
                u = ua.Next;
            }
            // IfType 71 = IEEE 802.11; OperStatus 1 = IfOperStatusUp; 24 = loopback
            if a.IfType != 24 {
                out.push(Adapter { name, wifi: a.IfType == 71, up: a.OperStatus == 1, addrs });
            }
            p = a.Next;
        }
        return out;
    }
    vec![]
}

/// Linux/test build: `BT_TEST_NET_FILE` (debug builds) holds `up` or `down`; otherwise a synthetic
/// loopback "LAN" so the daemon behaves normally in CI.
#[cfg(not(windows))]
pub fn adapters() -> Vec<Adapter> {
    #[cfg(debug_assertions)]
    if let Ok(f) = std::env::var("BT_TEST_NET_FILE") {
        let st = std::fs::read_to_string(f).unwrap_or_default();
        return match st.trim() {
            "down" => vec![Adapter { name: "Wi-Fi".into(), wifi: true, up: false, addrs: vec![] }],
            "noip" => vec![Adapter { name: "Wi-Fi".into(), wifi: true, up: true, addrs: vec![(Ipv4Addr::new(169, 254, 3, 4), 16)] }],
            _ => vec![Adapter { name: "Wi-Fi".into(), wifi: true, up: true, addrs: vec![(Ipv4Addr::new(127, 0, 0, 1), 8)] }],
        };
    }
    vec![Adapter { name: "lo".into(), wifi: false, up: true, addrs: vec![(Ipv4Addr::new(127, 0, 0, 1), 8)] }]
}

// ───────────────────────────── identity ─────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Identity {
    /// configured MAC equals the one answering at that IP
    Match,
    /// someone else owns this IP now
    Mismatch(String),
    /// no `mac` configured, or it could not be resolved right now (no verdict ⇒ do not block)
    Unknown,
}

#[cfg(windows)]
pub(crate) fn arp_lookup(ip: Ipv4Addr) -> Option<String> {
    use windows_sys::Win32::NetworkManagement::IpHelper::SendARP;
    let mut mac = [0u8; 8];
    let mut len: u32 = 6;
    let r = unsafe { SendARP(u32::from_ne_bytes(ip.octets()), 0, mac.as_mut_ptr() as *mut _, &mut len) };
    if r != 0 || len < 6 {
        return None;
    }
    Some(mac[..6].iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(":"))
}

#[cfg(not(windows))]
pub(crate) fn arp_lookup(_ip: Ipv4Addr) -> Option<String> {
    None
}

/// Resolve the MAC currently answering at `pc.ip` and compare with the configured one.
pub fn verify_identity(pc: &PlugCfg) -> Identity {
    if pc.mac.is_empty() {
        return Identity::Unknown;
    }
    #[cfg(debug_assertions)]
    if let Ok(m) = std::env::var(format!("BT_TEST_MAC_P{}", pc.index)) {
        return if normalize_mac(&m).as_deref() == Some(pc.mac.as_str()) { Identity::Match } else { Identity::Mismatch(m) };
    }
    let Ok(ip) = pc.ip.parse::<Ipv4Addr>() else { return Identity::Unknown };
    match arp_lookup(ip) {
        Some(m) if m == pc.mac => Identity::Match,
        Some(m) => Identity::Mismatch(m),
        None => Identity::Unknown,
    }
}

// ───────────────────────────── the gate ─────────────────────────────

#[derive(Debug)]
struct GateState {
    open: bool,
    degraded: bool,
    closed_since: Option<Instant>,
    ready_streak: u8,
    notready_streak: u8,
    alerted: bool,
    reason: String,
}

pub struct Gate {
    st: Mutex<GateState>,
    /// bumped on every closed→open transition so the engine can reset per-plug state exactly once
    pub generation: std::sync::atomic::AtomicU32,
}

impl Gate {
    /// Starts CLOSED: after boot / service restart nothing talks to a plug until the LAN is confirmed.
    pub fn new() -> Gate {
        Gate {
            st: Mutex::new(GateState { open: false, degraded: false, closed_since: Some(Instant::now()), ready_streak: 0, notready_streak: 0, alerted: false, reason: "starting".into() }),
            generation: std::sync::atomic::AtomicU32::new(0),
        }
    }
    pub fn is_open(&self) -> bool {
        self.st.lock().unwrap_or_else(|e| e.into_inner()).open
    }
    /// Re-verify the LAN (called on resume from sleep/hibernate).
    pub fn close(&self, why: &str) {
        let mut g = self.st.lock().unwrap_or_else(|e| e.into_inner());
        if g.open {
            log_info!("[BT-N301] LAN gate closed ({why}) — plug communication paused until the network is confirmed");
        }
        g.open = false;
        g.degraded = false;
        g.closed_since = Some(Instant::now());
        g.ready_streak = 0;
        g.notready_streak = 0;
        g.alerted = false;
        g.reason = why.to_string();
    }
    pub fn waited(&self) -> Duration {
        self.st.lock().unwrap_or_else(|e| e.into_inner()).closed_since.map_or(Duration::ZERO, |t| t.elapsed())
    }
    pub fn degraded(&self) -> bool {
        self.st.lock().unwrap_or_else(|e| e.into_inner()).degraded
    }

    /// One probe result in; returns the new open state.  `max_wait` = fail-open limit.
    pub fn update(&self, r: &Readiness, max_wait: Duration, settle_streak: u8, log_dir: &std::path::Path) -> bool {
        let mut g = self.st.lock().unwrap_or_else(|e| e.into_inner());
        if r.is_ready() {
            g.notready_streak = 0;
            g.ready_streak = g.ready_streak.saturating_add(1);
            if !g.open || g.degraded {
                if g.ready_streak >= settle_streak {
                    let waited = g.closed_since.map_or(0, |t| t.elapsed().as_secs());
                    log_info!("[BT-N303] LAN confirmed after {waited}s ({}) — plug communication starts", r.reason());
                    if g.alerted {
                        crate::status::push_alert(log_dir, "info", "Battery Telemetry — network is back", &format!("The LAN connection was confirmed after {waited} s (BT-N303). Plug control resumed."), now_ms());
                    }
                    g.open = true;
                    g.degraded = false;
                    g.closed_since = None;
                    self.generation.fetch_add(1, Ordering::SeqCst);
                }
            }
            return g.open;
        }
        g.ready_streak = 0;
        g.reason = r.reason();
        if g.open && !g.degraded {
            g.notready_streak = g.notready_streak.saturating_add(1);
            if g.notready_streak >= 3 {
                log_warn!("[BT-N301] LAN lost: {} — plug communication paused until it is back", r.reason());
                g.open = false;
                g.closed_since = Some(Instant::now());
                g.alerted = false;
            }
        }
        if !g.open {
            let waited = g.closed_since.map_or(Duration::ZERO, |t| t.elapsed());
            if waited >= Duration::from_secs(120) && !g.alerted {
                g.alerted = true;
                log_warn!("[BT-N302] still no LAN after {} s: {}", waited.as_secs(), r.reason());
                crate::status::push_alert(log_dir, "warn", "Battery Telemetry — waiting for Wi-Fi/LAN",
                    &format!("No usable LAN yet after {} s: {} (BT-N302). Auto-repair is trying; smart charging and plug control start as soon as it connects.", waited.as_secs(), r.reason()), now_ms());
            }
            if waited >= max_wait {
                log_warn!("[BT-N304] LAN not confirmed after {} s ({}) — opening the gate anyway (degraded) so charging/always-on control are never blocked by a wrong heuristic", waited.as_secs(), r.reason());
                g.open = true;
                g.degraded = true;
                self.generation.fetch_add(1, Ordering::SeqCst);
            }
        }
        g.open
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// Execute one repair step (Windows).  Everything is best-effort and logged with BT-N305.
fn execute(r: &Repair) {
    match r {
        Repair::Nothing => {}
        Repair::Renew(n) => {
            log_info!("[BT-N305] auto-repair: renewing the IP address of '{n}'");
            let _ = crate::ops::run_tool_pub("ipconfig", &["/renew", n]);
        }
        Repair::StartWlanSvc => {
            log_info!("[BT-N305] auto-repair: making sure the WLAN AutoConfig service is running");
            let _ = crate::ops::run_tool_pub("sc", &["start", "WlanSvc"]);
        }
        Repair::ResetAdapter(n) => {
            log_info!("[BT-N305] auto-repair: restarting the Wi-Fi adapter '{n}' (disable → enable)");
            let _ = crate::ops::run_tool_pub("netsh", &["interface", "set", "interface", &format!("name={n}"), "admin=disabled"]);
            std::thread::sleep(Duration::from_secs(3));
            let _ = crate::ops::run_tool_pub("netsh", &["interface", "set", "interface", &format!("name={n}"), "admin=enabled"]);
        }
    }
}

/// Debug builds only (tests): probe every second even while the gate is open.
fn fast_probe() -> bool {
    cfg!(debug_assertions) && std::env::var("BT_TEST_NET_FAST").is_ok()
}

/// Helper thread: probes every 1 s while closed and every 10 s while open; repairs while closed.
pub fn spawn(sh: Arc<Shared>) -> std::io::Result<std::thread::JoinHandle<()>> {
    std::thread::Builder::new().name("netwatch".into()).stack_size(256 * 1024).spawn(move || {
        let mut rs = RepairState::default();
        let mut last_ready_reason = String::new();
        while !sh.stop.load(Ordering::Relaxed) {
            let cfg = sh.cfg();
            let ips: Vec<Ipv4Addr> = cfg.plugs.iter().filter(|p| p.is_configured()).filter_map(|p| p.ip.parse().ok()).collect();
            if !cfg.net.wait_for_lan {
                sh.net.update(&Readiness::Ready("(wait_for_lan = false)".into()), Duration::ZERO, 1, &cfg.log_dir);
            } else {
                let ads = adapters();
                let r = std::panic::catch_unwind(|| lan_ready(&ads, &ips)).unwrap_or(Readiness::NoAdapterUp);
                let open = sh.net.update(&r, Duration::from_secs(cfg.net.max_wait_secs), 2, &cfg.log_dir);
                if r.reason() != last_ready_reason {
                    crate::logger::log_limited(crate::logger::Level::Debug, "net-reason", Duration::from_secs(30), &format!("network: {}", r.reason()));
                    last_ready_reason = r.reason();
                }
                if !r.is_ready() {
                    let d = ads.iter().map(|a| format!("{} [{}{}] {}", a.name, if a.up { "up" } else { "down" }, if a.wifi { ", Wi-Fi" } else { "" },
                        if a.addrs.is_empty() { "no IPv4".to_string() } else { a.addrs.iter().map(|(i, p)| format!("{i}/{p}")).collect::<Vec<_>>().join(" ") })).collect::<Vec<_>>().join(" | ");
                    crate::logger::log_limited(crate::logger::Level::Warn, "net-diag", Duration::from_secs(300),
                        &format!("[BT-N308] network state: {d}  —  plug addresses: {}", ips.iter().map(|i| i.to_string()).collect::<Vec<_>>().join(", ")));
                }
                if !r.is_ready() && cfg.net.auto_repair && cfg!(windows) {
                    let step = next_repair(sh.net.waited(), &mut rs, &ads);
                    if step != Repair::Nothing {
                        rs.last_action = Some(Instant::now());
                        execute(&step);
                    }
                } else if r.is_ready() {
                    rs = RepairState::default();
                }
                let _ = open;
            }
            let nap = if sh.net.is_open() && !fast_probe() { Duration::from_secs(10) } else { Duration::from_secs(1) };
            let end = Instant::now() + nap;
            while Instant::now() < end && !sh.stop.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(200));
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn ad(name: &str, wifi: bool, up: bool, addrs: &[(&str, u8)]) -> Adapter {
        Adapter { name: name.into(), wifi, up, addrs: addrs.iter().map(|(a, p)| (a.parse().unwrap(), *p)).collect() }
    }
    fn ips(v: &[&str]) -> Vec<Ipv4Addr> { v.iter().map(|s| s.parse().unwrap()).collect() }

    #[test]
    fn readiness_matrix() {
        let plugs = ips(&["192.168.1.25", "192.168.1.50"]);
        assert!(lan_ready(&[], &[]).is_ready(), "no plugs ⇒ nothing to wait for");
        assert_eq!(lan_ready(&[], &plugs), Readiness::NoAdapterUp);
        assert_eq!(lan_ready(&[ad("Wi-Fi", true, false, &[])], &plugs), Readiness::NoAdapterUp);
        assert_eq!(lan_ready(&[ad("Wi-Fi", true, true, &[])], &plugs), Readiness::NoAddress("Wi-Fi".into()));
        assert_eq!(lan_ready(&[ad("Wi-Fi", true, true, &[("169.254.9.9", 16)])], &plugs), Readiness::NoAddress("Wi-Fi".into()), "APIPA is not a LAN");
        assert_eq!(lan_ready(&[ad("Wi-Fi", true, true, &[("10.0.0.5", 24)])], &plugs), Readiness::NoSharedSubnet);
        assert_eq!(lan_ready(&[ad("Wi-Fi", true, true, &[("192.168.1.77", 24)])], &plugs), Readiness::Ready("Wi-Fi".into()));
        // either plug on the subnet is enough; other adapters (VPN, Ethernet down) don't matter
        assert!(lan_ready(&[ad("VPN", false, true, &[("10.8.0.2", 24)]), ad("Eth", false, false, &[]), ad("Wi-Fi", true, true, &[("192.168.1.9", 24)])], &ips(&["192.168.1.50"])).is_ready());
        assert!(lan_ready(&[ad("Wi-Fi", true, true, &[("192.168.0.9", 16)])], &plugs).is_ready(), "/16 covers 192.168.1.x");
        assert!(!lan_ready(&[ad("Wi-Fi", true, true, &[("192.168.2.9", 24)])], &plugs).is_ready());
    }

    #[test]
    fn subnet_math_edges() {
        let a: Ipv4Addr = "192.168.1.5".parse().unwrap();
        assert!(in_subnet(a, a, 32) && !in_subnet(a, "192.168.1.6".parse().unwrap(), 32));
        assert!(in_subnet(a, "8.8.8.8".parse().unwrap(), 0), "/0 matches everything");
        assert!(in_subnet(a, "192.168.1.200".parse().unwrap(), 24) && !in_subnet(a, "192.168.2.1".parse().unwrap(), 24));
        assert!(in_subnet(a, a, 200) && !in_subnet(a, "192.168.1.1".parse().unwrap(), 200), "prefix > 32 is clamped to /32");
    }

    #[test]
    fn repair_ladder_escalates_in_order_and_is_rate_limited() {
        let ads = vec![ad("Wi-Fi", true, true, &[])];
        let mut st = RepairState::default();
        assert_eq!(next_repair(Duration::from_secs(5), &mut st, &ads), Repair::Nothing, "give slow Wi-Fi time first");
        assert_eq!(next_repair(Duration::from_secs(30), &mut st, &ads), Repair::Renew("Wi-Fi".into()));
        st.last_action = Some(Instant::now());
        assert_eq!(next_repair(Duration::from_secs(60), &mut st, &ads), Repair::Nothing, "rate limit between actions");
        st.last_action = Some(Instant::now() - Duration::from_secs(41));
        assert_eq!(next_repair(Duration::from_secs(60), &mut st, &ads), Repair::StartWlanSvc);
        st.last_action = Some(Instant::now() - Duration::from_secs(41));
        assert_eq!(next_repair(Duration::from_secs(90), &mut st, &ads), Repair::ResetAdapter("Wi-Fi".into()));
        st.last_action = Some(Instant::now() - Duration::from_secs(41));
        assert_eq!(next_repair(Duration::from_secs(200), &mut st, &ads), Repair::Nothing, "each step once per round");
    }

    #[test]
    fn repair_is_throttled_during_a_long_outage() {
        let ads = vec![ad("Wi-Fi", true, true, &[])];
        let mut st = RepairState::default();
        st.rounds = 3;
        st.total_resets = 3;
        st.round_started = Some(Instant::now() - Duration::from_secs(600));
        st.renews = 1; st.svc_starts = 1; st.resets = 1;
        st.last_action = None;
        assert_eq!(next_repair(Duration::from_secs(900), &mut st, &ads), Repair::Nothing, "slow phase: no new round after 10 minutes");
        st.round_started = Some(Instant::now() - Duration::from_secs(1900));
        assert_eq!(next_repair(Duration::from_secs(900), &mut st, &ads), Repair::Renew("Wi-Fi".into()), "a new round every 30 minutes");
        st.last_action = Some(Instant::now() - Duration::from_secs(41));
        assert_eq!(next_repair(Duration::from_secs(900), &mut st, &ads), Repair::StartWlanSvc);
        st.last_action = Some(Instant::now() - Duration::from_secs(41));
        assert_eq!(next_repair(Duration::from_secs(900), &mut st, &ads), Repair::Nothing, "adapter restarts are capped per outage");
    }

    #[test]
    fn repair_never_touches_unsafe_or_missing_adapters() {
        let mut st = RepairState::default();
        let evil = vec![ad("Wi-Fi\" & calc", true, true, &[])];
        assert_eq!(next_repair(Duration::from_secs(300), &mut st, &evil), Repair::StartWlanSvc);
        let mut st = RepairState::default();
        st.svc_starts = 1;
        st.round_started = Some(Instant::now());
        assert_eq!(next_repair(Duration::from_secs(300), &mut st, &evil), Repair::Nothing, "injection-looking name is never passed to a tool");
        assert!(safe_name("Wi-Fi 2") && safe_name("Wireless Network Connection (2)") && !safe_name("a;b") && !safe_name("a\"b") && !safe_name(""));
        let mut st = RepairState::default();
        assert_eq!(next_repair(Duration::from_secs(300), &mut st, &[ad("Ethernet", false, true, &[])]), Repair::StartWlanSvc, "no Wi-Fi adapter ⇒ only the service nudge");
    }

    #[test]
    fn gate_opens_after_settle_closes_after_hysteresis_and_fails_open() {
        let d = std::env::temp_dir();
        let g = Gate::new();
        assert!(!g.is_open(), "starts closed");
        let ready = Readiness::Ready("Wi-Fi".into());
        let down = Readiness::NoAdapterUp;
        let mx = Duration::from_secs(180);
        assert!(!g.update(&ready, mx, 2, &d), "needs 2 consecutive ready probes");
        assert!(!g.update(&down, mx, 2, &d));
        assert!(!g.update(&ready, mx, 2, &d), "streak reset by a not-ready probe");
        assert!(g.update(&ready, mx, 2, &d));
        assert_eq!(g.generation.load(Ordering::SeqCst), 1);
        assert!(g.update(&down, mx, 2, &d) && g.update(&down, mx, 2, &d), "two bad probes do not close (hysteresis)");
        assert!(!g.update(&down, mx, 2, &d), "third does");
        // fail-open
        let g2 = Gate::new();
        assert!(!g2.update(&down, Duration::from_secs(3600), 2, &d));
        assert!(g2.update(&down, Duration::ZERO, 2, &d), "max_wait elapsed ⇒ open (degraded)");
        assert!(g2.degraded());
        assert!(g2.update(&down, Duration::ZERO, 2, &d), "degraded stays open (no flapping)");
        assert!(g2.update(&ready, mx, 2, &d) && g2.update(&ready, mx, 2, &d));
        assert!(!g2.degraded(), "recovers from degraded when the LAN is really confirmed");
        g2.close("resume");
        assert!(!g2.is_open());
    }

    #[test]
    fn identity_without_mac_never_blocks() {
        let mut p = crate::config::Config::from_text("[SMART_PLUG_1]\nenabled=true\n", std::path::Path::new("x.ini")).unwrap().plugs[0].clone();
        p.mac = String::new();
        assert_eq!(verify_identity(&p), Identity::Unknown);
    }
}
