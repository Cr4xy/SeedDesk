//! Per-CRTC Just-in-Time (JIT) vblank latching for fixed-refresh KMS outputs.
//!
//! Submitting frame `N+1` eagerly right inside `DrmEvent::VBlank` samples
//! input and client commits almost an entire refresh period before scanout,
//! and leaves the compositor competing for CPU early in the frame window.
//! Instead, each fixed-refresh KMS output tracks its own vblank phase and
//! recent render+queue cost (EWMA + P99 over a rolling 32-frame window plus an
//! adaptive missed-vblank safety bump) and arms a per-CRTC `CLOCK_MONOTONIC`
//! timer for `T_latch = T_next_vblank - T_frame_budget`.
//!
//! Variable Refresh Rate (VRR) and `ALLOW_TEARING` outputs bypass the latch
//! timer and submit immediately on damage. So does an output whose frames need
//! the ceiling of the latch budget or more: any wait would come out of time
//! those frames need to reach the next vblank.

use std::{
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};

/// Minimum adaptive frame budget (1.5 ms floor per `RENDER_ENGINE.md` §4).
pub(crate) const MIN_FRAME_BUDGET: Duration = Duration::from_micros(1_500);
/// Numerator of the maximum frame-budget ceiling (`0.8 * refresh_period`).
pub(crate) const MAX_BUDGET_FRACTION_NUM: u64 = 4;
/// Denominator of the maximum frame-budget ceiling (`0.8 * refresh_period`).
pub(crate) const MAX_BUDGET_FRACTION_DEN: u64 = 5;
/// Immediate safety margin added whenever one or more vblanks are missed.
pub(crate) const MISSED_VBLANK_BUMP: Duration = Duration::from_millis(1);
/// Consecutive on-time frames required after a miss before the safety bump
/// begins decaying back toward zero.
pub(crate) const SAFETY_BUMP_COOLDOWN_FRAMES: u32 = 30;
/// Amount subtracted from the safety bump on each consecutive on-time frame
/// once the cooldown has elapsed.
pub(crate) const SAFETY_BUMP_DECAY_STEP: Duration = Duration::from_micros(100);
/// Number of recent render+queue durations retained for P99 calculation.
pub(crate) const DURATION_WINDOW_LEN: usize = 32;

/// Process-wide so stale timer callbacks cannot collide across reconnects on the same CRTC.
static NEXT_LATCH_GENERATION: AtomicU64 = AtomicU64::new(1);

fn next_latch_generation() -> u64 {
    let mut generation = NEXT_LATCH_GENERATION.fetch_add(1, Ordering::Relaxed);
    if generation == 0 {
        generation = NEXT_LATCH_GENERATION.fetch_add(1, Ordering::Relaxed);
    }
    generation
}

/// What the broker should do when a KMS output owes a frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LatchDecision {
    /// Render and submit the frame right away (VRR/tearing, unknown phase,
    /// frames too expensive to delay, or already inside the latch window
    /// `now >= T_latch`).
    SubmitImmediately,
    /// Defer rendering until `deadline` (`T_latch = target_vblank - budget`).
    ArmTimer {
        deadline: Instant,
        wait: Duration,
        target_vblank: Instant,
        budget: Duration,
    },
}

/// Attached only to Kms outputs; Virtual omits it so HeadlessSession stays deterministic.
#[derive(Clone, Debug)]
pub(crate) struct JitVblankPacer {
    refresh_period: Duration,
    samples_ns: [u64; DURATION_WINDOW_LEN],
    sample_count: usize,
    sample_cursor: usize,
    ewma_ns: Option<u64>,
    safety_bump: Duration,
    on_time_streak: u32,
    last_vblank: Option<Instant>,
    armed_generation: u64,
    timer_armed: bool,
}

impl Default for JitVblankPacer {
    fn default() -> Self {
        Self::new()
    }
}

