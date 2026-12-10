//! Plug-level operations on top of the raw Tuya client: turning DPS into
//! telemetry records, switching with read-back verification, and the
//! "turn OFF right now" fast path used when Windows is about to sleep.

use crate::config::{ChargeCfg, PlugCfg, ProtoSetting};
use crate::records::*;
use crate::tuya::{Device, Dps, TuyaError, Version};
use crate::{log_debug, log_info, log_warn};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Reading {
    pub relay: Option<bool>,
    pub voltage_dv: Option<u16>,
    pub current_ma: Option<u16>,
    pub power_dw: Option<u16>,
    pub energy_wh: Option<u32>,
}

impl Reading {
    pub fn metered(&self) -> bool {
        self.voltage_dv.is_some() || self.current_ma.is_some() || self.power_dw.is_some()
    }
}

/// Convert a Tuya integer datapoint with decimal `scale` (value = raw / 10^scale)
/// into 0.1-unit steps (what the record stores).  Clamped below the 0xFFFF sentinel.
pub fn to_deci(raw: i64, scale: u32) -> u16 {
    let v: i128 = if scale <= 1 {
        raw as i128 * 10i128.pow(1 - scale)
    } else {
        raw as i128 / 10i128.pow(scale - 1)
    };
    v.clamp(0, 0xFFFE) as u16
}

pub fn reading_from_dps(cfg: &PlugCfg, dps: &Dps) -> Reading {
    Reading {
        relay: dps.get_bool(&cfg.dp_switch),
        voltage_dv: dps.get_i64(&cfg.dp_voltage).map(|r| to_deci(r, cfg.voltage_scale)),
        current_ma: dps.get_i64(&cfg.dp_current).map(|r| r.clamp(0, 0xFFFE) as u16),
        power_dw: dps.get_i64(&cfg.dp_power).map(|r| to_deci(r, cfg.power_scale)),
        energy_wh: dps.get_i64(&cfg.dp_energy).map(|r| r.clamp(0, u32::MAX as i64) as u32),
    }
}

/// Build the on-disk record.  `last_relay` is used only if the plug did not
/// report its switch DP.
pub fn record_from_reading(ts: u32, r: &Reading, last_relay: bool) -> PlugRec {
    let relay = r.relay.unwrap_or(last_relay);
    let metered = r.metered();
    PlugRec {
        ts,
        voltage_dv: r.voltage_dv.unwrap_or(NA),
        current_ma: r.current_ma.unwrap_or(NA),
        power_dw: r.power_dw.unwrap_or(NA),
        energy_wh: r.energy_wh.unwrap_or(0),
        flags: (if relay { PF_RELAY } else { 0 }) | (if metered { 0 } else { PF_NOMETER }),
    }
}

pub fn version_of(setting: &ProtoSetting) -> Option<Version> {
    match setting {
        ProtoSetting::V33 => Some(Version::V33),
        ProtoSetting::V34 => Some(Version::V34),
        ProtoSetting::V35 => Some(Version::V35),
        ProtoSetting::Auto => None,
    }
}

pub fn device_for(cfg: &PlugCfg, ver: Version) -> Result<Device, String> {
    Device::new(&cfg.ip, cfg.port, &cfg.device_id, &cfg.local_key, ver, Duration::from_millis(cfg.timeout_ms))
}

/// Interruptible sleep: returns true if the full duration elapsed, false if `stop` was raised.
pub fn sleep_unless(stop: &AtomicBool, d: Duration) -> bool {
    let end = std::time::Instant::now() + d;
    while std::time::Instant::now() < end {
        if stop.load(Ordering::Relaxed) {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100).min(end.saturating_duration_since(std::time::Instant::now())));
    }
    !stop.load(Ordering::Relaxed)
}

/// RACE GUARD: one command at a time per plug.  The engine's switch thread and the suspend handler
/// (UI thread) could otherwise send opposite commands concurrently and leave the relay in either state.
static CMD_LOCK: [std::sync::Mutex<()>; 2] = [std::sync::Mutex::new(()), std::sync::Mutex::new(())];

fn lock_plug(index: u8) -> std::sync::MutexGuard<'static, ()> {
    CMD_LOCK[(index as usize - 1).min(1)].lock().unwrap_or_else(|e| e.into_inner())
}

/// Send ON/OFF with retries and read-back verification on a *fresh* connection
/// (same strategy as battery_guard.py `set_plug`).  Returns the attempt number that verified.
/// How long one switch command keeps waiting for a network that is down (resume from sleep) before giving up.
pub const NET_WAIT_SECS: u64 = 60;

/// True when the error text says the OS has no usable network right now (not that the plug misbehaved):
/// WSAENETDOWN 10050, WSAENETUNREACH 10051, WSAEHOSTUNREACH 10065, or the English texts.
pub fn is_net_down(e: &str) -> bool {
    ["os error 10050", "os error 10051", "os error 10065", "unreachable network", "network is down", "network is unreachable"]
        .iter().any(|m| e.to_ascii_lowercase().contains(m))
}

