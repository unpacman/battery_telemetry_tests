//! Fixed-width little-endian binary records (the on-disk telemetry format).
//!
//! Battery  (6 bytes,  `<IBB`):
//!   0..4  u32 timestamp (Unix seconds, UTC)
//!   4     u8  battery percent (0-100, 255 = unknown / no battery)
//!   5     u8  flags: bit0 AC online, bit1 charging, bit2 battery-saver,
//!                    bit3 percent-unknown, bits4-7 reserved (0)
//!
//! Plug     (16 bytes, `<IHHHIH`):
//!   0..4   u32 timestamp
//!   4..6   u16 voltage  in 0.1 V   (0xFFFF = offline / not measured)
//!   6..8   u16 current  in mA      (0xFFFF = offline / not measured)
//!   8..10  u16 power    in 0.1 W   (0xFFFF = offline / not measured)
//!   10..14 u32 energy   in Wh      (device counter; 0 if unsupported)
//!   14     u8  relay byte: bit0 relay ON, bit1 OFFLINE, bit2 NOT-METERED
//!                          (online but plug has no V/I/P datapoints), bits3-7 reserved
//!   15     u8  padding (always 0)
//!
//! The last two plug bytes are exactly the little-endian `u16` of the original
//! `<IHHHIH` layout, so files stay readable by the old Python decoder.

pub const BATT_LEN: usize = 6;
pub const PLUG_LEN: usize = 16;
pub const NA: u16 = 0xFFFF;

pub const BF_AC: u8 = 1 << 0;
pub const BF_CHARGING: u8 = 1 << 1;
pub const BF_SAVER: u8 = 1 << 2;
pub const BF_UNKNOWN: u8 = 1 << 3;

pub const PF_RELAY: u8 = 1 << 0;
pub const PF_OFFLINE: u8 = 1 << 1;
pub const PF_NOMETER: u8 = 1 << 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BatteryRec {
    pub ts: u32,
    pub pct: u8,
    pub flags: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlugRec {
    pub ts: u32,
    pub voltage_dv: u16,
    pub current_ma: u16,
    pub power_dw: u16,
    pub energy_wh: u32,
    pub flags: u8,
}

impl BatteryRec {
    pub fn encode(&self) -> [u8; BATT_LEN] {
        let t = self.ts.to_le_bytes();
        [t[0], t[1], t[2], t[3], self.pct, self.flags]
    }
    pub fn decode(b: &[u8]) -> Option<Self> {
        if b.len() < BATT_LEN {
            return None;
        }
        Some(Self { ts: u32::from_le_bytes([b[0], b[1], b[2], b[3]]), pct: b[4], flags: b[5] })
    }
    pub fn ac(&self) -> bool { self.flags & BF_AC != 0 }
    pub fn charging(&self) -> bool { self.flags & BF_CHARGING != 0 }
}

impl PlugRec {
    pub fn offline(ts: u32, relay_last: bool) -> Self {
        Self { ts, voltage_dv: NA, current_ma: NA, power_dw: NA, energy_wh: 0,
               flags: PF_OFFLINE | if relay_last { PF_RELAY } else { 0 } }
    }
    pub fn encode(&self) -> [u8; PLUG_LEN] {
        let mut o = [0u8; PLUG_LEN];
        o[0..4].copy_from_slice(&self.ts.to_le_bytes());
        o[4..6].copy_from_slice(&self.voltage_dv.to_le_bytes());
        o[6..8].copy_from_slice(&self.current_ma.to_le_bytes());
        o[8..10].copy_from_slice(&self.power_dw.to_le_bytes());
        o[10..14].copy_from_slice(&self.energy_wh.to_le_bytes());
        o[14] = self.flags;
        o[15] = 0;
        o
    }
    pub fn decode(b: &[u8]) -> Option<Self> {
        if b.len() < PLUG_LEN {
            return None;
        }
        Some(Self {
            ts: u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
            voltage_dv: u16::from_le_bytes([b[4], b[5]]),
            current_ma: u16::from_le_bytes([b[6], b[7]]),
            power_dw: u16::from_le_bytes([b[8], b[9]]),
            energy_wh: u32::from_le_bytes([b[10], b[11], b[12], b[13]]),
            flags: b[14],
        })
    }
    pub fn relay_on(&self) -> bool { self.flags & PF_RELAY != 0 }
    pub fn is_offline(&self) -> bool { self.flags & PF_OFFLINE != 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn battery_layout_is_6_bytes_le() {
        let r = BatteryRec { ts: 0x0102_0304, pct: 85, flags: BF_AC | BF_CHARGING };
        assert_eq!(r.encode(), [0x04, 0x03, 0x02, 0x01, 85, 0b11]);
        assert_eq!(BatteryRec::decode(&r.encode()), Some(r));
    }

    #[test]
    fn plug_layout_matches_python_struct_iHHHIH() {
        let r = PlugRec { ts: 1_794_000_000, voltage_dv: 2305, current_ma: 283, power_dw: 652,
                          energy_wh: 123_456, flags: PF_RELAY };
        let b = r.encode();
        assert_eq!(b.len(), 16);
        // Golden bytes from: struct.pack("<IHHHIH", 1794000000, 2305, 283, 652, 123456, 1)
        let golden: [u8; 16] = [0x80, 0x44, 0xEE, 0x6A, 0x01, 0x09, 0x1B, 0x01, 0x8C, 0x02,
                                0x40, 0xE2, 0x01, 0x00, 0x01, 0x00];
        assert_eq!(b, golden);
        assert_eq!(PlugRec::decode(&b), Some(r));
    }

    #[test]
    fn offline_sentinels() {
        let r = PlugRec::offline(5, true);
        let b = r.encode();
        assert_eq!(&b[4..10], &[0xFF; 6]);
        assert_eq!(b[14], PF_OFFLINE | PF_RELAY);
        assert!(r.is_offline() && r.relay_on());
    }

    #[test]
    fn short_buffers_rejected() {
        assert!(BatteryRec::decode(&[0; 5]).is_none());
        assert!(PlugRec::decode(&[0; 15]).is_none());
    }
}