impl JitVblankPacer {
    #[must_use]
    pub(crate) fn new() -> Self {
        Self {
            refresh_period: Duration::ZERO,
            samples_ns: [0; DURATION_WINDOW_LEN],
            sample_count: 0,
            sample_cursor: 0,
            ewma_ns: None,
            safety_bump: Duration::ZERO,
            on_time_streak: 0,
            last_vblank: None,
            armed_generation: next_latch_generation(),
            timer_armed: false,
        }
    }

    pub(crate) fn record_vblank(
        &mut self,
        vblank_time: Instant,
        refresh_period: Duration,
        missed_vblanks: u64,
    ) {
        self.last_vblank = Some(vblank_time);
        self.refresh_period = refresh_period;
        // A completed vblank begins a new refresh phase; any timer from an
        // earlier phase is retired.
        self.disarm();

        if missed_vblanks > 0 {
            self.on_time_streak = 0;
            let cap = if refresh_period.is_zero() {
                Duration::from_millis(16)
            } else {
                max_budget_for(refresh_period)
            };
            self.safety_bump = self.safety_bump.saturating_add(MISSED_VBLANK_BUMP).min(cap);
        } else if !self.safety_bump.is_zero() {
            if self.on_time_streak >= SAFETY_BUMP_COOLDOWN_FRAMES {
                self.safety_bump = self.safety_bump.saturating_sub(SAFETY_BUMP_DECAY_STEP);
                if self.safety_bump.is_zero() {
                    self.on_time_streak = 0;
                }
            } else {
                self.on_time_streak = self.on_time_streak.saturating_add(1);
            }
        }
    }

