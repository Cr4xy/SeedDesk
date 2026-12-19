//! All timing uses the shell's clock (Desk::now, Application::poll, Application::wait), never
//! Instant::now(), so TestWindow steps animations deterministically. Nothing holds its own timer;
//! Application::wait returns next_frame until idle.

use std::time::{Duration, Instant};

/// Motion asks for one frame per refresh of the fastest display the app's
/// windows are on. The shell adopts that rate every turn; before any display
/// rate is known, use [`seeddesk_ui::appearance::motion::UNREPORTED_FRAME_MICROS`].
#[must_use]
pub fn frame() -> Duration {
    Duration::from_micros(seeddesk_ui::appearance::motion::frame_micros())
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Easing {
    #[default]
    Linear,
    /// Quickly at first, settling into place: what arrives.
    Out,
    /// Slowly at first, then quickly: what leaves.
    In,
    /// Slowly at both ends: what moves from one place to another.
    InOut,
}

impl Easing {
    #[must_use]
    pub fn at(self, along: f32) -> f32 {
        let t = along.clamp(0.0, 1.0);
        match self {
            Self::Linear => t,
            Self::Out => 1.0 - (1.0 - t).powi(3),
            Self::In => t * t * t,
            Self::InOut => t * t * (3.0 - 2.0 * t),
        }
    }
}

#[must_use]
pub fn mix(from: f32, to: f32, progress: f32) -> f32 {
    from + (to - from) * progress
}

#[must_use]
pub fn next_frame(waits: impl IntoIterator<Item = Option<Duration>>) -> Option<Duration> {
    waits.into_iter().flatten().min()
}

/// One-shot 0.0-to-1.0 transition over a fixed length; stands at 1.0 (its end) both before start
/// and after completion.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Transition {
    length: Duration,
    easing: Easing,
    started: Option<Instant>,
}

impl Transition {
    #[must_use]
    pub const fn new(length: Duration, easing: Easing) -> Self {
        Self {
            length,
            easing,
            started: None,
        }
    }

    pub fn start(&mut self, now: Instant) {
        self.started = Some(now);
    }

    #[must_use]
    pub const fn started_at(mut self, now: Instant) -> Self {
        self.started = Some(now);
        self
    }

    pub fn finish(&mut self) {
        self.started = None;
    }

    #[must_use]
    pub fn started(&self) -> Option<Instant> {
        self.started
    }

    #[must_use]
    pub const fn length(&self) -> Duration {
        self.length
    }

    #[must_use]
    pub fn progress(&self, now: Instant) -> f32 {
        self.easing.at(self.along(now))
    }

    #[must_use]
    pub fn along(&self, now: Instant) -> f32 {
        let Some(started) = self.started else {
            return 1.0;
        };
        if self.length.is_zero() {
            return 1.0;
        }
        (now.saturating_duration_since(started).as_secs_f32() / self.length.as_secs_f32())
            .clamp(0.0, 1.0)
    }

    #[must_use]
    pub fn running(&self, now: Instant) -> bool {
        self.started
            .is_some_and(|started| now.saturating_duration_since(started) < self.length)
    }

    /// How long until the window has to show it again: a frame while it
    /// moves, and the very end of it exactly; nothing once it stands still.
    #[must_use]
    pub fn wait(&self, now: Instant) -> Option<Duration> {
        let started = self.started?;
        let left = (started + self.length).saturating_duration_since(now);
        (!left.is_zero()).then(|| left.min(frame()))
    }
}

/// 0.0-to-1.0-to-0.0 envelope over total duration `life`: rises over `rise`, holds, and falls over
/// the last `fall`; returns 0.0 before show and after `life`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Envelope {
    rise: Duration,
    life: Duration,
    fall: Duration,
    shown: Option<Instant>,
}

impl Envelope {
    /// Something shown for `life` in all, rising over the first `rise` of it
    /// and falling over the last `fall`.
    #[must_use]
    pub const fn new(rise: Duration, life: Duration, fall: Duration) -> Self {
        Self {
            rise,
            life,
            fall,
            shown: None,
        }
    }

    pub fn show(&mut self, now: Instant) {
        self.shown = Some(now);
    }

    pub fn hide(&mut self) {
        self.shown = None;
    }

    #[must_use]
    pub fn shown(&self) -> Option<Instant> {
        self.shown
    }

