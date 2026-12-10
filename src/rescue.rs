//! LAN RESCUE - keeps the plugs reachable when the network around them changes under our feet.
//!
//! Typical trigger (seen 2026-11-20): the Wi-Fi repeater lost its uplink to the main router and started handing out
//! DHCP addresses itself.  The laptop (and maybe the plugs) then sit in a DIFFERENT subnet than the plug IPs written in
//! config.ini, which the router's MAC-reservation no longer protects.  Two independent workarounds, both LAN-only:
//!
//!  1. LOCATE: scan the laptop's own connected private subnet(s) for hosts that accept TCP on the plug port, then ask each
//!     one for its status with that plug's device id + local key.  Only the real plug can answer (wrong key = no valid
//!     reply), so no other device is ever commanded.  A plug found at a new address is used from then on (in memory;
//!     config.ini is never rewritten) and the configured address is re-tested periodically to go back (BT-N306).
//!  2. ALIAS: if the laptop's addresses are in no plug subnet at all (plugs kept their old leases), add a temporary
//!     secondary address on the Wi-Fi/Ethernet adapter inside the configured plug subnet (netsh, `skipassource` so it is
//!     never used for internet traffic).  It is removed again as soon as the adapter has a real address there (BT-N307).
//!
//! Nothing here sends anything beyond the local subnet; no listening port is opened.
use crate::config::PlugCfg;
use crate::netwatch::{self, Adapter, Readiness};
use crate::tuya::{self, Device, Version};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// Adapters that can never carry the plugs' LAN (VM host-only networks, Bluetooth PAN, ...).
pub fn is_virtual(name: &str) -> bool {
    let l = name.to_ascii_lowercase();
    ["vmware", "vmnet", "virtualbox", "host-only", "vethernet", "hyper-v", "bluetooth", "loopback", "tap-windows", "wsl"].iter().any(|k| l.contains(k))
}

fn mask(pre: u8) -> u32 { if pre == 0 { 0 } else { u32::MAX << (32 - pre.min(32) as u32) } }

/// Hosts worth probing: every address of the private subnets the laptop is connected to on real adapters
/// (a prefix shorter than /24 is cut down to the /24 around the laptop; /31 and /32 have nothing to scan).
pub fn scan_hosts(ads: &[Adapter]) -> Vec<Ipv4Addr> {
    let mut out: Vec<Ipv4Addr> = vec![];
    for a in ads.iter().filter(|a| a.up && !is_virtual(&a.name)) {
        for (ip, pre) in &a.addrs {
            if !netwatch::usable(*ip) || !ip.is_private() || *pre > 30 { continue; }
            let pre = (*pre).max(24);
            let base = u32::from(*ip) & mask(pre);
            let size = 1u32 << (32 - pre as u32);
            for h in 1..size - 1 {
                let c = Ipv4Addr::from(base + h);
                if c != *ip && !out.contains(&c) { out.push(c); }
            }
        }
    }
    out
}

/// Which of `hosts` accept a TCP connection on `port` (parallel, short timeout).
pub fn scan_open(hosts: &[Ipv4Addr], port: u16, timeout: Duration, stop: &AtomicBool) -> Vec<Ipv4Addr> {
    let found = std::sync::Mutex::new(vec![]);
    let chunk = (hosts.len() / 48).max(1);
    std::thread::scope(|s| {
        for part in hosts.chunks(chunk) {
            let found = &found;
            s.spawn(move || {
                for ip in part {
                    if stop.load(Ordering::Relaxed) { return; }
                    if TcpStream::connect_timeout(&SocketAddr::from((*ip, port)), timeout).is_ok() {
                        found.lock().unwrap_or_else(|e| e.into_inner()).push(*ip);
                    }
                }
            });
        }
    });
    let mut v = found.into_inner().unwrap_or_default();
    v.sort();
    v
}

/// True only if the device at `ip` answers a status query for THIS plug's id with THIS plug's key.
pub fn identify(ip: Ipv4Addr, pc: &PlugCfg, ver: Option<Version>) -> bool {
    let budget = Duration::from_millis(pc.timeout_ms.max(1500));
    let Ok(dev) = Device::new(&ip.to_string(), pc.port, &pc.device_id, &pc.local_key, ver.unwrap_or(Version::V33), budget) else { return false };
    match ver {
        Some(_) => dev.status(budget).is_ok(),
        None => tuya::probe_version(&dev, budget).is_some(),
    }
}