    /// Record the measured render+queue duration of a submitted KMS frame.
    pub(crate) fn record_frame_duration(&mut self, duration: Duration) {
        let sample_ns = u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX);
        self.samples_ns[self.sample_cursor] = sample_ns;
        self.sample_cursor = (self.sample_cursor + 1) % DURATION_WINDOW_LEN;
        if self.sample_count < DURATION_WINDOW_LEN {
            self.sample_count += 1;
        }
        // Integer EWMA with alpha = 0.25 (`(3 * ewma + sample) / 4`), seeded
        // from the first sample so cold startup has no zero-bias lag.
        self.ewma_ns = Some(match self.ewma_ns {
            None => sample_ns,
            Some(previous) => {
                let blended = (u128::from(previous) * 3 + u128::from(sample_ns)) / 4;
                u64::try_from(blended).unwrap_or(u64::MAX)
            }
        });
    }

    /// Current adaptive frame budget:
    /// `clamp(max(ewma * 1.25, p99 * 1.15) + safety_bump, 1.5 ms, 0.8 * refresh_period)`.
    #[must_use]
    pub(crate) fn frame_budget(&self) -> Duration {
        let max_budget = if self.refresh_period.is_zero() {
            MIN_FRAME_BUDGET
        } else {
            max_budget_for(self.refresh_period)
        };
        let min_budget = MIN_FRAME_BUDGET.min(max_budget);
        self.required_budget().clamp(min_budget, max_budget)
    }

    fn required_budget(&self) -> Duration {
        let ewma_margin_ns = self.ewma_ns.map_or(0u128, |ewma| {
            u128::from(ewma).saturating_mul(125).div_ceil(100)
        });
        let p99_margin_ns = self.p99_duration_ns().map_or(0u128, |p99| {
            u128::from(p99).saturating_mul(115).div_ceil(100)
        });
        let base_ns = ewma_margin_ns.max(p99_margin_ns);
        let base = Duration::from_nanos(u64::try_from(base_ns).unwrap_or(u64::MAX));
        base.saturating_add(self.safety_bump)
    }

    /// Frames needing >= max_budget bypass waiting; clamping would delay them out of their vblank.
    #[must_use]
    pub(crate) fn plan_latch(&self, now: Instant, vrr_or_tearing: bool) -> LatchDecision {
        if vrr_or_tearing || self.refresh_period.is_zero() {
            return LatchDecision::SubmitImmediately;
        }
        if self.required_budget() >= max_budget_for(self.refresh_period) {
            return LatchDecision::SubmitImmediately;
        }
        let Some(last_vblank) = self.last_vblank else {
            return LatchDecision::SubmitImmediately;
        };

        let period_ns = self.refresh_period.as_nanos();
        let periods_ahead: u128 = if now <= last_vblank {
            1
        } else {
            let elapsed_ns = now.duration_since(last_vblank).as_nanos();
            (elapsed_ns / period_ns).saturating_add(1)
        };
        let Some(advance_ns) = periods_ahead
            .checked_mul(period_ns)
            .and_then(|ns| u64::try_from(ns).ok())
        else {
            return LatchDecision::SubmitImmediately;
        };
        let Some(target_vblank) = last_vblank.checked_add(Duration::from_nanos(advance_ns)) else {
            return LatchDecision::SubmitImmediately;
        };

        let budget = self.frame_budget();
        let Some(deadline) = target_vblank.checked_sub(budget) else {
            return LatchDecision::SubmitImmediately;
        };
        if now >= deadline {
            return LatchDecision::SubmitImmediately;
        }
        LatchDecision::ArmTimer {
            deadline,
            wait: deadline.duration_since(now),
            target_vblank,
            budget,
        }
    }

    /// Predict the next vblank timestamp strictly after `now` using this CRTC's
    /// locked vblank phase and real refresh period, or `None` before phase lock.
    #[must_use]
    pub(crate) fn next_target_vblank(&self, now: Instant) -> Option<Instant> {
        if self.refresh_period.is_zero() {
            return None;
        }
        let last_vblank = self.last_vblank?;
        let period_ns = self.refresh_period.as_nanos();
        let periods_ahead: u128 = if now <= last_vblank {
            1
        } else {
            let elapsed_ns = now.duration_since(last_vblank).as_nanos();
            (elapsed_ns / period_ns).saturating_add(1)
        };
        let advance_ns = u64::try_from(periods_ahead.checked_mul(period_ns)?).ok()?;
        last_vblank.checked_add(Duration::from_nanos(advance_ns))
    }

    /// Delay to next predicted refresh for waking frame-callback clients after an empty frame with
    /// no flip.
    /// Returns next_target_vblank(now) - now when phase-locked on fixed refresh, falling back to
    /// mode_period under VRR, tearing, or before phase lock.
    #[must_use]
    pub(crate) fn idle_wake_after(
        &self,
        now: Instant,
        mode_period: Duration,
        vrr_or_tearing: bool,
    ) -> Duration {
        if vrr_or_tearing {
            return mode_period;
        }
        self.next_target_vblank(now)
            .and_then(|target| target.checked_duration_since(now))
            .filter(|delay| !delay.is_zero())
            .unwrap_or(mode_period)
    }

    /// Claim a unique generation token to arm a one-shot calloop timer.
    /// Returns None if already armed for the current phase so repeated damage before T_latch never
    /// spawns duplicate timers.
    pub(crate) fn claim_timer(&mut self) -> Option<u64> {
        if self.timer_armed {
            return None;
        }
        self.armed_generation = next_latch_generation();
        self.timer_armed = true;
        Some(self.armed_generation)
    }

    /// Validate and consume an armed timer callback for generation.
    /// Returns false if invalidated by an earlier render, vblank, modeset, VT release, output
    /// disconnect, or power resume.
    pub(crate) fn fire_timer(&mut self, generation: u64) -> bool {
        if !self.timer_armed || self.armed_generation != generation {
            return false;
        }
        self.timer_armed = false;
        self.armed_generation = next_latch_generation();
        true
    }

    /// Invalidate any currently armed latch timer without discarding learned
    /// vblank phase or frame-duration history.
    pub(crate) fn disarm(&mut self) {
        if self.timer_armed {
            self.timer_armed = false;
            self.armed_generation = next_latch_generation();
        }
    }

    /// Reset all phase, duration, safety-bump, and timer state on modeset,
    /// output disconnect, VT switch/release, or power resume.
    pub(crate) fn reset(&mut self) {
        self.refresh_period = Duration::ZERO;
        self.samples_ns = [0; DURATION_WINDOW_LEN];
        self.sample_count = 0;
        self.sample_cursor = 0;
        self.ewma_ns = None;
        self.safety_bump = Duration::ZERO;
        self.on_time_streak = 0;
        self.last_vblank = None;
        self.timer_armed = false;
        self.armed_generation = next_latch_generation();
    }

    #[cfg(test)]
    #[must_use]
    pub(crate) fn armed_generation(&self) -> u64 {
        self.armed_generation
    }

    /// Current safety bump (used for diagnostics and tests).
    #[cfg(test)]
    #[must_use]
    pub(crate) fn safety_bump(&self) -> Duration {
        self.safety_bump
    }

    fn p99_duration_ns(&self) -> Option<u64> {
        if self.sample_count == 0 {
            return None;
        }
        let mut sorted = [0u64; DURATION_WINDOW_LEN];
        sorted[..self.sample_count].copy_from_slice(&self.samples_ns[..self.sample_count]);
        sorted[..self.sample_count].sort_unstable();
        let rank = (self.sample_count * 99).div_ceil(100);
        let index = rank.saturating_sub(1).min(self.sample_count - 1);
        Some(sorted[index])
    }
}

