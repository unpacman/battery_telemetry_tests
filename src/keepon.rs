//! ALWAYS-ON SOCKET SUPERVISOR — the single authority for every `keep_on` plug.
//!
//! Before v2.4 the always-on behaviour was spread over three places in the engine (`keep_on`,
//! `manual_holds`, `on_switch_done`) with its own counters in `PlugRt`.  It only acted when a poll
//! succeeded AND showed the relay OFF; an unreachable plug was simply re-polled at its normal
//! interval, and nothing re-checked a plug right after it had been switched back ON.
//!
//! This module is pure (no I/O, no clock reads: `now` is passed in) so every failure path is unit
//! tested.  The engine feeds it one `Observation` per poll/switch result and asks it two questions:
//!   * `decide()`  -> should a switch-ON be started now?
//!   * `next_poll()` -> when must this plug be polled next (sooner than its normal interval while
//!     it is unreachable or right after a restore, never more often than `MIN_RETRY`)?
//!
//! Rules (user-decided R-04 + v2.4 brief §6):
//!  * Enabled by default for every plug that is not the smart-charging target (config.rs).
//!  * Relay found OFF  -> switch ON at once (no debounce); verify with a fast re-poll.
//!  * Unreachable      -> reconnect attempts with exponential backoff MIN_RETRY..interval
//!                        (a plug that lost power is found again within ~15 s of coming back,
//!                        and a plug that is gone for hours costs one connect per interval).
//!  * Back online      -> judged on that very poll (power-restore state OFF is fixed at once).
//!  * Switch failed    -> retried with exponential backoff (never a tight loop), alert after 3.
//!  * Flapping         -> 4+ restores in 30 min raises BT-C206 (enforcement continues).
//!  * Respected:  a manual HOLD (user decision, any state), a keep-on PAUSE (≤ 24 h, expires by
//!    itself), `keep_on = false`, and service shutdown.  Recovery never fights those.
//!  * Exactly one switch in flight per plug (the engine's `switching` flag is the lock).

use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// Fastest reconnect / verify poll of a keep-on plug.
pub const MIN_RETRY: Duration = Duration::from_secs(15);
/// Verify poll after a successful restore (catches a plug that is switched straight back OFF).
pub const VERIFY_AFTER: Duration = Duration::from_secs(10);
/// Switch failures before an alert is raised.
pub const FAIL_ALERT_AFTER: u32 = 3;
/// Longest wait between switch-ON attempts while they keep failing.
pub const MAX_SWITCH_BACKOFF: Duration = Duration::from_secs(300);
pub const FLAP_COUNT: usize = 4;
pub const FLAP_WINDOW: Duration = Duration::from_secs(1800);

/// What the supervisor currently thinks (published in status.json / live.js as `always_on.state`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AoState {
    /// keep_on = false (or plug not configured): not supervised
    Disabled,
    /// relay ON and reachable — nothing to do
    On,
    /// relay seen OFF, a switch-ON is in flight or scheduled
    Restoring,
    /// plug not reachable: reconnect attempts with backoff
    Unreachable,
    /// a manual hold is in force (the user decided; never overridden)
    Held,
    /// keep-on pause in force (`keepon pause`, ≤ 24 h)
    Paused,
    /// not yet polled since start / LAN confirmation
    Unknown,
}

impl AoState {
    pub fn label(self) -> &'static str {
        match self {
            AoState::Disabled => "disabled",
            AoState::On => "on",
            AoState::Restoring => "restoring",
            AoState::Unreachable => "unreachable",
            AoState::Held => "held",
            AoState::Paused => "paused",
            AoState::Unknown => "unknown",
        }
    }
}

/// One input to the supervisor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Observation {
    /// a poll answered; `relay` = None when the plug did not report its switch DP
    Polled { relay: Option<bool> },
    /// a poll failed (timeout, refused, wrong device...)
    PollFailed,
    /// our switch-ON was verified
    SwitchOk,
    /// our switch-ON failed after its retries
    SwitchFailed,
}