pub fn set_and_verify(
    dev: &Device,
    pc: &PlugCfg,
    want_on: bool,
    ch: &ChargeCfg,
    emergency: bool,
    stop: &AtomicBool,
) -> Result<u32, String> {
    let action = if want_on { "ON" } else { "OFF" };
    let prefix = if emergency { "EMERGENCY " } else { "" };
    let budget = Duration::from_millis(ch.command_timeout_ms);
    let mut last_err = String::from("no attempt made");
    // NETWORK-DOWN is not a plug failure: right after resume Windows answers "unreachable network" (os error 10051)
    // for ~20 s.  Such attempts do not count against `retry_attempts`; we wait (bounded) for the network instead.
    let net_deadline = std::time::Instant::now() + Duration::from_secs(NET_WAIT_SECS);
    let mut attempt = 0u32;
    while attempt < ch.retry_attempts {
        attempt += 1;
        if stop.load(Ordering::Relaxed) {
            return Err("shutdown requested".into());
        }
        // Held for the command + verify of ONE attempt (not across the retry sleep).
        let guard = lock_plug(pc.index);
        let sent = dev.set_switch(&pc.dp_switch, want_on, budget);
        match sent {
            Ok(()) | Err(TuyaError::Timeout) => {
                // A missing ack is not fatal: verify by reading back.
                if !sleep_unless(stop, Duration::from_secs(ch.verify_delay_secs)) {
                    return Err("shutdown requested".into());
                }
                match dev.status(budget) {
                    Ok(dps) => {
                        let actual = dps.get_bool(&pc.dp_switch);
                        if actual == Some(want_on) {
                            log_info!("{prefix}Plug {} confirmed {action} (attempt {attempt})", pc.index);
                            return Ok(attempt);
                        }
                        last_err = format!("state reads {actual:?} after command");
                        log_warn!("[BT-C202] {prefix}Plug {} command {action} sent but state reads {:?} (attempt {attempt})", pc.index, actual);
                    }
                    Err(e) => {
                        last_err = format!("verify failed: {e}");
                        log_warn!("{prefix}Plug {} verify after {action} failed (attempt {attempt}): {e}", pc.index);
                    }
                }
            }
            Err(e) => {
                last_err = e.to_string();
                log_warn!("{prefix}Plug {} command {action} failed (attempt {attempt}/{}): {e}", pc.index, ch.retry_attempts);
            }
        }
        drop(guard);
        if is_net_down(&last_err) && std::time::Instant::now() < net_deadline {
            log_info!("{prefix}Plug {}: network not ready yet - waiting instead of counting this as a failed attempt", pc.index);
            attempt -= 1;
            if !sleep_unless(stop, Duration::from_secs(3)) {
                return Err("shutdown requested".into());
            }
            continue;
        }
        if attempt < ch.retry_attempts && !sleep_unless(stop, Duration::from_secs(ch.retry_delay_secs)) {
            return Err("shutdown requested".into());
        }
    }
    Err(last_err)
}

/// Single-attempt OFF for the suspend notification (Windows only grants a few seconds).
pub fn quick_off(dev: &Device, pc: &PlugCfg, budget: Duration) -> Result<(), TuyaError> {
    // Wait for an in-flight switch for at most half the budget, then go ahead regardless: during
    // suspend, "OFF now" beats strict serialisation.
    let start = std::time::Instant::now();
    let _g = loop {
        match CMD_LOCK[(pc.index as usize - 1).min(1)].try_lock() {
            Ok(g) => break Some(g),
            Err(std::sync::TryLockError::Poisoned(e)) => break Some(e.into_inner()),
            Err(_) if start.elapsed() < budget / 2 => std::thread::sleep(Duration::from_millis(40)),
            Err(_) => break None,
        }
    };
    let r = dev.set_switch(&pc.dp_switch, false, budget.saturating_sub(start.elapsed()).max(Duration::from_millis(500)));
    log_debug!("quick_off plug {} -> {:?}", pc.index, r);
    r
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use std::path::Path;

    #[test]
    fn scale_conversion() {
        assert_eq!(to_deci(652, 1), 652); // already deci-units
        assert_eq!(to_deci(65, 0), 650); // whole units -> deci
        assert_eq!(to_deci(6520, 2), 652); // centi -> deci
        assert_eq!(to_deci(-5, 1), 0);
        assert_eq!(to_deci(1_000_000, 1), 0xFFFE); // clamped below sentinel
    }

    fn cfg() -> PlugCfg {
        Config::from_text("[SMART_PLUG_1]\nenabled=true\n", Path::new("c.ini")).unwrap().plugs[0].clone()
    }

    #[test]
    fn dps_to_record_metered() {
        let dps: Dps = Dps(serde_json::from_str(r#"{"1":true,"17":1234,"18":283,"19":652,"20":2305}"#).unwrap());
        let r = reading_from_dps(&cfg(), &dps);
        assert_eq!(r.relay, Some(true));
        let rec = record_from_reading(100, &r, false);
        assert_eq!((rec.voltage_dv, rec.current_ma, rec.power_dw, rec.energy_wh), (2305, 283, 652, 1234));
        assert_eq!(rec.flags, PF_RELAY);
    }

    #[test]
    fn dps_without_metering_is_flagged_not_offline() {
        let dps: Dps = Dps(serde_json::from_str(r#"{"1":false}"#).unwrap());
        let r = reading_from_dps(&cfg(), &dps);
        let rec = record_from_reading(100, &r, true);
        assert_eq!(rec.power_dw, NA);
        assert_eq!(rec.flags, PF_NOMETER); // relay OFF, online, not metered
        assert!(!rec.is_offline());
    }
}

#[cfg(test)]
mod net_tests {
    use super::*;
    #[test]
    fn net_down_detection() {
        assert!(is_net_down("[BT-P101] network error: A socket operation was attempted to an unreachable network. (os error 10051)"));
        assert!(is_net_down("x (os error 10065)"));
        assert!(!is_net_down("[BT-P102] timed out"));
        assert!(!is_net_down("state reads Some(false) after command"));
    }
}