fn max_budget_for(refresh_period: Duration) -> Duration {
    let ns = refresh_period
        .as_nanos()
        .saturating_mul(u128::from(MAX_BUDGET_FRACTION_NUM))
        / u128::from(MAX_BUDGET_FRACTION_DEN);
    Duration::from_nanos(u64::try_from(ns).unwrap_or(u64::MAX))
}

#[cfg(test)]
mod tests {
    use super::*;

    const PERIOD_144HZ: Duration = Duration::from_nanos(6_944_444);
    const PERIOD_165HZ: Duration = Duration::from_nanos(6_060_606);
    const PERIOD_60HZ: Duration = Duration::from_nanos(16_666_666);

    #[test]
    fn unknown_vblank_or_zero_refresh_submits_immediately() {
        let now = crate::clock::behaviour();
        let pacer = JitVblankPacer::new();
        assert_eq!(
            pacer.plan_latch(now, false),
            LatchDecision::SubmitImmediately
        );

        let mut zero_refresh = JitVblankPacer::new();
        zero_refresh.record_vblank(now, Duration::ZERO, 0);
        assert_eq!(
            zero_refresh.plan_latch(now + Duration::from_millis(1), false),
            LatchDecision::SubmitImmediately
        );
    }

    #[test]
    fn vrr_or_tearing_always_submits_immediately() {
        let base = crate::clock::behaviour();
        let mut pacer = JitVblankPacer::new();
        pacer.record_vblank(base, PERIOD_144HZ, 0);
        assert!(matches!(
            pacer.plan_latch(base + Duration::from_micros(500), false),
            LatchDecision::ArmTimer { .. }
        ));
        assert_eq!(
            pacer.plan_latch(base + Duration::from_micros(500), true),
            LatchDecision::SubmitImmediately
        );
    }

    #[test]
    fn frame_budget_respects_floor_and_ceiling_clamps() {
        let base = crate::clock::behaviour();
        let mut pacer = JitVblankPacer::new();
        pacer.record_vblank(base, PERIOD_144HZ, 0);

        for _ in 0..8 {
            pacer.record_frame_duration(Duration::from_micros(200));
        }
        assert_eq!(pacer.frame_budget(), MIN_FRAME_BUDGET);

        for _ in 0..DURATION_WINDOW_LEN {
            pacer.record_frame_duration(Duration::from_millis(8));
        }
        assert_eq!(pacer.frame_budget(), max_budget_for(PERIOD_144HZ));
    }