    #[must_use]
    pub fn strength(&self, now: Instant) -> f32 {
        let Some(shown) = self.shown else {
            return 0.0;
        };
        let age = now.saturating_duration_since(shown);
        if age >= self.life {
            return 0.0;
        }
        let rising = if self.rise.is_zero() {
            1.0
        } else {
            age.as_secs_f32() / self.rise.as_secs_f32()
        };
        let left = self.life - age;
        let falling = if self.fall.is_zero() {
            1.0
        } else {
            left.as_secs_f32() / self.fall.as_secs_f32()
        };
        rising.min(falling).clamp(0.0, 1.0)
    }

    #[must_use]
    pub fn visible(&self, now: Instant) -> bool {
        self.shown
            .is_some_and(|shown| now.saturating_duration_since(shown) < self.life)
    }

    /// How long until the window has to show it again: a frame while it
    /// rises or falls, the moment it starts to fall while it holds, and the
    /// moment it is gone; nothing once it is.
    #[must_use]
    pub fn wait(&self, now: Instant) -> Option<Duration> {
        let shown = self.shown?;
        let age = now.saturating_duration_since(shown);
        if age >= self.life {
            return None;
        }
        let falls = self.life.saturating_sub(self.fall);
        if age < self.rise || age >= falls {
            return Some((self.life - age).min(frame()));
        }
        Some(falls - age)
    }
}

/// Something that moves in fixed steps for as long as it runs — a spinner's
/// turn, a bar that creeps, a clock face — counted from the moment it was
/// started.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Beat {
    step: Duration,
    started: Option<Instant>,
}

impl Beat {
    #[must_use]
    pub const fn new(step: Duration) -> Self {
        Self {
            step,
            started: None,
        }
    }

    pub fn run(&mut self, now: Instant) {
        if self.started.is_none() {
            self.started = Some(now);
        }
    }

    pub fn stop(&mut self) {
        self.started = None;
    }

    #[must_use]
    pub const fn running(&self) -> bool {
        self.started.is_some()
    }

    #[must_use]
    pub fn steps(&self, now: Instant) -> u64 {
        let Some(started) = self.started else {
            return 0;
        };
        if self.step.is_zero() {
            return 0;
        }
        let elapsed = now.saturating_duration_since(started).as_nanos();
        u64::try_from(elapsed / self.step.as_nanos()).unwrap_or(u64::MAX)
    }

    #[must_use]
    pub fn elapsed(&self, now: Instant) -> Duration {
        self.started.map_or(Duration::ZERO, |started| {
            now.saturating_duration_since(started)
        })
    }

    #[must_use]
    pub fn wait(&self, now: Instant) -> Option<Duration> {
        let started = self.started?;
        if self.step.is_zero() {
            return None;
        }
        let next = self.steps(now).saturating_add(1);
        let at = started + self.step * u32::try_from(next).unwrap_or(u32::MAX);
        Some(at.saturating_duration_since(now))
    }

    /// Where in each `period` it stands at `now`, from nothing to whole: what
    /// a light running along a wire or a pulse is drawn at.
    #[must_use]
    pub fn phase(&self, now: Instant, period: Duration) -> f32 {
        if period.is_zero() {
            return 0.0;
        }
        let elapsed = self.elapsed(now).as_nanos();
        let into = elapsed % period.as_nanos();
        (into as f64 / period.as_nanos() as f64) as f32
    }
}

#[cfg(test)]
mod tests {
    use super::{frame, next_frame, Beat, Easing, Envelope, Transition};
    use std::time::{Duration, Instant};

    fn ms(millis: u64) -> Duration {
        Duration::from_millis(millis)
    }

    #[test]
    fn every_easing_starts_at_nothing_and_ends_whole() {
        for easing in [Easing::Linear, Easing::Out, Easing::In, Easing::InOut] {
            assert_eq!(easing.at(0.0), 0.0, "{easing:?}");
            assert_eq!(easing.at(1.0), 1.0, "{easing:?}");
            assert_eq!(easing.at(-1.0), 0.0, "{easing:?} before its start");
            assert_eq!(easing.at(2.0), 1.0, "{easing:?} after its end");
        }
        assert!(Easing::Out.at(0.5) > 0.5, "what arrives is mostly there");
        assert!(
            Easing::In.at(0.5) < 0.5,
            "what leaves is mostly still there"
        );
        assert_eq!(Easing::InOut.at(0.5), 0.5);
    }

