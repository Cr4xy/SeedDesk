//! What the broker itself sees of every application's frames.
//!
//! An application can measure its own drawing, and the ones that do report far
//! more than this can: which stage of a frame was slow, and why. But a
//! measurement an application has to remember to make is absent exactly where
//! it is needed — in the window nobody instrumented, in the work that happens
//! outside the span somebody chose to wrap, and in every program this
//! repository does not build. The broker needs none of that cooperation. It
//! receives every submitted frame, knows which display clocks each window,
//! delivers every click, and the kernel tells it how long the client's main
//! thread has been running. This module turns those four facts into three
//! measurements per application:
//!
//! - **work** — the main-thread CPU time a client spent between one frame and
//!   the next. A frame whose work exceeds one refresh period of the display
//!   that clocks its window is *late*: that client could not have kept up with
//!   that display however the frame was scheduled. This is the same deadline an
//!   application's own monitor applies, measured from outside, and it includes
//!   the input handling and layout a draw function's stopwatch never sees.
//! - **pacing** — how many refresh periods passed between consecutive frames
//!   while the window was updating continuously. This describes and never
//!   judges: a video at sixty frames a second on a faster display is two and a
//!   half periods apart by design.
//! - **input response** — how long after a click, a key or a scroll the client
//!   showed its next frame.
//!
//! # Why CPU time decides, and wall time only describes
//!
//! From outside, a client that was slow and a client that had nothing to draw
//! look identical: both show their next frame late. Every wall-clock rule that
//! tells them apart is a guess, and each guess has an ordinary window it gets
//! wrong — the pointer sweeping a list redraws its highlight twenty times a
//! second and is not an animation missing its deadline. CPU time is not a
//! guess. An idle client accrues none, so a late frame is charged to the
//! application only when its main thread was running for more than a refresh
//! period to produce it.
//!
//! The cost is stated rather than hidden. A client that draws off its main
//! thread, waits for the GPU, or blocks on a file accrues no main-thread CPU
//! while it is late, so it is described by its pacing and its input response
//! without charging that waiting or worker time as main-thread work. Even a
//! measured frame can therefore understate total drawing cost. `measured_frames`
//! against `frames` describes availability of the CPU verdict, and `unmeasured`
//! explains why the other frames could not receive one.
//!
//! # No user content
//!
//! Every key is an application identity the desktop generation declared in its
//! registry, or [`UNREGISTERED_APPLICATION`] for everything else. A browser and
//! a game are therefore one anonymous row: nothing about what either is showing
//! — no title, no address, no process name, no PID — can reach this record,
//! because nothing here reads any of it. Every value is a count or a duration.

use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::performance::{CadenceDistribution, FlipCadenceReport, Measurement, PhaseReport};

/// The one key shared by every client the application registry does not know.
pub const UNREGISTERED_APPLICATION: &str = "unregistered";

/// The longest gap between two frames that still reads as one continuous
/// update. Pacing is measured only inside it: a window redrawn once a second
/// is not presenting every hundred-and-forty-fourth refresh of an animation.
pub const CONTINUOUS_UPDATE_GAP: Duration = Duration::from_millis(100);

/// How long a client has to have received no input before the next input is
/// read as waking it.
pub const QUIET_BEFORE_WAKE: Duration = Duration::from_millis(100);

/// Longest span a frame's CPU work is attributed over; beyond 1s, idle timer wakeups accumulate
/// into false overruns, so the frame gets no verdict.
pub const WORK_ATTRIBUTION_SPAN: Duration = Duration::from_secs(1);

/// The response time above which an answered input is slow. A tenth of a
/// second is where a person stops reading a reaction as immediate.
pub const SLOW_INPUT_RESPONSE: Duration = Duration::from_millis(100);