    #[test]
    fn frame_budget_uses_ewma_and_p99_margins() {
        let base = crate::clock::behaviour();
        let mut pacer = JitVblankPacer::new();
        pacer.record_vblank(base, PERIOD_60HZ, 0);

        // 31 fast 2 ms frames and one 5 ms spike -> P99 is 5 ms, so
        // p99 * 1.15 = 5.75 ms dominates ewma * 1.25.
        for _ in 0..31 {
            pacer.record_frame_duration(Duration::from_millis(2));
        }
        pacer.record_frame_duration(Duration::from_millis(5));
        assert_eq!(pacer.frame_budget(), Duration::from_micros(5_750));

        // After 32 more steady 3 ms frames evict the spike, ewma approaches 3 ms
        // and ewma * 1.25 = 3.75 ms dominates p99 * 1.15 = 3.45 ms.
        for _ in 0..DURATION_WINDOW_LEN {
            pacer.record_frame_duration(Duration::from_millis(3));
        }
        let budget = pacer.frame_budget();
        assert!(
            budget >= Duration::from_micros(3_740) && budget <= Duration::from_micros(3_760),
            "expected ~3.75 ms from ewma * 1.25, got {budget:?}"
        );
    }

    #[test]
    fn missed_vblank_bumps_budget_and_decays_after_cooldown() {
        let base = crate::clock::behaviour();
        let mut pacer = JitVblankPacer::new();
        pacer.record_vblank(base, PERIOD_60HZ, 0);
        for _ in 0..DURATION_WINDOW_LEN {
            pacer.record_frame_duration(Duration::from_millis(2));
        }
        let steady = pacer.frame_budget();
        assert_eq!(steady, Duration::from_micros(2_500));

        // Missed vblank immediately adds +1 ms safety bump.
        pacer.record_vblank(base + PERIOD_60HZ * 2, PERIOD_60HZ, 1);
        assert_eq!(pacer.safety_bump(), MISSED_VBLANK_BUMP);
        assert_eq!(pacer.frame_budget(), steady + MISSED_VBLANK_BUMP);

        for frame in 1..=SAFETY_BUMP_COOLDOWN_FRAMES {
            pacer.record_vblank(base + PERIOD_60HZ * (2 + frame), PERIOD_60HZ, 0);
            assert_eq!(
                pacer.safety_bump(),
                MISSED_VBLANK_BUMP,
                "bump decayed early on cooldown frame {frame}"
            );
        }

        for step in 1..=10u32 {
            pacer.record_vblank(
                base + PERIOD_60HZ * (2 + SAFETY_BUMP_COOLDOWN_FRAMES + step),
                PERIOD_60HZ,
                0,
            );
            let expected = MISSED_VBLANK_BUMP.saturating_sub(SAFETY_BUMP_DECAY_STEP * step);
            assert_eq!(pacer.safety_bump(), expected);
        }
        assert_eq!(pacer.safety_bump(), Duration::ZERO);
        assert_eq!(pacer.frame_budget(), steady);
    }

    #[test]
    fn plan_latch_advances_across_idle_periods_and_submits_inside_window() {
        let base = crate::clock::behaviour();
        let mut pacer = JitVblankPacer::new();
        pacer.record_vblank(base, PERIOD_144HZ, 0);

        let now = base + Duration::from_micros(500);
        let expected_target = base + PERIOD_144HZ;
        let expected_deadline = expected_target - MIN_FRAME_BUDGET;
        assert_eq!(
            pacer.plan_latch(now, false),
            LatchDecision::ArmTimer {
                deadline: expected_deadline,
                wait: expected_deadline.duration_since(now),
                target_vblank: expected_target,
                budget: MIN_FRAME_BUDGET,
            }
        );

        let idle_now = base + PERIOD_144HZ * 3 + Duration::from_millis(1);
        let expected_idle_target = base + PERIOD_144HZ * 4;
        let expected_idle_deadline = expected_idle_target - MIN_FRAME_BUDGET;
        assert_eq!(
            pacer.plan_latch(idle_now, false),
            LatchDecision::ArmTimer {
                deadline: expected_idle_deadline,
                wait: expected_idle_deadline.duration_since(idle_now),
                target_vblank: expected_idle_target,
                budget: MIN_FRAME_BUDGET,
            }
        );

        let late_now = expected_idle_deadline;
        assert_eq!(
            pacer.plan_latch(late_now, false),
            LatchDecision::SubmitImmediately
        );
        assert_eq!(
            pacer.plan_latch(late_now + Duration::from_micros(200), false),
            LatchDecision::SubmitImmediately
        );
    }