    #[test]
    fn a_transition_stands_at_its_end_until_it_is_started() {
        let origin = Instant::now();
        let mut opening = Transition::new(ms(200), Easing::Linear);
        assert_eq!(opening.progress(origin), 1.0);
        assert_eq!(opening.wait(origin), None);
        opening.start(origin);
        assert_eq!(opening.progress(origin), 0.0);
        assert_eq!(opening.progress(origin + ms(50)), 0.25);
        assert!(opening.running(origin + ms(199)));
        assert_eq!(opening.progress(origin + ms(200)), 1.0);
        assert!(!opening.running(origin + ms(200)));
    }

    #[test]
    fn a_transition_asks_for_a_frame_while_it_moves_and_its_end_exactly() {
        let origin = Instant::now();
        let opening = Transition::new(ms(40), Easing::Out).started_at(origin);
        assert_eq!(opening.wait(origin), Some(frame()));
        assert_eq!(opening.wait(origin + ms(30)), Some(ms(10)), "its very end");
        assert_eq!(opening.wait(origin + ms(40)), None);
    }

    #[test]
    fn what_moves_is_drawn_at_every_refresh_of_the_fastest_display() {
        use seeddesk_ui::appearance::motion::{adopt_refresh, UNREPORTED_FRAME_MICROS};
        let origin = Instant::now();
        let opening = Transition::new(ms(400), Easing::Out).started_at(origin);
        let mut notice = Envelope::new(ms(100), ms(1000), ms(200));
        notice.show(origin);
        assert_eq!(
            frame(),
            Duration::from_micros(UNREPORTED_FRAME_MICROS),
            "on no display yet"
        );

        adopt_refresh(Some(144_000));
        let refresh = Duration::from_micros(6_945);
        assert_eq!(frame(), refresh);
        assert_eq!(opening.wait(origin), Some(refresh));
        assert_eq!(
            notice.wait(origin + ms(50)),
            Some(refresh),
            "while it rises"
        );
        assert_eq!(
            next_frame([opening.wait(origin), notice.wait(origin)]),
            Some(refresh)
        );

        adopt_refresh(Some(60_000));
        assert_eq!(opening.wait(origin), Some(Duration::from_micros(16_667)));
        adopt_refresh(None);
        assert_eq!(frame(), Duration::from_micros(UNREPORTED_FRAME_MICROS));
    }

    #[test]
    fn an_envelope_rises_holds_and_falls_within_its_life() {
        let origin = Instant::now();
        let mut notice = Envelope::new(ms(100), ms(1000), ms(200));
        assert_eq!(notice.strength(origin), 0.0, "not shown yet");
        notice.show(origin);
        assert_eq!(notice.strength(origin + ms(50)), 0.5);
        assert_eq!(notice.strength(origin + ms(500)), 1.0);
        assert_eq!(notice.strength(origin + ms(900)), 0.5);
        assert_eq!(notice.strength(origin + ms(1000)), 0.0);
        assert!(!notice.visible(origin + ms(1000)));
        assert_eq!(
            notice.wait(origin + ms(50)),
            Some(frame()),
            "while it rises"
        );
        assert_eq!(
            notice.wait(origin + ms(300)),
            Some(ms(500)),
            "while it holds, until it starts to fall"
        );
        assert_eq!(notice.wait(origin + ms(990)), Some(ms(10)));
        assert_eq!(notice.wait(origin + ms(1000)), None);
    }

    #[test]
    fn a_beat_counts_whole_steps_and_wakes_for_the_next() {
        let origin = Instant::now();
        let mut spinner = Beat::new(ms(80));
        assert_eq!(spinner.wait(origin), None, "not running");
        spinner.run(origin);
        assert_eq!(spinner.steps(origin + ms(79)), 0);
        assert_eq!(spinner.steps(origin + ms(160)), 2);
        assert_eq!(spinner.wait(origin + ms(100)), Some(ms(60)));
        spinner.run(origin + ms(100));
        assert_eq!(
            spinner.steps(origin + ms(160)),
            2,
            "running again keeps its count"
        );
        assert_eq!(spinner.phase(origin + ms(120), ms(240)), 0.5);
        spinner.stop();
        assert_eq!(spinner.steps(origin + ms(160)), 0);
    }

    #[test]
    fn the_window_wakes_for_whatever_moves_soonest() {
        assert_eq!(next_frame([None, Some(ms(40)), Some(ms(16))]), Some(ms(16)));
        assert_eq!(next_frame([None, None]), None);
    }
}