/// Put the hosts whose hardware (MAC) address equals the plug's configured one first (the scan has just made Windows
/// resolve them, so the lookup is cheap); everything else stays as a fallback.  No MAC configured => unchanged order.
pub fn order_by_mac(open: Vec<Ipv4Addr>, mac: &str, lookup: &dyn Fn(Ipv4Addr) -> Option<String>) -> Vec<Ipv4Addr> {
    if mac.is_empty() { return open; }
    let (mut first, rest): (Vec<_>, Vec<_>) = open.into_iter().partition(|ip| lookup(*ip).as_deref() == Some(mac));
    first.extend(rest);
    first
}

/// Find the plug among `hosts` (None if it is nowhere on the scanned subnets): MAC match first (fast), and EVERY
/// candidate is confirmed with the plug's device id + key before it is accepted.
pub fn locate(pc: &PlugCfg, hosts: &[Ipv4Addr], ver: Option<Version>, stop: &AtomicBool) -> Option<Ipv4Addr> {
    let open = scan_open(hosts, pc.port, Duration::from_millis(400), stop);
    order_by_mac(open, &pc.mac, &netwatch::arp_lookup).into_iter().find(|ip| identify(*ip, pc, ver))
}

// ───────────────────────────── alias (pure planning) ─────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AliasPlan {
    pub adapter: String,
    pub ip: Ipv4Addr,
    pub prefix: u8,
}

/// Plan a temporary secondary address.  Only when a real adapter is up WITH an address but none of its subnets contains
/// any configured plug IP (otherwise there is nothing to bridge).  `in_use` = "does something answer at this address".
pub fn alias_plan(ads: &[Adapter], plug_ips: &[Ipv4Addr], in_use: &dyn Fn(Ipv4Addr) -> bool) -> Option<AliasPlan> {
    let real: Vec<Adapter> = ads.iter().filter(|a| !is_virtual(&a.name)).cloned().collect();
    if netwatch::lan_ready(&real, plug_ips) != Readiness::NoSharedSubnet { return None; }
    let target = plug_ips.iter().find(|ip| ip.is_private())?;
    let mut cands: Vec<&Adapter> = real.iter().filter(|a| a.up && a.addrs.iter().any(|(ip, _)| netwatch::usable(*ip)) && netwatch::safe_name(&a.name)).collect();
    cands.sort_by_key(|a| !a.wifi);
    let ad = cands.first()?;
    let net = u32::from(*target) & mask(24);
    for host in [250u32, 249, 248, 247] {
        let ip = Ipv4Addr::from(net + host);
        if plug_ips.contains(&ip) || in_use(ip) { continue; }
        return Some(AliasPlan { adapter: ad.name.clone(), ip, prefix: 24 });
    }
    None
}

/// True if, ignoring the alias address itself, some real adapter is on a plug subnet (so the alias is no longer needed).
pub fn alias_obsolete(ads: &[Adapter], plug_ips: &[Ipv4Addr], alias: Ipv4Addr) -> bool {
    let real: Vec<Adapter> = ads.iter().filter(|a| !is_virtual(&a.name)).map(|a| Adapter { addrs: a.addrs.iter().filter(|(ip, _)| *ip != alias).cloned().collect(), ..a.clone() }).collect();
    netwatch::lan_ready(&real, plug_ips).is_ready()
}

#[cfg(test)]
mod tests {
    use super::*;
    fn ad(name: &str, wifi: bool, up: bool, addrs: &[(&str, u8)]) -> Adapter {
        Adapter { name: name.into(), wifi, up, addrs: addrs.iter().map(|(a, p)| (a.parse().unwrap(), *p)).collect() }
    }
    fn ips(v: &[&str]) -> Vec<Ipv4Addr> { v.iter().map(|s| s.parse().unwrap()).collect() }