/// How long an input nothing answered still waits for a frame once another
/// one arrives. Most clicks that change nothing are followed by one that does,
/// and measuring that second answer from the first click would hide it.
pub const UNANSWERED_INPUT_LIFETIME: Duration = Duration::from_secs(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClientMark {
    /// Monotonic time.
    pub at: Duration,
    /// CPU nanoseconds the client's main thread had used, when the broker
    /// could read them.
    pub cpu_ns: Option<u64>,
}

impl ClientMark {
    fn cpu_since(self, earlier: Self) -> Option<u64> {
        Some(self.cpu_ns?.saturating_sub(earlier.cpu_ns?))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputKind {
    /// A button, a key or a scroll: input a person expects an answer to.
    Discrete,
    /// Pointer motion, which most of a window ignores. It can wake a client,
    /// but no frame is ever read as its answer.
    Motion,
}

/// Tracks input per client rather than per surface, because the answering surface (menu, dialog,
/// tooltip) often did not exist when the input occurred.
#[derive(Debug, Default)]
pub struct InputTracker {
    /// The earliest discrete input no frame has followed yet.
    unanswered: Option<ClientMark>,
    /// The input that ended this client's most recent quiet spell.
    woken: Option<ClientMark>,
    last_input_at: Option<Duration>,
}

impl InputTracker {
    /// Notes one delivered input. The client's clocks are read only when this
    /// delivery is one a later frame will be measured from, so a pointer
    /// crossing a window costs one comparison per motion and no system call.
    pub fn delivered(
        &mut self,
        kind: InputKind,
        at: Duration,
        read_cpu: impl FnOnce() -> Option<u64>,
    ) {
        let wakes = self
            .last_input_at
            .is_none_or(|last| at.saturating_sub(last) >= QUIET_BEFORE_WAKE);
        let awaits_answer = kind == InputKind::Discrete
            && self
                .unanswered
                .is_none_or(|mark| at.saturating_sub(mark.at) > UNANSWERED_INPUT_LIFETIME);
        self.last_input_at = Some(at);
        if !wakes && !awaits_answer {
            return;
        }
        let mark = ClientMark {
            at,
            cpu_ns: read_cpu(),
        };
        if wakes {
            self.woken = Some(mark);
        }
        if awaits_answer {
            self.unanswered = Some(mark);
        }
    }
}

#[derive(Debug, Default)]
pub struct FrameTracker {
    previous: Option<ClientMark>,
    /// The refresh period of the output assigned by the broker, independently
    /// of callback requests. A window spanning two displays hears one clock.
    period: Option<Duration>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputResponse {
    /// The frame followed the input by this long, and either that was
    /// immediate or the client was working for most of it.
    Answered { elapsed: Duration, slow: bool },
    /// The frame followed the input late while the client's main thread was
    /// mostly idle or unreadable. Nothing ties that frame to that input: the
    /// click may have changed nothing, and the frame may be a caret blinking.
    Unattributed,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FrameObservation {
    /// Refresh periods since the previous frame, inside a continuous update.
    pub pacing_periods: Option<u64>,
    /// Main-thread CPU time attributed to this frame, and the refresh period
    /// it is measured against.
    pub work: Option<(Duration, Duration)>,
    pub unmeasured: Option<UnmeasuredReason>,
    pub response: Option<InputResponse>,
}

/// Fixed, content-free reasons a submitted frame has no CPU-work verdict.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnmeasuredReason {
    NoDeadline,
    NoPriorFrame,
    UnavailableClock,
    IdleSpan,
}

/// Counts are mutually exclusive, in the precedence listed here. Older
/// snapshots have no reason report, rather than reporting invented zeros.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UnmeasuredFramesReport {
    pub no_deadline: u64,
    pub no_prior_frame: u64,
    pub unavailable_clock: u64,
    pub idle_span: u64,
}

impl UnmeasuredFramesReport {
    fn record(&mut self, reason: UnmeasuredReason) {
        let count = match reason {
            UnmeasuredReason::NoDeadline => &mut self.no_deadline,
            UnmeasuredReason::NoPriorFrame => &mut self.no_prior_frame,
            UnmeasuredReason::UnavailableClock => &mut self.unavailable_clock,
            UnmeasuredReason::IdleSpan => &mut self.idle_span,
        };
        *count = count.saturating_add(1);
    }

    fn merge(&mut self, other: &Self) {
        self.no_deadline = self.no_deadline.saturating_add(other.no_deadline);
        self.no_prior_frame = self.no_prior_frame.saturating_add(other.no_prior_frame);
        self.unavailable_clock = self
            .unavailable_clock
            .saturating_add(other.unavailable_clock);
        self.idle_span = self.idle_span.saturating_add(other.idle_span);
    }
}

impl FrameObservation {
    #[must_use]
    pub fn late(&self) -> bool {
        self.work.is_some_and(|(work, period)| work > period)
    }
}

impl FrameTracker {
    /// Updates the broker-selected deadline. A changed or removed deadline
    /// starts a new span: CPU and pacing must not straddle different clocks.
    pub fn set_deadline(&mut self, period: Option<Duration>) {
        let period = period.filter(|period| !period.is_zero());
        if self.period != period {
            self.reset();
            self.period = period;
        }
    }

    /// Starts a new span when the selected output changes, even at the same Hz.
    pub fn reset(&mut self) {
        self.previous = None;
    }

    pub fn frame(&mut self, frame: ClientMark, input: &mut InputTracker) -> FrameObservation {
        let mut observation = FrameObservation {
            unmeasured: Some(if self.period.is_none() {
                UnmeasuredReason::NoDeadline
            } else if self.previous.is_none() {
                UnmeasuredReason::NoPriorFrame
            } else {
                UnmeasuredReason::UnavailableClock
            }),
            ..Default::default()
        };
        let unanswered = input.unanswered.take();
        let woken = input.woken.take();
        if let (Some(previous), Some(period)) = (self.previous, self.period) {
            let gap = frame.at.saturating_sub(previous.at);
            if gap <= CONTINUOUS_UPDATE_GAP {
                observation.pacing_periods = Some(whole_periods(gap, period));
            }
            // Use the latest pre-frame mark so work can be understated but never charged to prior
            // activity.
            let start = [woken, unanswered]
                .into_iter()
                .flatten()
                .filter(|mark| mark.at <= frame.at)
                .fold(
                    previous,
                    |latest, mark| {
                        if mark.at > latest.at {
                            mark
                        } else {
                            latest
                        }
                    },
                );
            let span = frame.at.saturating_sub(start.at);
            if let Some(cpu_ns) = frame.cpu_since(start) {
                // Thread CPU readings lag up to a scheduler tick and can exceed wall span; clamp to
                // span.
                let work = Duration::from_nanos(cpu_ns).min(span);
                // Attribute > WORK_ATTRIBUTION_SPAN only when CPU >= 50% (client froze, not idle
                // timer wakeups).
                if span <= WORK_ATTRIBUTION_SPAN || work * 2 >= span {
                    observation.work = Some((work, period));
                    observation.unmeasured = None;
                } else {
                    observation.unmeasured = Some(UnmeasuredReason::IdleSpan);
                }
            }
        }
        if let Some(unanswered) = unanswered.filter(|mark| mark.at <= frame.at) {
            let elapsed = frame.at.saturating_sub(unanswered.at);
            let slow = elapsed > SLOW_INPUT_RESPONSE;
            let working = frame
                .cpu_since(unanswered)
                .is_some_and(|cpu_ns| Duration::from_nanos(cpu_ns) * 2 >= elapsed);
            observation.response = Some(if !slow || working {
                InputResponse::Answered { elapsed, slow }
            } else {
                InputResponse::Unattributed
            });
        }
        self.previous = Some(frame);
        observation
    }
}

fn whole_periods(gap: Duration, period: Duration) -> u64 {
    let period = period.as_nanos().max(1);
    let periods = (gap.as_nanos() + period / 2) / period;
    u64::try_from(periods).unwrap_or(u64::MAX).max(1)
}

#[derive(Clone, Debug, Default)]
pub struct ApplicationFrames {
    frames: u64,
    late_frames: u64,
    unmeasured: UnmeasuredFramesReport,
    work: Measurement,
    /// The frame that overran its refresh period by the largest multiple, as
    /// work and period nanoseconds.
    worst: Option<(u64, u64)>,
    pacing: CadenceDistribution,
    responses: Measurement,
    slow_responses: u64,
    unattributed_responses: u64,
}

impl ApplicationFrames {
    pub fn record(&mut self, observation: &FrameObservation) {
        self.frames = self.frames.saturating_add(1);
        if let Some(reason) = observation.unmeasured {
            self.unmeasured.record(reason);
        }
        if let Some(periods) = observation.pacing_periods {
            self.pacing.record(periods);
        }
        if let Some((work, period)) = observation.work {
            let work_ns = nanoseconds(work);
            let period_ns = nanoseconds(period).max(1);
            self.work.record(work_ns);
            if observation.late() {
                self.late_frames = self.late_frames.saturating_add(1);
            }
            if self
                .worst
                .is_none_or(|worst| overrun_exceeds((work_ns, period_ns), worst))
            {
                self.worst = Some((work_ns, period_ns));
            }
        }
        match observation.response {
            Some(InputResponse::Answered { elapsed, slow }) => {
                self.responses.record(nanoseconds(elapsed));
                if slow {
                    self.slow_responses = self.slow_responses.saturating_add(1);
                }
            }
            Some(InputResponse::Unattributed) => {
                self.unattributed_responses = self.unattributed_responses.saturating_add(1);
            }
            None => {}
        }
    }

    pub fn merge(&mut self, other: &Self) {
        self.frames = self.frames.saturating_add(other.frames);
        self.late_frames = self.late_frames.saturating_add(other.late_frames);
        self.work.merge(&other.work);
        self.unmeasured.merge(&other.unmeasured);
        if let Some(candidate) = other.worst {
            if self
                .worst
                .is_none_or(|worst| overrun_exceeds(candidate, worst))
            {
                self.worst = Some(candidate);
            }
        }
        self.pacing.merge(&other.pacing);
        self.responses.merge(&other.responses);
        self.slow_responses = self.slow_responses.saturating_add(other.slow_responses);
        self.unattributed_responses = self
            .unattributed_responses
            .saturating_add(other.unattributed_responses);
    }

    #[must_use]
    pub fn report(&self) -> ApplicationFramesReport {
        let work = self.work.report();
        ApplicationFramesReport {
            frames: self.frames,
            measured_frames: work.count,
            unmeasured: Some(self.unmeasured.clone()),
            late_frames: self.late_frames,
            work,
            worst_work_ms: self.worst.map(|(work_ns, _)| milliseconds(work_ns)),
            worst_period_ms: self.worst.map(|(_, period_ns)| milliseconds(period_ns)),
            pacing: self.pacing.report(),
            input: InputResponseReport {
                slow: self.slow_responses,
                unattributed: self.unattributed_responses,
                answered: self.responses.report(),
            },
        }
    }
}

fn overrun_exceeds(candidate: (u64, u64), worst: (u64, u64)) -> bool {
    u128::from(candidate.0) * u128::from(worst.1) > u128::from(worst.0) * u128::from(candidate.1)
}

fn nanoseconds(duration: Duration) -> u64 {
    u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX)
}

fn milliseconds(nanoseconds: u64) -> f64 {
    nanoseconds as f64 / 1_000_000.0
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApplicationFramesReport {
    /// Every frame the broker received for this application's windows, menus
    /// and other surfaces that are part of the desktop. Cursors and drag icons
    /// are not frames of a window and are not counted.
    pub frames: u64,
    /// The frames whose work could be attributed. The rest followed too long a
    /// silence, lacked a deadline or prior frame, or had no readable CPU clock.
    pub measured_frames: u64,
    /// Absent in older records. Current records explain every unmeasured frame.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unmeasured: Option<UnmeasuredFramesReport>,
    /// Measured frames whose work exceeded one refresh period of the display
    /// clocking them.
    pub late_frames: u64,
    /// Main-thread CPU time per measured frame. `cpu_ms` is absent because
    /// every figure here already is CPU time.
    pub work: PhaseReport,
    /// The measured frame that overran its refresh period by the largest
    /// multiple, beside that period.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worst_work_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worst_period_ms: Option<f64>,
    /// Refresh periods between consecutive frames of a continuous update.
    pub pacing: FlipCadenceReport,
    pub input: InputResponseReport,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InputResponseReport {
    /// Answered inputs that took longer than [`SLOW_INPUT_RESPONSE`] while the
    /// client's main thread was working for most of that time.
    pub slow: u64,
    /// Inputs followed by a late frame the client was not visibly working
    /// towards, which are counted here and left out of `answered`.
    pub unattributed: u64,
    /// From a delivered click, key or scroll to the client's next frame.
    pub answered: PhaseReport,
}

#[cfg(test)]
mod tests {
    use super::*;

    const PERIOD_144: Duration = Duration::from_nanos(6_944_444);

    fn ms(milliseconds: u64) -> Duration {
        Duration::from_millis(milliseconds)
    }

    fn mark(at_ms: u64, cpu_ms: u64) -> ClientMark {
        ClientMark {
            at: ms(at_ms),
            cpu_ns: Some(cpu_ms * 1_000_000),
        }
    }

    fn clocked() -> FrameTracker {
        let mut tracker = FrameTracker::default();
        tracker.set_deadline(Some(PERIOD_144));
        tracker
    }

    fn started() -> (FrameTracker, InputTracker) {
        let mut tracker = clocked();
        let mut input = InputTracker::default();
        tracker.frame(mark(0, 0), &mut input);
        (tracker, input)
    }

    fn answered(elapsed_ms: u64, slow: bool) -> Option<InputResponse> {
        Some(InputResponse::Answered {
            elapsed: ms(elapsed_ms),
            slow,
        })
    }

    fn obs(
        pacing_periods: u64,
        work_ms: u64,
        period: Duration,
        response: Option<InputResponse>,
    ) -> FrameObservation {
        FrameObservation {
            unmeasured: None,
            pacing_periods: Some(pacing_periods),
            work: Some((ms(work_ms), period)),
            response,
        }
    }

    #[test]
    fn a_client_that_works_longer_than_a_refresh_is_late_with_no_cooperation() {
        let mut tracker = clocked();
        let mut input = InputTracker::default();
        assert_eq!(
            tracker.frame(mark(0, 0), &mut input),
            FrameObservation {
                unmeasured: Some(UnmeasuredReason::NoPriorFrame),
                ..Default::default()
            },
            "a first frame follows nothing and measures nothing"
        );
        let frame = tracker.frame(mark(14, 14), &mut input);
        assert_eq!(frame.work, Some((ms(14), PERIOD_144)));
        assert!(frame.late());
        assert_eq!(frame.pacing_periods, Some(2));
    }

    #[test]
    fn sparse_redraws_by_a_fast_client_are_never_late() {
        // A pointer sweeping a list: a new highlight every 25 ms, each drawn
        // in two. The frames are far apart and the client was idle between
        // them, which no wall-clock rule can tell from a slow client.
        let (mut tracker, mut input) = started();
        // The pointer arrives, which wakes the client; after that the sweep is
        // continuous and no motion inside it reads a clock.
        input.delivered(InputKind::Motion, ms(10), || Some(0));
        for step in 1..=20_u64 {
            input.delivered(InputKind::Motion, ms(step * 25 - 3), || {
                panic!("motion inside a sweep needs no clock reading")
            });
            let frame = tracker.frame(mark(step * 25, step * 2), &mut input);
            assert_eq!(frame.work, Some((ms(2), PERIOD_144)));
            assert!(!frame.late());
            assert_eq!(frame.pacing_periods, Some(4), "described, not judged");
        }
    }

    #[test]
    fn idle_wakeups_across_a_long_silence_are_not_charged_to_the_next_frame() {
        let (mut tracker, mut input) = started();
        let frame = tracker.frame(mark(60_000, 13), &mut input);
        assert_eq!(frame.work, None);
        assert!(!frame.late());
        assert_eq!(frame.pacing_periods, None);
    }

    #[test]
    fn a_click_after_a_long_silence_bounds_the_work_it_caused() {
        let (mut tracker, mut input) = started();
        input.delivered(InputKind::Discrete, ms(60_000), || Some(12_000_000));
        let frame = tracker.frame(mark(60_014, 26), &mut input);
        assert_eq!(frame.work, Some((ms(14), PERIOD_144)));
        assert!(frame.late());
        assert_eq!(frame.response, answered(14, false));
    }

    #[test]
    fn the_input_that_ends_a_quiet_spell_bounds_work_but_motion_inside_one_does_not() {
        let (mut tracker, mut input) = started();
        input.delivered(InputKind::Motion, ms(10_000), || Some(5_000_000));
        for step in 1..=50_u64 {
            input.delivered(InputKind::Motion, ms(10_000 + step * 10), || {
                panic!("continued motion is not a wake")
            });
        }
        let frame = tracker.frame(mark(10_510, 8), &mut input);
        assert_eq!(frame.work, Some((ms(3), PERIOD_144)));
        assert_eq!(frame.response, None, "no frame answers pointer motion");
    }

    #[test]
    fn a_slow_answer_counts_only_while_the_client_was_working() {
        let (mut tracker, mut input) = started();
        input.delivered(InputKind::Discrete, ms(1_000), || Some(0));
        let frozen = tracker.frame(mark(4_000, 2_900), &mut input);
        assert_eq!(frozen.response, answered(3_000, true));
        assert_eq!(
            frozen.work,
            Some((ms(2_900), PERIOD_144)),
            "a span that long is attributed because the client worked through it"
        );
        // A click on nothing, followed half a second later by a caret blink.
        input.delivered(InputKind::Discrete, ms(5_000), || Some(2_900_000_000));
        let blink = tracker.frame(mark(5_500, 2_901), &mut input);
        assert_eq!(blink.response, Some(InputResponse::Unattributed));
    }

    #[test]
    fn only_the_earliest_unanswered_input_is_measured() {
        let (mut tracker, mut input) = started();
        input.delivered(InputKind::Discrete, ms(1_000), || Some(0));
        input.delivered(InputKind::Discrete, ms(1_040), || {
            panic!("a second input before any frame reads no clock")
        });
        let frame = tracker.frame(mark(1_050, 45), &mut input);
        assert_eq!(frame.response, answered(50, false));
        assert_eq!(tracker.frame(mark(1_057, 50), &mut input).response, None);
    }

    #[test]
    fn a_click_that_changed_nothing_does_not_hide_the_answer_to_the_next_one() {
        let (mut tracker, mut input) = started();
        input.delivered(InputKind::Discrete, ms(1_000), || Some(0));
        input.delivered(InputKind::Discrete, ms(9_000), || Some(1_000_000));
        let frame = tracker.frame(mark(9_005, 4), &mut input);
        assert_eq!(frame.response, answered(5, false));
    }

    #[test]
    fn a_client_without_a_readable_clock_is_described_and_never_judged() {
        let mut input = InputTracker::default();
        let mut tracker = clocked();
        let unreadable = |at_ms| ClientMark {
            at: ms(at_ms),
            cpu_ns: None,
        };
        tracker.frame(unreadable(0), &mut input);
        input.delivered(InputKind::Discrete, ms(10), || None);
        let frame = tracker.frame(unreadable(21), &mut input);
        assert_eq!(frame.work, None);
        assert_eq!(frame.pacing_periods, Some(3));
        assert_eq!(frame.response, answered(11, false));
        input.delivered(InputKind::Discrete, ms(100), || None);
        assert_eq!(
            tracker.frame(unreadable(900), &mut input).response,
            Some(InputResponse::Unattributed)
        );
    }

    #[test]
    fn a_window_no_display_has_clocked_yet_measures_nothing_against_a_guess() {
        let mut input = InputTracker::default();
        let mut tracker = FrameTracker::default();
        tracker.set_deadline(Some(Duration::ZERO));
        tracker.frame(mark(0, 0), &mut input);
        let frame = tracker.frame(mark(14, 14), &mut input);
        assert_eq!(frame.work, None);
        assert_eq!(frame.pacing_periods, None);
    }

    #[test]
    fn work_never_exceeds_the_span_it_was_measured_over() {
        let (mut tracker, mut input) = started();
        // A stale first reading makes the difference a tick larger than the
        // time that passed; an on-clock frame must not become late by it.
        let frame = tracker.frame(
            ClientMark {
                at: PERIOD_144,
                cpu_ns: Some(7_900_000),
            },
            &mut input,
        );
        assert_eq!(frame.work, Some((PERIOD_144, PERIOD_144)));
        assert!(!frame.late());
    }

    #[test]
    fn the_report_carries_counts_distributions_and_the_worst_overrun() {
        let mut frames = ApplicationFrames::default();
        let period_60 = Duration::from_nanos(16_666_667);
        frames.record(&FrameObservation::default());
        frames.record(&obs(2, 14, PERIOD_144, answered(150, true)));
        // Longer in milliseconds, but a smaller multiple of its own display.
        frames.record(&obs(1, 20, period_60, Some(InputResponse::Unattributed)));
        frames.record(&obs(1, 2, PERIOD_144, None));
        let mut merged = ApplicationFrames::default();
        merged.merge(&frames);
        let report = merged.report();
        assert_eq!(report.frames, 4);
        assert_eq!(report.measured_frames, 3);
        assert_eq!(report.late_frames, 2);
        assert_eq!(report.worst_work_ms, Some(14.0));
        assert!((report.worst_period_ms.unwrap() - 6.944_444).abs() < 1e-6);
        assert_eq!(report.pacing.intervals, 3);
        assert_eq!(report.pacing.on_clock, 2);
        assert_eq!(report.pacing.max_periods, 2);
        assert_eq!(report.input.slow, 1);
        assert_eq!(report.input.unattributed, 1);
        assert_eq!(report.input.answered.count, 1);
        assert!(report.work.cpu_ms.is_none());
        let json = serde_json::to_string(&report).unwrap();
        assert_eq!(
            serde_json::from_str::<ApplicationFramesReport>(&json).unwrap(),
            report
        );
    }
    #[test]
    fn every_unmeasured_frame_has_one_reason_and_old_reports_remain_readable() {
        let mut tracker = FrameTracker::default();
        let mut input = InputTracker::default();
        let mut frames = ApplicationFrames::default();
        let mut record = |tracker: &mut FrameTracker, at, cpu, reason| {
            let observation = tracker.frame(
                ClientMark {
                    at: ms(at),
                    cpu_ns: cpu,
                },
                &mut input,
            );
            assert_eq!(observation.unmeasured, Some(reason));
            assert!(observation.work.is_none());
            frames.record(&observation);
        };
        record(&mut tracker, 0, None, UnmeasuredReason::NoDeadline);
        tracker.set_deadline(Some(PERIOD_144));
        record(&mut tracker, 10, None, UnmeasuredReason::NoPriorFrame);
        record(
            &mut tracker,
            20,
            Some(1_000_000),
            UnmeasuredReason::UnavailableClock,
        );
        record(
            &mut tracker,
            60_020,
            Some(14_000_000),
            UnmeasuredReason::IdleSpan,
        );
        let observation = tracker.frame(mark(60_034, 28), &mut input);
        assert!(observation.late());
        assert_eq!(observation.unmeasured, None);
        frames.record(&observation);
        let mut merged = ApplicationFrames::default();
        merged.merge(&frames);
        merged.merge(&frames);
        let report = merged.report();
        assert_eq!(report.frames, 10);
        assert_eq!(report.measured_frames, 2);
        assert_eq!(
            report.unmeasured,
            Some(UnmeasuredFramesReport {
                no_deadline: 2,
                no_prior_frame: 2,
                unavailable_clock: 2,
                idle_span: 2,
            })
        );
        let mut json = serde_json::to_value(&report).unwrap();
        assert_eq!(
            serde_json::from_value::<ApplicationFramesReport>(json.clone()).unwrap(),
            report
        );
        json.as_object_mut().unwrap().remove("unmeasured");
        let old = serde_json::from_value::<ApplicationFramesReport>(json).unwrap();
        assert_eq!(old.unmeasured, None);
        assert_eq!(old.measured_frames, report.measured_frames);
    }

    #[test]
    fn changing_or_removing_the_deadline_restarts_both_work_and_pacing() {
        let (mut tracker, mut input) = started();
        tracker.set_deadline(Some(ms(16)));
        let changed = tracker.frame(mark(14, 14), &mut input);
        assert_eq!(changed.unmeasured, Some(UnmeasuredReason::NoPriorFrame));
        assert_eq!(changed.pacing_periods, None);
        assert_eq!(
            tracker.frame(mark(28, 28), &mut input).work,
            Some((ms(14), ms(16)))
        );
        tracker.set_deadline(None);
        assert_eq!(
            tracker.frame(mark(42, 42), &mut input).unmeasured,
            Some(UnmeasuredReason::NoDeadline)
        );
        tracker.set_deadline(Some(ms(16)));
        assert_eq!(
            tracker.frame(mark(56, 56), &mut input).unmeasured,
            Some(UnmeasuredReason::NoPriorFrame)
        );
    }
}
