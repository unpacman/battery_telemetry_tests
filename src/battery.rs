//! Laptop battery via `GetSystemPowerStatus` (kernel32) — the same data the
//! taskbar battery icon uses.  One syscall, no allocations, no dependencies.

use crate::records::{BF_AC, BF_CHARGING, BF_SAVER, BF_UNKNOWN};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BatteryStatus {
    /// 0..=100, or 255 when Windows cannot tell / there is no battery.
    pub pct: u8,
    pub ac: bool,
    pub charging: bool,
    pub saver: bool,
}

impl BatteryStatus {
    pub fn unknown(&self) -> bool {
        self.pct > 100
    }
    /// Status byte stored in the 6-byte battery record.
    pub fn flags(&self) -> u8 {
        (if self.ac { BF_AC } else { 0 })
            | (if self.charging { BF_CHARGING } else { 0 })
            | (if self.saver { BF_SAVER } else { 0 })
            | (if self.unknown() { BF_UNKNOWN } else { 0 })
    }
}

/// Pure mapping from the raw SYSTEM_POWER_STATUS fields (unit-testable).
///
/// * `ac_line`  : 0 offline, 1 online, 255 unknown
/// * `flag`     : bit0 high, bit1 low, bit2 critical, bit3 charging, bit7 no battery, 255 unknown
/// * `life_pct` : 0..=100 or 255 unknown
/// * `saver`    : SystemStatusFlag (1 = Battery Saver on)
pub fn map_status(ac_line: u8, flag: u8, life_pct: u8, saver: u8) -> BatteryStatus {
    let no_battery = flag == 255 || flag & 128 != 0;
    BatteryStatus {
        pct: if no_battery { 255 } else { life_pct },
        ac: ac_line == 1,
        charging: !no_battery && flag != 255 && flag & 8 != 0,
        saver: saver & 1 != 0,
    }
}

#[cfg(windows)]
pub fn read() -> Option<BatteryStatus> {
    use windows_sys::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
    unsafe {
        let mut s: SYSTEM_POWER_STATUS = std::mem::zeroed();
        if GetSystemPowerStatus(&mut s) == 0 {
            return None;
        }
        Some(map_status(s.ACLineStatus, s.BatteryFlag, s.BatteryLifePercent, s.SystemStatusFlag))
    }
}

/// Test/development source for non-Windows builds: `BT_MOCK_BATTERY` points to a
/// text file containing `pct ac charging saver`, e.g. `42 1 1 0`.
#[cfg(not(windows))]
pub fn read() -> Option<BatteryStatus> {
    let path = std::env::var("BT_MOCK_BATTERY").ok()?;
    let text = std::fs::read_to_string(path).ok()?;
    let v: Vec<u32> = text.split_whitespace().filter_map(|t| t.parse().ok()).collect();
    if v.len() < 2 {
        return None;
    }
    Some(BatteryStatus {
        pct: v[0].min(255) as u8,
        ac: v[1] != 0,
        charging: v.get(2).copied().unwrap_or(0) != 0,
        saver: v.get(3).copied().unwrap_or(0) != 0,
    })
}


// ───────────────────────── detailed battery data (rate, voltage, capacity, health) ─────────────────────────
//
// `GetSystemPowerStatus` only knows the percentage.  The mAh charge/discharge rate, voltage, capacity and
// cycle count come from the battery *driver*: open the battery device interface and ask it with
// IOCTL_BATTERY_QUERY_TAG / _INFORMATION / _STATUS (the same calls `powercfg /batteryreport` uses).
// Works for SYSTEM and normal users, no admin needed.  Every failure simply yields `None`; the rest of the
// program keeps working without the extra numbers.

pub use crate::status::BattDetail;