/// Per-cycle context the supervisor needs but does not own.
#[derive(Clone, Copy, Debug)]
pub struct Ctx {
    pub enabled: bool,
    pub held: bool,
    pub paused: bool,
    /// a switch thread for this plug is still running (one in flight at most)
    pub switching: bool,
    /// the plug's normal poll interval
    pub interval: Duration,
}

/// Something the engine should log / alert about (the supervisor itself never does I/O).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Note {
    /// BT-C204: found OFF, switching back ON (n restores within FLAP_WINDOW)
    FoundOff { restores: usize },
    /// BT-C206: flapping
    Flapping { restores: usize },
    /// BT-C205: switch failed (n in a row); `alert` once FAIL_ALERT_AFTER is reached
    SwitchFailed { in_a_row: u32, alert: bool },
    /// verified back ON after `restores`
    Restored,
    /// reachable again after `down_for`
    BackOnline { down_for: Duration },
    /// left OFF because keep-on is paused
    PausedOff,
}

#[derive(Debug)]
pub struct KeepOn {
    state: AoState,
    switch_fails: u32,
    /// earliest time the next switch-ON may start (backoff after failures)
    next_switch_at: Option<Instant>,
    restores: VecDeque<Instant>,
    offline_since: Option<Instant>,
    offline_polls: u32,
    /// a sooner-than-normal poll the engine should honour
    poll_at: Option<Instant>,
    /// unix-less bookkeeping for the UI: when the last restore was verified
    pub last_restore: Option<Instant>,
    pending_on: bool,
}

impl Default for KeepOn {
    fn default() -> Self { KeepOn::new() }
}

impl KeepOn {
    pub fn new() -> KeepOn {
        KeepOn { state: AoState::Unknown, switch_fails: 0, next_switch_at: None, restores: VecDeque::new(), offline_since: None,
            offline_polls: 0, poll_at: None, last_restore: None, pending_on: false }
    }

    pub fn state(&self) -> AoState { self.state }
    pub fn switch_fails(&self) -> u32 { self.switch_fails }
    pub fn offline_since(&self) -> Option<Instant> { self.offline_since }
    pub fn restores_in_window(&self, now: Instant) -> usize {
        self.restores.iter().filter(|t| now.duration_since(**t) <= FLAP_WINDOW).count()
    }

    /// Forget transient state (LAN re-confirmed, plug address changed, hold released, config reload).
    /// Keeps the flap history (it is about the plug, not about us).
    pub fn reset(&mut self) {
        self.state = AoState::Unknown;
        self.switch_fails = 0;
        self.next_switch_at = None;
        self.offline_since = None;
        self.offline_polls = 0;
        self.poll_at = None;
        self.pending_on = false;
    }