    fn latch_at_vblank(period: Duration, frame: Duration) -> LatchDecision {
        let base = crate::clock::behaviour();
        let mut pacer = JitVblankPacer::new();
        for _ in 0..DURATION_WINDOW_LEN {
            pacer.record_frame_duration(frame);
        }
        pacer.record_vblank(base, period, 0);
        pacer.plan_latch(base, false)
    }

    #[test]
    fn frames_needing_the_budget_ceiling_submit_at_the_vblank_at_every_rate() {
        // 6.0 ms frames fit the 6.944 ms period only without any wait.
        assert_eq!(
            latch_at_vblank(PERIOD_144HZ, Duration::from_millis(6)),
            LatchDecision::SubmitImmediately
        );
        let budget = Duration::from_micros(2_500);
        assert!(matches!(
            latch_at_vblank(PERIOD_144HZ, Duration::from_millis(2)),
            LatchDecision::ArmTimer { wait, budget: planned, .. }
                if planned == budget && wait == PERIOD_144HZ - budget
        ));

        for period in [PERIOD_165HZ, PERIOD_144HZ, PERIOD_60HZ] {
            // `ewma * 1.25` reaches `0.8 * period` at 0.64 of the period, so
            // the ceiling belongs to the display rather than to one rate.
            assert_eq!(
                latch_at_vblank(period, period * 65 / 100),
                LatchDecision::SubmitImmediately,
                "65% of {period:?}"
            );
            assert!(
                matches!(
                    latch_at_vblank(period, period * 63 / 100),
                    LatchDecision::ArmTimer { .. }
                ),
                "63% of {period:?}"
            );
            assert_eq!(
                latch_at_vblank(period, period * 2),
                LatchDecision::SubmitImmediately,
                "two periods of {period:?}"
            );
        }
        assert!(matches!(
            latch_at_vblank(PERIOD_60HZ, Duration::from_millis(6)),
            LatchDecision::ArmTimer { .. }
        ));
    }

    #[test]
    fn budget_exactly_at_the_ceiling_submits_immediately() {
        // `ewma * 1.25` of 3.2 ms is exactly 0.8 of a 5 ms period.
        let period = Duration::from_millis(5);
        let frame = Duration::from_micros(3_200);
        assert_eq!(
            latch_at_vblank(period, frame),
            LatchDecision::SubmitImmediately
        );
        assert!(matches!(
            latch_at_vblank(period, frame - Duration::from_micros(1)),
            LatchDecision::ArmTimer { .. }
        ));
    }

    #[test]
    fn latching_resumes_once_expensive_frames_leave_the_window() {
        let base = crate::clock::behaviour();
        let mut pacer = JitVblankPacer::new();
        pacer.record_vblank(base, PERIOD_144HZ, 0);
        for _ in 0..DURATION_WINDOW_LEN {
            pacer.record_frame_duration(Duration::from_millis(2));
        }
        pacer.record_frame_duration(Duration::from_millis(6));

        for cheap in 1..DURATION_WINDOW_LEN {
            pacer.record_frame_duration(Duration::from_millis(2));
            assert_eq!(
                pacer.plan_latch(base, false),
                LatchDecision::SubmitImmediately,
                "the 6 ms frame is still in the window after {cheap} cheap frames"
            );
        }
        pacer.record_frame_duration(Duration::from_millis(2));
        assert!(matches!(
            pacer.plan_latch(base, false),
            LatchDecision::ArmTimer { .. }
        ));
    }