    #[test]
    fn virtual_adapters_are_recognised() {
        assert!(is_virtual("VMware Network Adapter VMnet1") && is_virtual("vEthernet (WSL)") && is_virtual("Bluetooth Network Connection"));
        assert!(!is_virtual("Wi-Fi") && !is_virtual("Ethernet 2"));
    }
    #[test]
    fn scan_hosts_covers_the_subnet_and_skips_junk() {
        let h = scan_hosts(&[ad("Wi-Fi", true, true, &[("192.168.0.77", 24)]), ad("VMnet1", false, true, &[("192.168.5.1", 24)]), ad("Eth", false, true, &[("169.254.1.1", 16)]), ad("pub", false, true, &[("8.8.8.8", 24)])]);
        assert_eq!(h.len(), 253);
        assert!(h.contains(&"192.168.0.25".parse().unwrap()) && !h.contains(&"192.168.0.77".parse().unwrap()) && !h.contains(&"192.168.0.0".parse().unwrap()) && !h.contains(&"192.168.0.255".parse().unwrap()));
        assert!(!h.iter().any(|i| i.octets()[2] == 5), "virtual adapter ignored");
        assert_eq!(scan_hosts(&[ad("Wi-Fi", true, true, &[("10.1.2.3", 16)])]).len(), 253, "/16 is cut to the /24 around the laptop");
        assert!(scan_hosts(&[ad("Wi-Fi", true, true, &[("10.1.2.3", 32)])]).is_empty());
    }
    #[test]
    fn mac_matches_are_tried_first() {
        let o: Vec<Ipv4Addr> = ["192.168.0.5", "192.168.0.9", "192.168.0.20"].iter().map(|x| x.parse().unwrap()).collect();
        let lk = |ip: Ipv4Addr| Some(if ip.octets()[3] == 20 { "2c:b4:71:aa:83:f9".to_string() } else { "aa:aa:aa:aa:aa:aa".to_string() });
        let r = order_by_mac(o.clone(), "2c:b4:71:aa:83:f9", &lk);
        assert_eq!(r[0], "192.168.0.20".parse::<Ipv4Addr>().unwrap());
        assert_eq!(r.len(), 3, "non-matching hosts stay as a fallback (the key check decides)");
        assert_eq!(order_by_mac(o.clone(), "", &lk), o);
        assert_eq!(order_by_mac(o.clone(), "2c:b4:71:aa:83:f9", &|_| None), o);
    }

    #[test]
    fn alias_only_when_laptop_is_in_a_different_subnet() {
        let plugs = ips(&["192.168.1.25", "192.168.1.13"]);
        let none = |_: Ipv4Addr| false;
        let p = alias_plan(&[ad("Wi-Fi", true, true, &[("192.168.0.77", 24)])], &plugs, &none).unwrap();
        assert_eq!((p.adapter.as_str(), p.ip, p.prefix), ("Wi-Fi", "192.168.1.250".parse().unwrap(), 24));
        assert!(alias_plan(&[ad("Wi-Fi", true, true, &[("192.168.1.77", 24)])], &plugs, &none).is_none(), "already on the plug subnet");
        assert!(alias_plan(&[ad("Wi-Fi", true, true, &[])], &plugs, &none).is_none(), "no address yet: that is a DHCP wait, not a subnet mismatch");
        assert!(alias_plan(&[ad("Wi-Fi", true, false, &[("192.168.0.7", 24)])], &plugs, &none).is_none());
        // a VM adapter inside the plug subnet must not hide the mismatch
        assert!(alias_plan(&[ad("VMware VMnet8", false, true, &[("192.168.1.1", 24)]), ad("Wi-Fi", true, true, &[("192.168.0.77", 24)])], &plugs, &none).is_some());
        // skips addresses that answer; unsafe adapter names are never used
        let busy = |ip: Ipv4Addr| ip.octets()[3] == 250;
        assert_eq!(alias_plan(&[ad("Wi-Fi", true, true, &[("192.168.0.77", 24)])], &plugs, &busy).unwrap().ip, "192.168.1.249".parse::<Ipv4Addr>().unwrap());
        assert!(alias_plan(&[ad("Wi-Fi\" & calc", true, true, &[("192.168.0.77", 24)])], &plugs, &none).is_none());
        assert!(alias_plan(&[ad("Wi-Fi", true, true, &[("10.0.0.5", 24)])], &ips(&["8.8.8.8"]), &none).is_none(), "never for a non-private plug address");
    }
    #[test]
    fn alias_obsolete_when_a_real_address_appears() {
        let plugs = ips(&["192.168.1.25"]);
        let alias: Ipv4Addr = "192.168.1.250".parse().unwrap();
        assert!(!alias_obsolete(&[ad("Wi-Fi", true, true, &[("192.168.0.77", 24), ("192.168.1.250", 24)])], &plugs, alias));
        assert!(alias_obsolete(&[ad("Wi-Fi", true, true, &[("192.168.1.77", 24), ("192.168.1.250", 24)])], &plugs, alias));
    }
}