    /// Feed one observation.  Returns notes for the engine to log.
    pub fn observe(&mut self, obs: Observation, ctx: &Ctx, now: Instant) -> Vec<Note> {
        let mut notes = vec![];
        if !ctx.enabled {
            *self = KeepOn { restores: std::mem::take(&mut self.restores), ..KeepOn::new() };
            self.state = AoState::Disabled;
            return notes;
        }
        match obs {
            Observation::Polled { relay } => {
                if let Some(t) = self.offline_since.take() {
                    notes.push(Note::BackOnline { down_for: now.saturating_duration_since(t) });
                }
                self.offline_polls = 0;
                self.poll_at = None;
                match relay {
                    Some(true) => {
                        if self.pending_on || self.state == AoState::Restoring { self.last_restore.get_or_insert(now); }
                        self.pending_on = false;
                        self.switch_fails = 0;
                        self.next_switch_at = None;
                        self.state = AoState::On;
                    }
                    Some(false) => {
                        if ctx.held { self.state = AoState::Held; }
                        else if ctx.paused { self.state = AoState::Paused; self.pending_on = false; notes.push(Note::PausedOff); }
                        else if !self.pending_on && !ctx.switching {
                            self.restores.push_back(now);
                            while self.restores.front().map_or(false, |t| now.duration_since(*t) > FLAP_WINDOW) { self.restores.pop_front(); }
                            let n = self.restores.len();
                            notes.push(Note::FoundOff { restores: n });
                            if n >= FLAP_COUNT { notes.push(Note::Flapping { restores: n }); }
                            self.pending_on = true;
                            self.state = AoState::Restoring;
                        } else {
                            self.state = AoState::Restoring;
                        }
                    }
                    None => { if self.state == AoState::Unknown || self.state == AoState::Unreachable { self.state = AoState::On; } }
                }
            }
            Observation::PollFailed => {
                if self.offline_since.is_none() { self.offline_since = Some(now); }
                self.offline_polls = self.offline_polls.saturating_add(1);
                // reconnect with backoff: 15 s, 30 s, 60 s ... capped at the normal interval
                let back = MIN_RETRY.saturating_mul(1u32 << self.offline_polls.saturating_sub(1).min(6)).min(ctx.interval.max(MIN_RETRY));
                self.poll_at = Some(now + back);
                if !ctx.held && !ctx.paused { self.state = AoState::Unreachable; }
            }
            Observation::SwitchOk => {
                self.switch_fails = 0;
                self.next_switch_at = None;
                self.pending_on = false;
                self.last_restore = Some(now);
                self.state = AoState::On;
                self.poll_at = Some(now + VERIFY_AFTER); // re-check soon: catches a plug switched straight back OFF
                notes.push(Note::Restored);
            }
            Observation::SwitchFailed => {
                self.switch_fails = self.switch_fails.saturating_add(1);
                // retry at the next poll for the first failures, then back off exponentially (never a tight loop)
                let back = if self.switch_fails < FAIL_ALERT_AFTER { Duration::ZERO } else {
                    MIN_RETRY.saturating_mul(1u32 << (self.switch_fails - FAIL_ALERT_AFTER).min(5)).min(MAX_SWITCH_BACKOFF)
                };
                self.next_switch_at = Some(now + back);
                self.poll_at = Some(now + back.max(MIN_RETRY));
                notes.push(Note::SwitchFailed { in_a_row: self.switch_fails, alert: self.switch_fails == FAIL_ALERT_AFTER });
                // the relay is still believed OFF: keep pending so the next OFF poll does not count as a new restore
            }
        }
        if ctx.held { self.state = AoState::Held; self.pending_on = false; }
        else if ctx.paused && self.state == AoState::Restoring { self.state = AoState::Paused; self.pending_on = false; }
        notes
    }

    /// Should a switch-ON be started now?  At most one in flight (ctx.switching), never while held or paused.
    pub fn decide(&self, ctx: &Ctx, now: Instant) -> bool {
        ctx.enabled && !ctx.held && !ctx.paused && !ctx.switching && self.pending_on
            && self.next_switch_at.map_or(true, |t| now >= t)
    }

    /// The engine calls this when it starts the switch (so a second call to `decide` in the same cycle says no).
    pub fn switch_started(&mut self) { self.next_switch_at = None; }

    /// When this plug must be polled next, if sooner than its normal schedule.
    pub fn next_poll(&self) -> Option<Instant> { self.poll_at }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx() -> Ctx { Ctx { enabled: true, held: false, paused: false, switching: false, interval: Duration::from_secs(60) } }
    fn s(n: u64) -> Duration { Duration::from_secs(n) }

    #[test]
    fn found_off_switches_on_immediately_then_verifies() {
        let t0 = Instant::now();
        let mut k = KeepOn::new();
        let n = k.observe(Observation::Polled { relay: Some(false) }, &ctx(), t0);
        assert_eq!(n, vec![Note::FoundOff { restores: 1 }]);
        assert!(k.decide(&ctx(), t0), "must switch ON in the same cycle");
        assert_eq!(k.state(), AoState::Restoring);
        k.switch_started();
        let n = k.observe(Observation::SwitchOk, &ctx(), t0 + s(2));
        assert_eq!(n, vec![Note::Restored]);
        assert_eq!(k.state(), AoState::On);
        assert_eq!(k.next_poll(), Some(t0 + s(2) + VERIFY_AFTER), "fast verify poll after a restore");
        assert!(!k.decide(&ctx(), t0 + s(3)));
    }