    #[test]
    fn latching_resumes_once_the_missed_vblank_margin_decays() {
        let base = crate::clock::behaviour();
        let mut pacer = JitVblankPacer::new();
        for _ in 0..DURATION_WINDOW_LEN {
            pacer.record_frame_duration(Duration::from_millis(2));
        }
        for _ in 0..8 {
            pacer.record_vblank(base, PERIOD_144HZ, 1);
        }
        assert_eq!(pacer.safety_bump(), max_budget_for(PERIOD_144HZ));
        assert_eq!(
            pacer.plan_latch(base, false),
            LatchDecision::SubmitImmediately
        );

        let until_clear = SAFETY_BUMP_COOLDOWN_FRAMES + 56;
        for _ in 0..until_clear {
            pacer.record_vblank(base, PERIOD_144HZ, 0);
        }
        assert_eq!(pacer.safety_bump(), Duration::ZERO);
        assert!(matches!(
            pacer.plan_latch(base, false),
            LatchDecision::ArmTimer { .. }
        ));
    }

    #[test]
    fn timer_generation_deduplicates_and_invalidates_stale_callbacks() {
        let base = crate::clock::behaviour();
        let mut pacer = JitVblankPacer::new();
        pacer.record_vblank(base, PERIOD_144HZ, 0);

        let gen1 = pacer.claim_timer().expect("first timer claim");
        assert_eq!(pacer.claim_timer(), None);
        assert!(!pacer.fire_timer(gen1.wrapping_sub(1)));
        assert!(pacer.fire_timer(gen1));
        assert!(!pacer.fire_timer(gen1));

        // Reset (modeset / VT switch / power resume) invalidates an armed timer
        // and forgets phase so the first post-reset frame submits immediately.
        let gen2 = pacer.claim_timer().expect("second timer claim");
        assert_ne!(gen1, gen2);
        pacer.reset();
        assert!(!pacer.fire_timer(gen2));
        assert_ne!(pacer.armed_generation(), gen2);
        assert_eq!(
            pacer.plan_latch(base + Duration::from_millis(1), false),
            LatchDecision::SubmitImmediately
        );

        // A freshly created pacer (e.g. after disconnect/reconnect on the same
        // CRTC) never collides with an old generation token.
        let mut replacement = JitVblankPacer::new();
        assert!(!replacement.fire_timer(gen2));
        let gen3 = replacement.claim_timer().expect("replacement timer claim");
        assert_ne!(gen3, gen2);
    }

    #[test]
    fn idle_wake_lands_on_next_refresh_on_fixed_phase_and_falls_back_otherwise() {
        let base = crate::clock::behaviour();
        let mode_period = PERIOD_60HZ;
        let mut pacer = JitVblankPacer::new();

        assert_eq!(
            pacer.idle_wake_after(base + Duration::from_millis(5), mode_period, false),
            mode_period
        );

        pacer.record_vblank(base, PERIOD_144HZ, 0);

        let between_latch_and_refresh = base + PERIOD_144HZ - Duration::from_micros(900);
        assert_eq!(
            pacer.idle_wake_after(between_latch_and_refresh, mode_period, false),
            Duration::from_micros(900)
        );

        let just_after_refresh = base + Duration::from_micros(150);
        assert_eq!(
            pacer.idle_wake_after(just_after_refresh, mode_period, false),
            PERIOD_144HZ - Duration::from_micros(150)
        );

        let after_idle_periods = base + PERIOD_144HZ * 4 + Duration::from_millis(2);
        assert_eq!(
            pacer.idle_wake_after(after_idle_periods, mode_period, false),
            PERIOD_144HZ - Duration::from_millis(2)
        );

        assert_eq!(
            pacer.idle_wake_after(between_latch_and_refresh, mode_period, true),
            mode_period
        );

        pacer.reset();
        assert_eq!(
            pacer.idle_wake_after(between_latch_and_refresh, mode_period, false),
            mode_period
        );
    }

