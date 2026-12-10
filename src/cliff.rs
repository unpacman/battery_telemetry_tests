//! GAUGE-CLIFF GUARD.
//!
//! Some laptop batteries report a percentage that is far too high after being held at 100 % for a long time
//! (float charging): the reading then "falls off a cliff" - e.g. 20 % -> 6 % within a few minutes, usually across a
//! sleep - so the configured trigger levels (15 % / 5 %) are jumped over and Windows hibernates first.
//!
//! This module notices such an unexplained drop while on battery power and returns a SAFETY MARGIN (in percentage
//! points) that the engine adds to the "turn on" and emergency levels until AC power returns.  Pure logic, no I/O.

/// A drop smaller than this (points) is never a cliff.
pub const MIN_DROP: i32 = 5;
/// A drop across a sleep/hibernate this big is a cliff (a suspended laptop drains ~nothing).
pub const MIN_SUSPEND_DROP: i32 = 4;
/// Normal discharge allowance: points per minute (this laptop: ~1.6; 2.5 leaves margin).
pub const MAX_NORMAL_PER_MIN: f64 = 2.5;
/// Largest margin ever applied.
pub const MAX_MARGIN: u8 = 15;
/// A remembered margin is dropped after this many days without a cliff.
pub const LEARNED_MAX_AGE_DAYS: u64 = 21;

#[derive(Debug, Default, Clone)]
pub struct Cliff {
    last: Option<(u64, u8, bool)>, // (unix, pct, ac)
    /// margin in force now
    margin: u8,
    /// margin remembered across charge cycles (and restarts: engine persists it); fades by 2 per clean cycle
    learned: u8,
    cycle_cliff: bool,
}

impl Cliff {
    pub fn with_learned(learned: u8) -> Cliff { Cliff { margin: learned.min(MAX_MARGIN), learned: learned.min(MAX_MARGIN), ..Default::default() } }
    pub fn margin(&self) -> u8 { self.margin }
    pub fn learned(&self) -> u8 { self.learned }

    fn raise(&mut self, drop: i32, extra: i32) -> Option<(u8, u8)> {
        let m = (drop + extra).clamp(0, MAX_MARGIN as i32) as u8;
        self.cycle_cliff = true;
        self.learned = self.learned.max(m);
        if m > self.margin {
            self.margin = m;
            return Some((drop.min(255) as u8, m));
        }
        None
    }

    /// Percentage before sleep/hibernate vs. the first reading after it, on battery power (the engine passes the
    /// saved pre-suspend value).  Returns `Some((drop, new_margin))` for a cliff.
    pub fn observe_suspend(&mut self, before: u8, after: u8) -> Option<(u8, u8)> {
        let drop = before as i32 - after as i32;
        if drop >= MIN_SUSPEND_DROP { self.raise(drop, 2) } else { None }
    }

    /// Feed every valid battery sample.  Returns `Some((drop, new_margin))` when a cliff was just detected.
    pub fn observe(&mut self, now: u64, pct: u8, ac: bool) -> Option<(u8, u8)> {
        let prev = self.last.replace((now, pct, ac));
        if ac {
            if matches!(prev, Some((_, _, false))) {
                // a discharge cycle just ended: a clean one lets the remembered margin fade
                if !self.cycle_cliff { self.learned = self.learned.saturating_sub(2); }
                self.cycle_cliff = false;
            }
            self.margin = self.learned; // never below what was learned
            return None;
        }
        let (t0, p0, ac0) = prev?;
        if ac0 || pct >= p0 { return None; }
        let drop = (p0 - pct) as i32;
        let mins = now.saturating_sub(t0) as f64 / 60.0;
        let normal = (mins * MAX_NORMAL_PER_MIN).ceil() as i32 + 1;
        if drop >= MIN_DROP && drop > normal { self.raise(drop, 0) } else { None }
    }
}

/// Levels actually used by the decision logic: (turn_on_below, emergency_below).
pub fn effective(on_below: u8, off_above: u8, emergency: u8, margin: u8) -> (u8, u8) {
    if margin == 0 { return (on_below, emergency); }
    let on = on_below.saturating_add(margin).min(off_above.saturating_sub(5)).max(on_below);
    let em = if emergency == 0 { 0 } else { emergency.saturating_add(margin / 2).min(on.saturating_sub(1)).max(emergency) };
    (on, em)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn normal_discharge_is_not_a_cliff() {
        let mut c = Cliff::default();
        let mut pct = 60u8;
        for i in 0..40 { assert!(c.observe(1000 + i * 330, pct, false).is_none()); pct = pct.saturating_sub(8); if pct < 10 { pct = 60; } }
        assert_eq!(c.margin(), 0);
    }
    #[test]
    fn in_session_cliff_then_ac_keeps_the_learned_margin() {
        let mut c = Cliff::default();
        assert!(c.observe(0, 20, false).is_none());
        assert_eq!(c.observe(221, 6, false), Some((14, 14)));
        assert_eq!(effective(15, 75, 5, 14), (29, 12));
        c.observe(300, 8, true);
        assert_eq!(c.margin(), 14, "remembered after the charger comes back");
        // clean cycles fade it by 2 each
        for k in 0..3u64 { c.observe(400 + k * 1000, 70, false); c.observe(900 + k * 1000, 66, false); c.observe(1000 + k * 1000, 66, true); }
        assert_eq!(c.learned(), 8);
    }
    #[test]
    fn hibernate_snap_is_detected_even_after_hours() {
        let mut c = Cliff::default();
        assert_eq!(c.observe_suspend(24, 7), Some((17, 15)), "capped at MAX_MARGIN");
        assert_eq!(c.margin(), 15);
        assert!(Cliff::default().observe_suspend(34, 32).is_none(), "1-3 points across a hibernate is normal");
        assert_eq!(Cliff::with_learned(40).margin(), MAX_MARGIN);
    }
    #[test]
    fn effective_is_clamped() {
        assert_eq!(effective(15, 75, 5, 0), (15, 5));
        assert_eq!(effective(15, 20, 5, 10), (15, 10)); // never reaches the OFF level
        assert_eq!(effective(70, 75, 0, 10), (70, 0));
        assert_eq!(effective(15, 75, 5, 15), (30, 12));
    }
}