    #[test]
    fn default_enabled_on_plug_is_quiet() {
        let t0 = Instant::now();
        let mut k = KeepOn::new();
        assert!(k.observe(Observation::Polled { relay: Some(true) }, &ctx(), t0).is_empty());
        assert_eq!(k.state(), AoState::On);
        assert!(!k.decide(&ctx(), t0));
        assert_eq!(k.next_poll(), None);
    }

    #[test]
    fn never_two_switches_in_flight() {
        let t0 = Instant::now();
        let mut k = KeepOn::new();
        k.observe(Observation::Polled { relay: Some(false) }, &ctx(), t0);
        let busy = Ctx { switching: true, ..ctx() };
        assert!(!k.decide(&busy, t0));
        // another OFF poll while the switch runs is NOT a new restore (no double count, no second switch)
        let n = k.observe(Observation::Polled { relay: Some(false) }, &busy, t0 + s(1));
        assert!(n.is_empty());
        assert_eq!(k.restores_in_window(t0 + s(1)), 1);
    }

    #[test]
    fn unreachable_reconnects_with_backoff_capped_at_interval() {
        let t0 = Instant::now();
        let mut k = KeepOn::new();
        let mut t = t0;
        let mut gaps = vec![];
        for _ in 0..6 {
            k.observe(Observation::PollFailed, &ctx(), t);
            let next = k.next_poll().unwrap();
            gaps.push((next - t).as_secs());
            t = next;
        }
        assert_eq!(gaps, vec![15, 30, 60, 60, 60, 60]);
        assert_eq!(k.state(), AoState::Unreachable);
        assert!(!k.decide(&ctx(), t), "nothing to switch while unreachable");
    }

    #[test]
    fn back_online_with_relay_off_after_power_cut_is_fixed_on_that_poll() {
        let t0 = Instant::now();
        let mut k = KeepOn::new();
        k.observe(Observation::Polled { relay: Some(true) }, &ctx(), t0);
        k.observe(Observation::PollFailed, &ctx(), t0 + s(60));
        k.observe(Observation::PollFailed, &ctx(), t0 + s(75));
        let n = k.observe(Observation::Polled { relay: Some(false) }, &ctx(), t0 + s(105));
        assert!(matches!(n[0], Note::BackOnline { .. }));
        assert_eq!(n[1], Note::FoundOff { restores: 1 });
        assert!(k.decide(&ctx(), t0 + s(105)));
        assert_eq!(k.offline_since(), None);
    }

    #[test]
    fn switch_failures_back_off_and_alert_once() {
        let t0 = Instant::now();
        let mut k = KeepOn::new();
        k.observe(Observation::Polled { relay: Some(false) }, &ctx(), t0);
        let mut t = t0;
        let mut alerts = 0;
        let mut waits = vec![];
        for _ in 0..8 {
            assert!(k.decide(&ctx(), t), "attempt due at {:?}", t - t0);
            k.switch_started();
            for nt in k.observe(Observation::SwitchFailed, &ctx(), t) { if let Note::SwitchFailed { alert: true, .. } = nt { alerts += 1; } }
            // the OFF plug is polled again: still pending, not a new restore
            let poll = k.next_poll().unwrap();
            let n = k.observe(Observation::Polled { relay: Some(false) }, &ctx(), poll);
            assert!(n.is_empty());
            let mut w = poll;
            while !k.decide(&ctx(), w) { w += s(1); }
            waits.push((w - t).as_secs());
            t = w;
        }
        assert_eq!(alerts, 1);
        assert_eq!(k.restores_in_window(t), 1, "retries are not counted as new restores");
        assert!(waits.windows(2).all(|p| p[1] >= p[0]), "backoff never shrinks: {waits:?}");
        assert!(*waits.last().unwrap() <= MAX_SWITCH_BACKOFF.as_secs() + 1);
        assert!(waits[0] >= MIN_RETRY.as_secs(), "never a tight loop: {waits:?}");
    }

