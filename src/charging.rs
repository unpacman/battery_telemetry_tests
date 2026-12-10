//! Smart-charging decision logic — a pure, fully unit-tested port of the proven
//! `battery_guard.py` control loop.
//!
//!   battery ≤ turn_on_below  → plug ON   (charge)
//!   battery ≥ turn_off_above → plug OFF  (stop)
//!   in between               → keep whatever the plug is doing (deadband)
//!
//! Extras carried over from the original:
//!   * EMERGENCY: battery ≤ emergency_on_below and plug confirmed OFF → force ON,
//!     bypass the debounce timer.
//!   * DEBOUNCE : never switch twice within `min_switch` (relay protection).
//!   * POST-WAKE BYPASS: the first decision after resume ignores the debounce.
//!   * EXTERNAL CHANGE detection (Smart Life app / physical button): reported,
//!     then simply re-enforced by the normal rules.
//!
//! This module performs no I/O and reads no clock: the caller passes `now`.

use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy)]
pub struct Params {
    pub on_below: u8,
    pub off_above: u8,
    pub emergency_below: u8, // 0 = disabled
    pub min_switch: Duration,
}

#[derive(Debug, Default, Clone)]
pub struct ChargerState {
    pub last_switch: Option<Instant>,
    pub last_commanded: Option<bool>,
    pub bypass_debounce: bool,
    /// Consecutive failed switch attempts (reset on success). Drives the retry backoff so a
    /// plug that acks but never obeys (or is unreachable) is not hammered every cycle.
    pub fails: u32,
    pub last_fail: Option<Instant>,
}

impl ChargerState {
    pub fn record_success(&mut self, now: Instant, want_on: bool) {
        self.last_switch = Some(now);
        self.last_commanded = Some(want_on);
        self.fails = 0;
        self.last_fail = None;
    }
    pub fn record_failure(&mut self, now: Instant) {
        self.fails = self.fails.saturating_add(1);
        self.last_fail = Some(now);
    }
}

/// Backoff after `fails` consecutive failures: normal = min_switch*2^(n-1) capped at 600 s;
/// emergency = 5 s*2^(n-1) capped at 60 s (we still keep trying, just not in a storm).
pub fn backoff(fails: u32, emergency: bool, min_switch: Duration) -> Duration {
    if fails == 0 { return Duration::ZERO; }
    let pow = 1u32 << (fails - 1).min(10);
    if emergency {
        Duration::from_secs((5u64 * pow as u64).min(60))
    } else {
        (min_switch.max(Duration::from_secs(1)) * pow).min(Duration::from_secs(600))
    }
}