#[cfg(windows)]
pub fn read_detail() -> Option<BattDetail> {
    use windows_sys::Win32::Devices::DeviceAndDriverInstallation::*;
    use windows_sys::Win32::Foundation::*;
    use windows_sys::Win32::Storage::FileSystem::{CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING};
    use windows_sys::Win32::System::Power::*;
    use windows_sys::Win32::System::IO::DeviceIoControl;
    unsafe {
        let hdev = SetupDiGetClassDevsW(&GUID_DEVICE_BATTERY, std::ptr::null(), std::ptr::null_mut(), DIGCF_PRESENT | DIGCF_DEVICEINTERFACE);
        if hdev as isize == -1 || hdev as isize == 0 {
            return None;
        }
        let mut total = BattDetail::default();
        let mut found = false;
        let (mut rate, mut cap, mut full, mut design, mut cycles) = (0i64, 0u64, 0u64, 0u64, 0u64);
        let (mut have_rate, mut have_cap, mut have_full, mut have_design, mut have_cycles) = (false, false, false, false, false);
        for idx in 0..4u32 {
            let mut did: SP_DEVICE_INTERFACE_DATA = std::mem::zeroed();
            did.cbSize = std::mem::size_of::<SP_DEVICE_INTERFACE_DATA>() as u32;
            if SetupDiEnumDeviceInterfaces(hdev, std::ptr::null(), &GUID_DEVICE_BATTERY, idx, &mut did) == 0 {
                break;
            }
            let mut need = 0u32;
            SetupDiGetDeviceInterfaceDetailW(hdev, &did, std::ptr::null_mut(), 0, &mut need, std::ptr::null_mut());
            if need < 8 || need > 4096 {
                continue;
            }
            let mut buf = vec![0u8; need as usize + 8];
            let detail = buf.as_mut_ptr() as *mut SP_DEVICE_INTERFACE_DETAIL_DATA_W;
            // cbSize is the size of the fixed part of the struct (8 on x64, 6 on x86), not of the buffer
            (*detail).cbSize = if cfg!(target_pointer_width = "64") { 8 } else { 6 };
            if SetupDiGetDeviceInterfaceDetailW(hdev, &did, detail, need, &mut need, std::ptr::null_mut()) == 0 {
                continue;
            }
            let path = std::ptr::addr_of!((*detail).DevicePath) as *const u16;
            let h = CreateFileW(path, GENERIC_READ | GENERIC_WRITE, FILE_SHARE_READ | FILE_SHARE_WRITE, std::ptr::null(), OPEN_EXISTING, FILE_ATTRIBUTE_NORMAL, std::ptr::null_mut());
            if h as isize == -1 || h.is_null() {
                continue;
            }
            let mut ret = 0u32;
            let mut tag = 0u32;
            let wait = 0u32;
            let ok = DeviceIoControl(h, IOCTL_BATTERY_QUERY_TAG, &wait as *const u32 as *const _, 4, &mut tag as *mut u32 as *mut _, 4, &mut ret, std::ptr::null_mut()) != 0 && tag != 0;
            if ok {
                found = true;
                // static information: capacities and cycle count
                let q = BATTERY_QUERY_INFORMATION { BatteryTag: tag, InformationLevel: BatteryInformation, AtRate: 0 };
                let mut bi: BATTERY_INFORMATION = std::mem::zeroed();
                if DeviceIoControl(h, IOCTL_BATTERY_QUERY_INFORMATION, &q as *const _ as *const _, std::mem::size_of::<BATTERY_QUERY_INFORMATION>() as u32,
                    &mut bi as *mut _ as *mut _, std::mem::size_of::<BATTERY_INFORMATION>() as u32, &mut ret, std::ptr::null_mut()) != 0 {
                    if bi.DesignedCapacity != 0 && bi.DesignedCapacity < 0x7FFF_FFFF { design += bi.DesignedCapacity as u64; have_design = true; }
                    if bi.FullChargedCapacity != 0 && bi.FullChargedCapacity < 0x7FFF_FFFF { full += bi.FullChargedCapacity as u64; have_full = true; }
                    if bi.CycleCount != 0 { cycles = cycles.max(bi.CycleCount as u64); have_cycles = true; }
                }
                // dynamic status: remaining capacity, voltage, rate
                let ws = BATTERY_WAIT_STATUS { BatteryTag: tag, Timeout: 0, PowerState: 0, LowCapacity: 0, HighCapacity: 0 };
                let mut bs: BATTERY_STATUS = std::mem::zeroed();
                if DeviceIoControl(h, IOCTL_BATTERY_QUERY_STATUS, &ws as *const _ as *const _, std::mem::size_of::<BATTERY_WAIT_STATUS>() as u32,
                    &mut bs as *mut _ as *mut _, std::mem::size_of::<BATTERY_STATUS>() as u32, &mut ret, std::ptr::null_mut()) != 0 {
                    if bs.Capacity != BATTERY_UNKNOWN_CAPACITY_U32 && bs.Capacity < 0x7FFF_FFFF { cap += bs.Capacity as u64; have_cap = true; }
                    if bs.Voltage != 0xFFFF_FFFF && bs.Voltage > 0 && total.voltage_mv.is_none() { total.voltage_mv = Some(bs.Voltage); }
                    if bs.Rate as u32 != BATTERY_UNKNOWN_RATE { rate += bs.Rate as i64; have_rate = true; }
                }
            }
            CloseHandle(h);
        }
        SetupDiDestroyDeviceInfoList(hdev);
        if !found {
            return None;
        }
        total.rate_mw = if have_rate { Some(rate.clamp(-500_000, 500_000) as i32) } else { None };
        total.cap_mwh = if have_cap { Some(cap.min(10_000_000) as u32) } else { None };
        total.full_mwh = if have_full { Some(full.min(10_000_000) as u32) } else { None };
        total.design_mwh = if have_design { Some(design.min(10_000_000) as u32) } else { None };
        total.cycles = if have_cycles { Some(cycles.min(100_000) as u32) } else { None };
        Some(total)
    }
}