    #[test]
    fn hold_and_pause_are_respected_and_release_re_evaluates() {
        let t0 = Instant::now();
        let mut k = KeepOn::new();
        let held = Ctx { held: true, ..ctx() };
        k.observe(Observation::Polled { relay: Some(false) }, &held, t0);
        assert_eq!(k.state(), AoState::Held);
        assert!(!k.decide(&held, t0));
        let paused = Ctx { paused: true, ..ctx() };
        assert_eq!(k.observe(Observation::Polled { relay: Some(false) }, &paused, t0 + s(60)), vec![Note::PausedOff]);
        assert!(!k.decide(&paused, t0 + s(60)));
        // released: the next OFF poll restores at once
        k.reset();
        k.observe(Observation::Polled { relay: Some(false) }, &ctx(), t0 + s(61));
        assert!(k.decide(&ctx(), t0 + s(61)));
    }

    #[test]
    fn pause_arriving_while_restoring_cancels_the_pending_switch() {
        let t0 = Instant::now();
        let mut k = KeepOn::new();
        k.observe(Observation::Polled { relay: Some(false) }, &ctx(), t0);
        let paused = Ctx { paused: true, ..ctx() };
        k.observe(Observation::Polled { relay: Some(false) }, &paused, t0 + s(1));
        assert!(!k.decide(&paused, t0 + s(1)));
        assert_eq!(k.state(), AoState::Paused);
    }

    #[test]
    fn flapping_is_reported_from_the_fourth_restore() {
        let t0 = Instant::now();
        let mut k = KeepOn::new();
        let mut flaps = 0;
        for i in 0..5u64 {
            let t = t0 + s(i * 120);
            for n in k.observe(Observation::Polled { relay: Some(false) }, &ctx(), t) { if matches!(n, Note::Flapping { .. }) { flaps += 1; } }
            k.switch_started();
            k.observe(Observation::SwitchOk, &ctx(), t + s(1));
        }
        assert_eq!(flaps, 2, "4th and 5th restore within 30 min");
        // outside the window the count decays
        k.observe(Observation::Polled { relay: Some(false) }, &ctx(), t0 + s(4000));
        assert_eq!(k.restores_in_window(t0 + s(4000)), 1);
    }

    #[test]
    fn disabled_does_nothing_and_reports_disabled() {
        let t0 = Instant::now();
        let mut k = KeepOn::new();
        let off = Ctx { enabled: false, ..ctx() };
        assert!(k.observe(Observation::Polled { relay: Some(false) }, &off, t0).is_empty());
        assert_eq!(k.state(), AoState::Disabled);
        assert!(!k.decide(&off, t0));
    }

    /// Property-style check: whatever the sequence of observations, the supervisor never asks for a switch while
    /// held, paused, disabled or with one in flight, and never schedules a poll sooner than MIN_RETRY except the
    /// post-restore verify (VERIFY_AFTER).
    #[test]
    fn random_sequences_keep_the_invariants() {
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        let mut rnd = |m: u64| { seed ^= seed << 13; seed ^= seed >> 7; seed ^= seed << 17; seed % m };
        for _ in 0..300 {
            let t0 = Instant::now();
            let mut k = KeepOn::new();
            let mut t = t0;
            for _ in 0..200 {
                let c = Ctx { enabled: rnd(10) != 0, held: rnd(8) == 0, paused: rnd(8) == 0, switching: rnd(5) == 0, interval: s(60) };
                let o = match rnd(5) { 0 => Observation::PollFailed, 1 => Observation::SwitchOk, 2 => Observation::SwitchFailed,
                    3 => Observation::Polled { relay: Some(true) }, _ => Observation::Polled { relay: Some(false) } };
                k.observe(o, &c, t);
                if k.decide(&c, t) {
                    assert!(c.enabled && !c.held && !c.paused && !c.switching);
                    k.switch_started();
                }
                if let Some(p) = k.next_poll() {
                    let d = p.saturating_duration_since(t);
                    assert!(d >= VERIFY_AFTER.min(MIN_RETRY) || d == Duration::ZERO, "poll too soon: {d:?}");
                }
                t += s(1 + rnd(90));
            }
        }
    }
}