    /// One desk at 165, 144 and 60 Hz, each display with its own CRTC, phase
    /// and frame cost.
    #[test]
    fn displays_of_different_rates_latch_on_their_own_phase_and_cost() {
        let base = crate::clock::behaviour();
        let plan = |pacer: &JitVblankPacer, now| match pacer.plan_latch(now, false) {
            LatchDecision::ArmTimer {
                target_vblank,
                budget,
                ..
            } => Some((target_vblank, budget)),
            LatchDecision::SubmitImmediately => None,
        };
        let mut desk = [
            (PERIOD_165HZ, Duration::ZERO),
            (PERIOD_144HZ, Duration::from_micros(900)),
            (PERIOD_60HZ, Duration::from_micros(2_300)),
        ]
        .map(|(period, phase)| {
            let mut pacer = JitVblankPacer::new();
            pacer.record_vblank(base + phase, period, 0);
            for _ in 0..DURATION_WINDOW_LEN {
                pacer.record_frame_duration(Duration::from_millis(2));
            }
            (pacer, base + phase, period)
        });
        let cheap = Duration::from_micros(2_500);
        let now = base + Duration::from_millis(3);
        for (pacer, vblank, period) in &desk {
            assert_eq!(plan(pacer, now), Some((*vblank + *period, cheap)));
        }

        // 4 ms frames leave 165 Hz no time to wait, but 144 and 60 Hz some.
        for (pacer, ..) in &mut desk {
            for _ in 0..DURATION_WINDOW_LEN {
                pacer.record_frame_duration(Duration::from_millis(4));
            }
        }
        let now = base + Duration::from_micros(2_350);
        let planned = desk.each_ref().map(|(pacer, ..)| plan(pacer, now));
        assert_eq!(planned[0], None, "165 Hz");
        for (index, name) in [(1, "144 Hz"), (2, "60 Hz")] {
            let (target, budget) = planned[index].unwrap_or_else(|| panic!("{name} never waits"));
            assert_eq!(target, desk[index].1 + desk[index].2, "{name}");
            assert!(budget > cheap && budget < max_budget_for(desk[index].2));
        }

        // A vblank missed at 144 Hz widens only that display's margin, and
        // takes away its last time to wait.
        let slow = plan(&desk[2].0, now);
        let timer = desk[2].0.claim_timer().expect("60 Hz arms its own timer");
        let missed = desk[1].1 + PERIOD_144HZ * 2;
        desk[1].0.record_vblank(missed, PERIOD_144HZ, 1);
        assert_eq!(plan(&desk[1].0, missed), None, "144 Hz after a miss");
        assert_eq!(desk[0].0.safety_bump(), Duration::ZERO);
        assert_eq!(desk[2].0.safety_bump(), Duration::ZERO);
        assert_eq!(plan(&desk[2].0, now), slow);
        assert!(!desk[0].0.fire_timer(timer));
        assert!(desk[2].0.fire_timer(timer));
    }

    /// The same frames that stop a 165 Hz display from waiting still let it
    /// wait once the display is set to 60 Hz, and it starts with a clean slate.
    #[test]
    fn a_display_that_changes_rate_is_judged_by_its_new_refresh() {
        let base = crate::clock::behaviour();
        let mut pacer = JitVblankPacer::new();
        let record = |pacer: &mut JitVblankPacer, period| {
            pacer.record_vblank(base, period, 0);
            for _ in 0..DURATION_WINDOW_LEN {
                pacer.record_frame_duration(Duration::from_millis(5));
            }
        };
        record(&mut pacer, PERIOD_165HZ);
        assert_eq!(
            pacer.plan_latch(base, false),
            LatchDecision::SubmitImmediately
        );
        let stale = pacer.claim_timer().unwrap();
        pacer.reset();
        assert!(!pacer.fire_timer(stale));
        assert_eq!(pacer.frame_budget(), MIN_FRAME_BUDGET);
        record(&mut pacer, PERIOD_60HZ);
        assert!(matches!(
            pacer.plan_latch(base, false),
            LatchDecision::ArmTimer { target_vblank, .. } if target_vblank == base + PERIOD_60HZ
        ));
    }
}