fn in_backoff(st: &ChargerState, now: Instant, emergency: bool, p: &Params) -> Option<u64> {
    let t = st.last_fail?;
    let elapsed = now.saturating_duration_since(t);
    (elapsed < backoff(st.fails, emergency, p.min_switch)).then(|| elapsed.as_secs())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    Idle,
    Switch { want_on: bool, emergency: bool, bypassed: bool, reason: String },
    Debounced { want_on: bool, elapsed_secs: u64, reason: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    /// (actual state, state we last commanded) when they disagree.
    pub external_change: Option<(bool, bool)>,
    pub decision: Decision,
}

pub fn decide(pct: u8, plug: Option<bool>, now: Instant, st: &mut ChargerState, p: &Params) -> Outcome {
    let state_str = match plug {
        Some(true) => "ON",
        Some(false) => "OFF",
        None => "UNKNOWN",
    };

    let external_change = match (plug, st.last_commanded) {
        (Some(actual), Some(cmd)) if actual != cmd => Some((actual, cmd)),
        _ => None,
    };
    // ADOPT what we observed: report a disagreement once, then treat the actual state as the new baseline.
    // (Before 2.2.1 `last_commanded` was never refreshed, so every poll repeated the warning forever, e.g. after a
    // manual-hold release or after the plug was switched by the pre-sleep OFF.)  Control is unchanged: the rules below
    // compare the battery with the limits and the ACTUAL plug state, never with `last_commanded`.
    if let Some((actual, _)) = external_change {
        st.last_commanded = Some(actual);
    }

    // ── Emergency ────────────────────────────────────────────────────────────
    if p.emergency_below > 0 && pct <= p.emergency_below && plug == Some(false) {
        st.bypass_debounce = false;
        if let Some(el) = in_backoff(st, now, true, p) {
            return Outcome { external_change, decision: Decision::Debounced { want_on: true, elapsed_secs: el,
                reason: format!("EMERGENCY retry backoff after {} failed attempt(s)", st.fails) } };
        }
        return Outcome {
            external_change,
            decision: Decision::Switch {
                want_on: true,
                emergency: true,
                bypassed: true,
                reason: format!("EMERGENCY: battery {pct}% ≤ {}% and plug is OFF", p.emergency_below),
            },
        };
    }

    // ── Hysteresis ───────────────────────────────────────────────────────────
    let (desired, reason): (Option<bool>, String) = if pct <= p.on_below {
        (Some(true), format!("battery {pct}% ≤ {}% → start charging", p.on_below))
    } else if pct >= p.off_above {
        (Some(false), format!("battery {pct}% ≥ {}% → stop charging", p.off_above))
    } else {
        (plug, format!("battery {pct}% in deadband ({}%–{}%) — maintaining plug {state_str}", p.on_below, p.off_above))
    };

    let Some(want) = desired else {
        return Outcome { external_change, decision: Decision::Idle };
    };

    if Some(want) == plug {
        if st.bypass_debounce {
            st.bypass_debounce = false; // post-wake check satisfied, nothing to do
        }
        return Outcome { external_change, decision: Decision::Idle };
    }

    // A switch is needed.
    if let Some(el) = in_backoff(st, now, false, p) {
        st.bypass_debounce = false;
        return Outcome { external_change, decision: Decision::Debounced { want_on: want, elapsed_secs: el,
            reason: format!("{reason} (retry backoff after {} failed attempt(s))", st.fails) } };
    }
    if st.bypass_debounce {
        st.bypass_debounce = false;
        return Outcome { external_change, decision: Decision::Switch { want_on: want, emergency: false, bypassed: true, reason } };
    }
    if let Some(t) = st.last_switch {
        let elapsed = now.saturating_duration_since(t);
        if elapsed < p.min_switch {
            return Outcome {
                external_change,
                decision: Decision::Debounced { want_on: want, elapsed_secs: elapsed.as_secs(), reason },
            };
        }
    }
    Outcome { external_change, decision: Decision::Switch { want_on: want, emergency: false, bypassed: false, reason } }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn external_change_is_reported_once_then_adopted() {
        let p = Params { on_below: 15, off_above: 75, emergency_below: 5, min_switch: Duration::from_secs(60) };
        let mut st = ChargerState::default();
        st.last_commanded = Some(false);
        let t0 = Instant::now();
        assert!(decide(50, Some(true), t0, &mut st, &p).external_change.is_some());
        assert!(decide(50, Some(true), t0, &mut st, &p).external_change.is_none());
        assert_eq!(st.last_commanded, Some(true));
    }

    fn params() -> Params {
        Params { on_below: 15, off_above: 75, emergency_below: 5, min_switch: Duration::from_secs(60) }
    }
    fn sw(o: &Outcome) -> Option<(bool, bool)> {
        match &o.decision {
            Decision::Switch { want_on, emergency, .. } => Some((*want_on, *emergency)),
            _ => None,
        }
    }

    #[test]
    fn failure_backoff_grows_caps_and_resets() {
        let p = params();
        let t0 = Instant::now();
        let mut st = ChargerState::default();
        st.record_failure(t0);
        // emergency: backoff 5 s
        assert!(matches!(decide(4, Some(false), t0 + Duration::from_secs(2), &mut st, &p).decision, Decision::Debounced { .. }));
        assert!(sw(&decide(4, Some(false), t0 + Duration::from_secs(6), &mut st, &p)).is_some());
        // normal switch: backoff = 60 s after one failure
        let mut st = ChargerState::default();
        st.record_failure(t0);
        assert!(matches!(decide(10, Some(false), t0 + Duration::from_secs(30), &mut st, &p).decision, Decision::Debounced { .. }));
        assert!(sw(&decide(10, Some(false), t0 + Duration::from_secs(61), &mut st, &p)).is_some());
        assert_eq!(backoff(3, false, p.min_switch), Duration::from_secs(240));
        assert_eq!(backoff(30, false, p.min_switch), Duration::from_secs(600));
        assert_eq!(backoff(30, true, p.min_switch), Duration::from_secs(60));
        st.record_success(t0, true);
        assert_eq!(st.fails, 0);
        assert_eq!(backoff(0, true, p.min_switch), Duration::ZERO);
    }

    #[test]
    fn hysteresis_cycle() {
        let p = params();
        let mut st = ChargerState::default();
        let t0 = Instant::now();
        // 100% and plug ON -> OFF
        assert_eq!(sw(&decide(100, Some(true), t0, &mut st, &p)), Some((false, false)));
        // deadband, plug OFF -> nothing (even at 16%)
        for pct in [74, 50, 16] {
            assert_eq!(decide(pct, Some(false), t0, &mut st, &p).decision, Decision::Idle);
        }
        // 15% -> ON
        assert_eq!(sw(&decide(15, Some(false), t0, &mut st, &p)), Some((true, false)));
        // charging through deadband keeps ON
        for pct in [16, 40, 74] {
            assert_eq!(decide(pct, Some(true), t0, &mut st, &p).decision, Decision::Idle);
        }
        // 75% -> OFF
        assert_eq!(sw(&decide(75, Some(true), t0, &mut st, &p)), Some((false, false)));
    }

    #[test]
    fn boundaries_are_inclusive() {
        let p = params();
        let mut st = ChargerState::default();
        let t = Instant::now();
        assert!(sw(&decide(15, Some(false), t, &mut st, &p)).is_some());
        assert!(decide(16, Some(false), t, &mut st, &p).decision == Decision::Idle);
        assert!(sw(&decide(75, Some(true), t, &mut st, &p)).is_some());
        assert!(decide(74, Some(true), t, &mut st, &p).decision == Decision::Idle);
    }

    #[test]
    fn debounce_blocks_rapid_switching_and_expires() {
        let p = params();
        let t0 = Instant::now();
        let mut st = ChargerState { last_switch: Some(t0), last_commanded: Some(true), bypass_debounce: false, ..Default::default() };
        let o = decide(80, Some(true), t0 + Duration::from_secs(30), &mut st, &p);
        assert!(matches!(o.decision, Decision::Debounced { want_on: false, elapsed_secs: 30, .. }));
        let o = decide(80, Some(true), t0 + Duration::from_secs(61), &mut st, &p);
        assert_eq!(sw(&o), Some((false, false)));
    }

    #[test]
    fn post_wake_bypass_is_consumed_once() {
        let p = params();
        let t0 = Instant::now();
        let mut st = ChargerState { last_switch: Some(t0), last_commanded: Some(false), bypass_debounce: true, ..Default::default() };
        let o = decide(10, Some(false), t0 + Duration::from_secs(5), &mut st, &p);
        assert!(matches!(o.decision, Decision::Switch { want_on: true, bypassed: true, emergency: false, .. }));
        assert!(!st.bypass_debounce);
        // flag consumed: the same situation is now debounced again
        let o = decide(10, Some(false), t0 + Duration::from_secs(6), &mut st, &p);
        assert!(matches!(o.decision, Decision::Debounced { .. }));
    }

    #[test]
    fn post_wake_flag_cleared_when_plug_already_correct() {
        let p = params();
        let mut st = ChargerState { bypass_debounce: true, ..Default::default() };
        let o = decide(50, Some(false), Instant::now(), &mut st, &p);
        assert_eq!(o.decision, Decision::Idle);
        assert!(!st.bypass_debounce);
    }

    #[test]
    fn emergency_forces_on_and_bypasses_debounce() {
        let p = params();
        let t0 = Instant::now();
        let mut st = ChargerState { last_switch: Some(t0), last_commanded: Some(false), bypass_debounce: false, ..Default::default() };
        // 5% and plug OFF, 1 s after last switch: emergency path ignores debounce
        let o = decide(5, Some(false), t0 + Duration::from_secs(1), &mut st, &p);
        assert_eq!(sw(&o), Some((true, true)));
        // plug already ON at 3% -> nothing to do
        assert_eq!(decide(3, Some(true), t0, &mut st, &p).decision, Decision::Idle);
        // emergency disabled
        let p0 = Params { emergency_below: 0, ..p };
        let o = decide(5, Some(false), t0 + Duration::from_secs(1), &mut st, &p0);
        assert!(matches!(o.decision, Decision::Debounced { .. }));
    }

    #[test]
    fn external_change_reported_and_reenforced() {
        let p = params();
        let t0 = Instant::now();
        // We commanded ON, someone turned it OFF at 14% -> mismatch + re-enforce
        let mut st = ChargerState { last_switch: Some(t0 - Duration::from_secs(300)), last_commanded: Some(true), bypass_debounce: false, ..Default::default() };
        let o = decide(14, Some(false), t0, &mut st, &p);
        assert_eq!(o.external_change, Some((false, true)));
        assert_eq!(sw(&o), Some((true, false)));
    }

    #[test]
    fn unknown_plug_state() {
        let p = params();
        let mut st = ChargerState::default();
        let t = Instant::now();
        // deadband + unknown plug: do nothing
        assert_eq!(decide(40, None, t, &mut st, &p).decision, Decision::Idle);
        // threshold crossed + unknown plug: still try to command (same as the original)
        assert_eq!(sw(&decide(10, None, t, &mut st, &p)), Some((true, false)));
        assert_eq!(sw(&decide(90, None, t, &mut st, &p)), Some((false, false)));
    }
}
