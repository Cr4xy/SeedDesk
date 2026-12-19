//! Sleep between the long pieces of realtime work a held desktop costs.
//!
//! `RLIMIT_RTTIME` counts a realtime thread's processor time since it last
//! slept. Reading every display back and then drawing each of them through
//! GLES, where the driver spins rather than blocks, can spend that budget in
//! one unbroken run although every single piece is well inside it. After each
//! such piece the next frame therefore waits until the thread has slept. It
//! waits in the event loop, so input is still taken in, and the thread's own
//! count of voluntary context switches proves that the loop really slept; a
//! loop that never gets to sleep takes a bare one instead after
//! [`MAX_DEFERRALS`].

use std::{collections::HashMap, hash::Hash, time::Duration};

/// How long a deferred frame leaves the event loop to block.
pub(crate) const LOOP_REST: Duration = Duration::from_millis(1);
/// Times one output's frame waits in the loop before the thread sleeps on the
/// spot. Each output drawn ahead of it costs one.
pub(crate) const MAX_DEFERRALS: u8 = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BeforeFrame {
    /// The thread slept since the last long piece of work, or there was none.
    Draw,
    /// Draw it from a timer [`LOOP_REST`] from now.
    ArmTimer,
    Waiting,
    /// The loop has not slept for too long: sleep here, then draw.
    SleepThenDraw,
}

#[derive(Debug, Default)]
struct Deferral {
    armed: bool,
    count: u8,
}

/// Which outputs' frames wait for the loop thread to sleep.
#[derive(Debug)]
pub(crate) struct RealtimeRest<K> {
    /// The thread's voluntary context switches when its last long piece of
    /// work ended, while that work may still count against its next one.
    worked_at: Option<u64>,
    deferred: HashMap<K, Deferral>,
}

impl<K> Default for RealtimeRest<K> {
    fn default() -> Self {
        Self {
            worked_at: None,
            deferred: HashMap::new(),
        }
    }
}

impl<K: Eq + Hash + Copy> RealtimeRest<K> {
    /// A long piece of work just ended. `switches` is the thread's voluntary
    /// context switch count; a thread that cannot read it never defers.
    pub(crate) fn worked(&mut self, switches: Option<u64>) {
        self.worked_at = switches;
    }

    pub(crate) fn before_frame(&mut self, output: K, switches: Option<u64>) -> BeforeFrame {
        if self.worked_at.is_none() || self.worked_at != switches {
            self.worked_at = None;
            if let Some(deferral) = self.deferred.get_mut(&output) {
                deferral.count = 0;
                if !deferral.armed {
                    self.deferred.remove(&output);
                }
            }
            return BeforeFrame::Draw;
        }
        let deferral = self.deferred.entry(output).or_default();
        if deferral.armed {
            return BeforeFrame::Waiting;
        }
        if deferral.count >= MAX_DEFERRALS {
            return BeforeFrame::SleepThenDraw;
        }
        deferral.armed = true;
        deferral.count += 1;
        BeforeFrame::ArmTimer
    }

    /// `output`'s timer fired, or could not be armed.
    pub(crate) fn timer_over(&mut self, output: K) {
        if let Some(deferral) = self.deferred.get_mut(&output) {
            deferral.armed = false;
            if deferral.count == 0 {
                self.deferred.remove(&output);
            }
        }
    }

    pub(crate) fn slept(&mut self, output: K) {
        self.worked_at = None;
        self.deferred.remove(&output);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: u32 = 1;
    const B: u32 = 2;

    #[test]
    fn a_frame_is_drawn_at_once_without_earlier_work_or_after_a_sleep() {
        let mut rest = RealtimeRest::default();
        assert_eq!(rest.before_frame(A, Some(5)), BeforeFrame::Draw);
        rest.worked(Some(5));
        assert_eq!(rest.before_frame(A, Some(6)), BeforeFrame::Draw);
        // That sleep covers the frames after it until more work is done.
        assert_eq!(rest.before_frame(B, Some(6)), BeforeFrame::Draw);
    }

    #[test]
    fn each_redraw_after_a_capture_waits_for_its_own_sleep() {
        let mut rest = RealtimeRest::default();
        rest.worked(Some(5));
        assert_eq!(rest.before_frame(A, Some(5)), BeforeFrame::ArmTimer);
        assert_eq!(rest.before_frame(A, Some(5)), BeforeFrame::Waiting);
        assert_eq!(rest.before_frame(B, Some(5)), BeforeFrame::ArmTimer);

        // The loop slept; both timers fire in one dispatch.
        rest.timer_over(A);
        assert_eq!(rest.before_frame(A, Some(6)), BeforeFrame::Draw);
        rest.worked(Some(6));
        rest.timer_over(B);
        assert_eq!(rest.before_frame(B, Some(6)), BeforeFrame::ArmTimer);
        rest.timer_over(B);
        assert_eq!(rest.before_frame(B, Some(7)), BeforeFrame::Draw);
        assert!(rest.deferred.is_empty());
    }

    #[test]
    fn a_loop_that_never_sleeps_makes_the_thread_sleep_on_the_spot() {
        let mut rest = RealtimeRest::default();
        rest.worked(Some(5));
        for _ in 0..MAX_DEFERRALS {
            assert_eq!(rest.before_frame(A, Some(5)), BeforeFrame::ArmTimer);
            rest.timer_over(A);
        }
        assert_eq!(rest.before_frame(A, Some(5)), BeforeFrame::SleepThenDraw);
        rest.slept(A);
        assert_eq!(rest.before_frame(A, Some(5)), BeforeFrame::Draw);
        assert!(rest.deferred.is_empty());
    }

    #[test]
    fn an_unreadable_switch_count_never_holds_a_frame_back() {
        let mut rest = RealtimeRest::default();
        rest.worked(None);
        assert_eq!(rest.before_frame(A, None), BeforeFrame::Draw);
        rest.worked(Some(5));
        assert_eq!(rest.before_frame(A, None), BeforeFrame::Draw);
    }

    #[test]
    fn a_timer_left_by_a_frame_drawn_meanwhile_leaves_nothing_behind() {
        let mut rest = RealtimeRest::default();
        rest.worked(Some(5));
        assert_eq!(rest.before_frame(A, Some(5)), BeforeFrame::ArmTimer);
        assert_eq!(rest.before_frame(A, Some(6)), BeforeFrame::Draw);
        rest.timer_over(A);
        assert!(rest.deferred.is_empty());
    }
}