#[cfg(windows)]
const BATTERY_UNKNOWN_CAPACITY_U32: u32 = 0xFFFF_FFFF;

/// Test/development source for non-Windows builds: `BT_MOCK_BATT_DETAIL` points to a text file
/// `rate_mw voltage_mv cap_mwh full_mwh design_mwh cycles` (e.g. `18200 12100 32000 41000 50000 212`).
#[cfg(not(windows))]
pub fn read_detail() -> Option<BattDetail> {
    let text = std::fs::read_to_string(std::env::var("BT_MOCK_BATT_DETAIL").ok()?).ok()?;
    let v: Vec<i64> = text.split_whitespace().filter_map(|t| t.parse().ok()).collect();
    if v.len() < 6 {
        return None;
    }
    Some(BattDetail { rate_mw: Some(v[0] as i32), voltage_mv: Some(v[1] as u32), cap_mwh: Some(v[2] as u32), full_mwh: Some(v[3] as u32), design_mwh: Some(v[4] as u32), cycles: Some(v[5] as u32) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn charging_bit_is_bit3_of_flag() {
        let s = map_status(1, 8, 55, 0);
        assert!(s.ac && s.charging && !s.saver && s.pct == 55);
        assert_eq!(s.flags(), BF_AC | BF_CHARGING);
    }

    #[test]
    fn on_battery_with_saver() {
        let s = map_status(0, 1, 20, 1);
        assert!(!s.ac && !s.charging && s.saver);
        assert_eq!(s.flags(), BF_SAVER);
    }

    #[test]
    fn no_battery_or_unknown() {
        let s = map_status(1, 128, 255, 0);
        assert!(s.unknown() && !s.charging);
        assert_eq!(s.flags(), BF_AC | BF_UNKNOWN);
        let s = map_status(255, 255, 255, 0);
        assert!(s.unknown() && !s.ac);
    }

    #[test]
    fn full_and_plugged_is_not_charging() {
        // Windows reports flag=1 (high) when full & plugged: AC yes, charging no.
        let s = map_status(1, 1, 100, 0);
        assert!(s.ac && !s.charging && s.pct == 100);
    }

    #[test]
    fn detail_math() {
        let d = BattDetail { rate_mw: Some(-18_200), voltage_mv: Some(12_100), cap_mwh: Some(30_000), full_mwh: Some(40_000), design_mwh: Some(50_000), cycles: Some(1) };
        assert_eq!(d.rate_mah(), Some(-1504)); // 18.2 W at 12.1 V = 1.504 A
        assert_eq!(d.health_pct(), Some(80));
        assert_eq!(d.full_mah(), Some(3306)); // 40 Wh / 12.1 V = 3305.8 mAh
        assert_eq!(d.eta_minutes(false), Some(99)); // 30 Wh / 18.2 W = 1.65 h
        assert_eq!(d.eta_minutes(true), None, "charging ETA needs a positive rate");
        let c = BattDetail { rate_mw: Some(20_000), ..d };
        assert_eq!(c.eta_minutes(true), Some(30)); // 10 Wh to full at 20 W
        assert_eq!(BattDetail { voltage_mv: Some(0), ..d }.rate_mah(), None);
        assert_eq!(BattDetail::default().health_pct(), None);
    }
}
