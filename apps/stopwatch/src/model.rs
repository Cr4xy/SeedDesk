//! Pure time-model: callers supply wall-clock `now` so tests need no sleeping and window/background
//! processes agree across restarts without a shared monotonic clock. All subtractions saturate so
//! backward wall-clock jumps never underflow.

use serde::{Deserialize, Serialize};
use std::collections::TryReserveError;

use crate::format::Millis;

/// A moment, as milliseconds since the Unix epoch.
pub type Moment = u64;

/// The one document shape this app writes. A file naming a later one is
/// refused whole rather than half believed; the one before it is read and
/// carried across, in [`crate::store`].
pub const SCHEMA: u32 = 3;

/// What a countdown is called when nobody has called it anything, and the
/// stem every countdown after the first is numbered from.
pub const DEFAULT_NAME: &str = "Countdown";

/// Everything this app knows, as it is written down between one window and the
/// next and between the window and the background half.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Session {
    #[serde(default)]
    pub stopwatch: Stopwatch,
    /// Countdowns in insertion order; never empty after `Session::normalize` so a window always has
    /// one ready to set.
    #[serde(default)]
    pub countdowns: Vec<Timer>,
    /// What a new countdown is set for before anybody types anything, so that
    /// the timer somebody sets every day is one keystroke away the next time.
    #[serde(default)]
    pub last_set: Millis,
    /// Whether the chime is silenced. A person who has muted an alarm has said
    /// something about every alarm after it, not only the one in front of them.
    #[serde(default)]
    pub muted: bool,
    /// Countdowns that ran out while no window was open. The background half
    /// writes them; the next window to open says so and takes them away.
    #[serde(default)]
    pub missed: Vec<Missed>,
}

impl Default for Session {
    fn default() -> Self {
        let last_set = 5 * crate::format::MINUTE;
        Self {
            stopwatch: Stopwatch::default(),
            countdowns: vec![Timer::new(DEFAULT_NAME, last_set)],
            last_set,
            muted: false,
            missed: Vec::new(),
        }
    }
}

impl Session {
    /// Advance state to `now`, returning finished countdown indices in list order. Shared by window
    /// and background half so finish time derives from the stored deadline rather than which
    /// process noticed first.
    pub fn settle(&mut self, now: Moment) -> Vec<usize> {
        self.countdowns
            .iter_mut()
            .enumerate()
            .filter_map(|(index, timer)| timer.countdown.settle(now).map(|_| index))
            .collect()
    }

    /// Whether anything is still counting, which is what decides whether this
    /// window needs to be drawn again in a moment.
    #[must_use]
    pub fn is_counting(&self) -> bool {
        self.stopwatch.is_running()
            || self
                .countdowns
                .iter()
                .any(|timer| timer.countdown.is_moving())
    }

    #[must_use]
    pub fn any_ringing(&self) -> bool {
        self.countdowns
            .iter()
            .any(|timer| timer.countdown.is_ringing())
    }

    /// Trim timer names and ensure at least one countdown exists in memory; never rewrites the
    /// user's on-disk document.
    pub fn normalize(&mut self) {
        for timer in &mut self.countdowns {
            timer.name = trimmed_name(&timer.name);
        }
        if self.countdowns.is_empty() {
            self.countdowns
                .push(Timer::new(DEFAULT_NAME, self.last_set.max(1)));
        }
    }

    /// Add another countdown, set for what this session last ran, and answer
    /// where it stands. Earlier countdowns remain if memory is unavailable.
    pub fn add(&mut self) -> Result<usize, TryReserveError> {
        self.countdowns.try_reserve(1)?;
        let name = self.fresh_name();
        self.countdowns.push(Timer::new(name, self.last_set.max(1)));
        Ok(self.countdowns.len() - 1)
    }

    /// Take one countdown away for good, and answer what it was. A list that
    /// would have been left empty is given a fresh countdown in its place, so
    /// that the window always has one to show.
    pub fn remove(&mut self, index: usize) -> Option<Timer> {
        if index >= self.countdowns.len() {
            return None;
        }
        let removed = self.countdowns.remove(index);
        if self.countdowns.is_empty() {
            self.countdowns
                .push(Timer::new(DEFAULT_NAME, self.last_set.max(1)));
        }
        Some(removed)
    }

    /// The first name of the form `Countdown`, `Countdown 2`, `Countdown 3`,
    /// ... that no countdown on the list already has.
    #[must_use]
    pub fn fresh_name(&self) -> String {
        let taken = |candidate: &str| {
            self.countdowns
                .iter()
                .any(|timer| timer.name.trim().eq_ignore_ascii_case(candidate))
        };
        if !taken(DEFAULT_NAME) {
            return DEFAULT_NAME.to_owned();
        }
        (2..)
            .map(|number| format!("{DEFAULT_NAME} {number}"))
            .find(|candidate| !taken(candidate))
            .unwrap_or_else(|| DEFAULT_NAME.to_owned())
    }
}

#[must_use]
pub fn trimmed_name(name: &str) -> String {
    name.trim().to_owned()
}

#[must_use]
pub fn label_of(name: &str) -> &str {
    let name = name.trim();
    if name.is_empty() {
        DEFAULT_NAME
    } else {
        name
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Stopwatch {
    /// Everything counted before the run it is on now.
    #[serde(default)]
    pub counted: Millis,
    /// When the run it is on now began, or nothing while it is stopped.
    #[serde(default)]
    pub since: Option<Moment>,
    /// The reading at each lap, oldest first. These are totals rather than
    /// durations: a total is what was on the face when the key was pressed,
    /// and the duration of a lap is the difference between two of them.
    #[serde(default)]
    pub laps: Vec<Millis>,
}

impl Stopwatch {
    #[must_use]
    pub const fn is_running(&self) -> bool {
        self.since.is_some()
    }

    #[must_use]
    pub fn elapsed_at(&self, now: Moment) -> Millis {
        match self.since {
            Some(since) => self.counted.saturating_add(now.saturating_sub(since)),
            None => self.counted,
        }
    }

    #[must_use]
    pub fn is_clear(&self) -> bool {
        self.counted == 0 && self.since.is_none() && self.laps.is_empty()
    }

    pub fn start(&mut self, now: Moment) -> bool {
        if self.is_running() {
            return false;
        }
        self.since = Some(now);
        true
    }

    pub fn stop(&mut self, now: Moment) -> bool {
        let Some(since) = self.since.take() else {
            return false;
        };
        self.counted = self.counted.saturating_add(now.saturating_sub(since));
        true
    }

    pub fn reset(&mut self) -> bool {
        if self.is_clear() {
            return false;
        }
        *self = Self::default();
        true
    }

    /// Record a lap at `now` and return its lap number; no-op (`Ok(None)`) when stopped because
    /// lapping a stopped face would only duplicate the current reading.
    pub fn lap(&mut self, now: Moment) -> Result<Option<usize>, TryReserveError> {
        if !self.is_running() {
            return Ok(None);
        }
        self.laps.try_reserve(1)?;
        self.laps.push(self.elapsed_at(now));
        Ok(Some(self.laps.len()))
    }

    #[must_use]
    #[cfg(test)]
    pub fn splits(&self) -> Vec<Millis> {
        let mut previous = 0;
        self.laps
            .iter()
            .map(|total| {
                let split = total.saturating_sub(previous);
                previous = *total;
                split
            })
            .collect()
    }

    #[must_use]
    pub fn running_split(&self, now: Moment) -> Millis {
        self.elapsed_at(now)
            .saturating_sub(self.laps.last().copied().unwrap_or(0))
    }

    /// Return 1-based `(quickest, slowest)` lap numbers, or `None` with fewer than two laps (one
    /// lap would be both quickest and slowest).
    #[must_use]
    #[cfg(test)]
    pub fn extremes(&self) -> Option<(usize, usize)> {
        let splits = self.splits();
        if splits.len() < 2 {
            return None;
        }
        let quickest = *splits.iter().min()?;
        let slowest = *splits.iter().max()?;
        // Laps that all took the same time have no quickest one. Comparing the
        // times rather than where they fell is what says so: two equal laps
        // are two different positions and one single time.
        if quickest == slowest {
            return None;
        }
        Some((
            splits.iter().position(|split| *split == quickest)? + 1,
            splits.iter().position(|split| *split == slowest)? + 1,
        ))
    }
}

/// Comparisons and pixel-angle marks derived from the open lap list.
#[derive(Debug, Default)]
pub struct LapCache {
    compared: usize,
    previous: Millis,
    quickest: Option<(usize, Millis)>,
    slowest: Option<(usize, Millis)>,
    marked: usize,
    marks: Vec<bool>,
}

impl LapCache {
    pub fn append(&mut self, laps: &[Millis]) {
        if laps.len() < self.compared {
            *self = Self::default();
        }
        for (index, total) in laps.iter().enumerate().skip(self.compared) {
            let split = total.saturating_sub(self.previous);
            let number = index + 1;
            if self.quickest.is_none_or(|(_, value)| split < value) {
                self.quickest = Some((number, split));
            }
            if self.slowest.is_none_or(|(_, value)| split > value) {
                self.slowest = Some((number, split));
            }
            self.previous = *total;
        }
        self.compared = laps.len();
    }

    pub fn update(&mut self, laps: &[Millis], diameter: i32) {
        self.append(laps);
        let pixels = (f64::from(diameter.max(1)) * std::f64::consts::PI).ceil() as usize;
        if self.marks.len() != pixels {
            self.marks = vec![false; pixels];
            self.marked = 0;
        }
        for total in laps.iter().skip(self.marked) {
            let angle = (*total % crate::format::MINUTE) as f64 / crate::format::MINUTE as f64;
            let pixel = (angle * pixels as f64).round() as usize % pixels;
            self.marks[pixel] = true;
        }
        self.marked = laps.len();
    }

    #[must_use]
    pub fn extremes(&self) -> Option<(usize, usize)> {
        let (quick, quick_time) = self.quickest?;
        let (slow, slow_time) = self.slowest?;
        (self.compared >= 2 && quick_time != slow_time).then_some((quick, slow))
    }

    pub fn angles(&self) -> impl Iterator<Item = f64> + '_ {
        self.marks
            .iter()
            .enumerate()
            .filter_map(|(pixel, occupied)| {
                occupied.then_some(pixel as f64 / self.marks.len() as f64)
            })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Timer {
    #[serde(default)]
    pub name: String,
    /// What it runs for when it is started from nothing: the length last set
    /// for it. A countdown that is going knows its own length; this is for
    /// the one that is not.
    #[serde(default)]
    pub set: Millis,
    #[serde(default)]
    pub countdown: Countdown,
}

impl Timer {
    #[must_use]
    pub fn new(name: impl Into<String>, set: Millis) -> Self {
        Self {
            name: name.into(),
            set,
            countdown: Countdown::Idle,
        }
    }

    #[must_use]
    pub fn label(&self) -> &str {
        label_of(&self.name)
    }

    /// What Start would run this countdown for right now.
    #[must_use]
    pub fn length(&self) -> Millis {
        if self.countdown.is_set() {
            self.countdown.total()
        } else {
            self.set
        }
    }

    /// Start a ringing countdown again for its remembered duration (`set`),
    /// falling back to the finished run's total when `set` is zero so a
    /// `+1 min` snooze never overwrites the remembered length.
    pub fn restart(&mut self, now: Moment) -> bool {
        if !self.countdown.is_ringing() {
            return false;
        }
        let total = if self.set > 0 {
            self.set
        } else {
            self.countdown.total()
        };
        if total == 0 {
            return false;
        }
        self.countdown = Countdown::started(total, now);
        true
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Deadline {
    pub total: Millis,
    pub ends: Moment,
    /// The moment it was started. See [`Countdown::started_at`] for the one
    /// value this can hold that is not a moment.
    #[serde(default)]
    pub started: Moment,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rest {
    pub total: Millis,
    pub left: Millis,
    #[serde(default)]
    pub started: Moment,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RanOut {
    pub total: Millis,
    pub at: Moment,
    #[serde(default)]
    pub started: Moment,
}

/// A countdown that ran out with no window open: which one, what it was set
/// for, and when it finished.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Missed {
    #[serde(default)]
    pub name: String,
    pub total: Millis,
    pub at: Moment,
}

/// Four-state countdown machine. `Ringing` is a persistent state rather than a one-shot event so an
/// unacknowledged alarm stays visible counting overtime until dismissed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Countdown {
    #[default]
    Idle,
    Running(Deadline),
    Held(Rest),
    Ringing(RanOut),
}

impl Countdown {
    #[must_use]
    pub fn started(total: Millis, now: Moment) -> Self {
        Self::Running(Deadline {
            total,
            ends: now.saturating_add(total),
            started: now,
        })
    }

    #[must_use]
    pub const fn is_set(&self) -> bool {
        !matches!(self, Self::Idle)
    }

    #[must_use]
    pub const fn is_running(&self) -> bool {
        matches!(self, Self::Running(_))
    }

    #[must_use]
    pub const fn is_held(&self) -> bool {
        matches!(self, Self::Held(_))
    }

    #[must_use]
    pub const fn is_ringing(&self) -> bool {
        matches!(self, Self::Ringing(_))
    }

    #[must_use]
    pub const fn is_moving(&self) -> bool {
        matches!(self, Self::Running(_) | Self::Ringing(_))
    }

    #[must_use]
    pub const fn total(&self) -> Millis {
        match self {
            Self::Idle => 0,
            Self::Running(deadline) => deadline.total,
            Self::Held(rest) => rest.total,
            Self::Ringing(ran_out) => ran_out.total,
        }
    }

    /// Treats started == 0 as None (sentinel for legacy documents saved without a start timestamp).
    #[must_use]
    pub const fn started_at(&self) -> Option<Moment> {
        let started = match self {
            Self::Idle => return None,
            Self::Running(deadline) => deadline.started,
            Self::Held(rest) => rest.started,
            Self::Ringing(ran_out) => ran_out.started,
        };
        if started == 0 {
            None
        } else {
            Some(started)
        }
    }

    #[must_use]
    pub const fn ends_at(&self) -> Option<Moment> {
        match self {
            Self::Running(deadline) => Some(deadline.ends),
            _ => None,
        }
    }

    #[must_use]
    pub fn remaining_at(&self, now: Moment) -> Millis {
        match self {
            Self::Running(deadline) => deadline.ends.saturating_sub(now),
            Self::Held(rest) => rest.left,
            Self::Idle | Self::Ringing(_) => 0,
        }
    }

    #[must_use]
    pub fn overtime_at(&self, now: Moment) -> Millis {
        match self {
            Self::Ringing(ran_out) => now.saturating_sub(ran_out.at),
            _ => 0,
        }
    }

    /// Completion fraction in `0.0..=1.0`. Returns `1.0` once `Ringing` so the progress ring stays
    /// full instead of snapping back to empty.
    #[must_use]
    pub fn progress_at(&self, now: Moment) -> f64 {
        let total = self.total();
        if total == 0 {
            return 0.0;
        }
        if self.is_ringing() {
            return 1.0;
        }
        let gone = total.saturating_sub(self.remaining_at(now));
        (gone as f64 / total as f64).clamp(0.0, 1.0)
    }

    pub fn hold(&mut self, now: Moment) -> bool {
        let Self::Running(deadline) = *self else {
            return false;
        };
        *self = Self::Held(Rest {
            total: deadline.total,
            left: deadline.ends.saturating_sub(now),
            started: deadline.started,
        });
        true
    }

    pub fn resume(&mut self, now: Moment) -> bool {
        let Self::Held(rest) = *self else {
            return false;
        };
        *self = Self::Running(Deadline {
            total: rest.total,
            ends: now.saturating_add(rest.left),
            started: rest.started,
        });
        true
    }

    pub fn clear(&mut self) -> bool {
        if matches!(self, Self::Idle) {
            return false;
        }
        *self = Self::Idle;
        true
    }

    /// Start this countdown again from the beginning, at whatever it was set
    /// for. This is what makes a rung alarm one keystroke from another round.
    #[cfg(test)]
    pub fn restart(&mut self, now: Moment) -> bool {
        let total = self.total();
        if total == 0 {
            return false;
        }
        *self = Self::started(total, now);
        true
    }

    /// Add `extra` to a running, held, or ringing countdown; a `Ringing` countdown restarts for
    /// `extra` from `now`.
    pub fn extend(&mut self, extra: Millis, now: Moment) -> bool {
        if extra == 0 {
            return false;
        }
        match *self {
            Self::Idle => false,
            Self::Running(deadline) => {
                *self = Self::Running(Deadline {
                    total: deadline.total.saturating_add(extra),
                    ends: deadline.ends.saturating_add(extra),
                    started: deadline.started,
                });
                true
            }
            Self::Held(rest) => {
                *self = Self::Held(Rest {
                    total: rest.total.saturating_add(extra),
                    left: rest.left.saturating_add(extra),
                    started: rest.started,
                });
                true
            }
            Self::Ringing(_) => {
                *self = Self::started(extra, now);
                true
            }
        }
    }

    /// Transition a reached `Running` countdown to `Ringing`, recording `deadline.ends` rather than
    /// `now` so process sleep or suspend never shifts the reported finish time.
    pub fn settle(&mut self, now: Moment) -> Option<RanOut> {
        let Self::Running(deadline) = *self else {
            return None;
        };
        if deadline.ends > now {
            return None;
        }
        let ran_out = RanOut {
            total: deadline.total,
            at: deadline.ends,
            started: deadline.started,
        };
        *self = Self::Ringing(ran_out);
        Some(ran_out)
    }
}

#[cfg(test)]
mod tests {
    use super::{
        trimmed_name, Countdown, Deadline, LapCache, Missed, RanOut, Rest, Session, Stopwatch,
        Timer, DEFAULT_NAME,
    };
    use crate::format::{MINUTE, SECOND};

    #[test]
    fn a_stopwatch_counts_only_while_it_is_running() {
        let mut watch = Stopwatch::default();
        assert!(watch.is_clear());
        assert_eq!(watch.elapsed_at(10_000), 0, "a stopped clock stays put");

        assert!(watch.start(1_000));
        assert!(!watch.start(1_500), "starting a running clock is nothing");
        assert_eq!(watch.elapsed_at(3_500), 2_500);

        assert!(watch.stop(3_500));
        assert_eq!(watch.elapsed_at(9_999), 2_500, "and it stays put again");
        assert!(!watch.stop(9_999));

        assert!(watch.start(10_000));
        assert_eq!(watch.elapsed_at(10_500), 3_000, "the second run adds to it");
    }

    #[test]
    fn a_clock_stepped_backwards_never_counts_backwards() {
        let mut watch = Stopwatch::default();
        watch.start(10_000);
        assert_eq!(watch.elapsed_at(9_000), 0, "not a negative reading");
        watch.stop(9_000);
        assert_eq!(watch.counted, 0);
    }

    #[test]
    fn reset_takes_the_laps_with_it() {
        let mut watch = Stopwatch::default();
        watch.start(0);
        watch.lap(1_000).expect("lap storage");
        watch.stop(2_000);
        assert!(!watch.is_clear());
        assert!(watch.reset());
        assert!(watch.is_clear());
        assert!(watch.laps.is_empty());
        assert!(!watch.reset(), "resetting nothing is nothing");
    }

    #[test]
    fn a_lap_records_the_reading_that_was_on_the_face() {
        let mut watch = Stopwatch::default();
        watch.start(1_000);
        assert_eq!(watch.lap(3_000).expect("lap storage"), Some(1));
        assert_eq!(watch.lap(4_500).expect("lap storage"), Some(2));
        assert_eq!(watch.laps, vec![2_000, 3_500]);
        assert_eq!(watch.splits(), vec![2_000, 1_500]);
        assert_eq!(watch.running_split(5_000), 500);
    }

    #[test]
    fn a_stopped_stopwatch_has_no_lap_to_take() {
        let mut watch = Stopwatch::default();
        assert_eq!(watch.lap(1_000).expect("lap storage"), None);
        watch.start(0);
        watch.stop(1_000);
        assert_eq!(
            watch.lap(2_000).expect("lap storage"),
            None,
            "the reading is already on the face"
        );
    }

    #[test]
    fn a_run_keeps_every_lap_beyond_the_former_limit() {
        let mut watch = Stopwatch::default();
        watch.start(0);
        for index in 0..650 {
            assert_eq!(
                watch.lap(index as u64 + 1).expect("lap storage"),
                Some(index + 1)
            );
        }
        assert_eq!(watch.laps.len(), 650);
        assert_eq!(watch.laps.last(), Some(&650));
        watch.stop(700);
        assert_eq!(watch.lap(800).expect("stopped"), None);
        assert!(watch.reset());
        assert!(watch.laps.is_empty());
    }

    #[test]
    fn the_quickest_and_slowest_laps_are_named_only_once_there_are_two() {
        let mut watch = Stopwatch::default();
        watch.start(0);
        watch.lap(1_000).expect("lap storage");
        assert_eq!(watch.extremes(), None, "one lap is not quicker than itself");
        watch.lap(5_000).expect("lap storage");
        watch.lap(7_000).expect("lap storage");
        assert_eq!(watch.splits(), vec![1_000, 4_000, 2_000]);
        assert_eq!(watch.extremes(), Some((1, 2)));
    }

    #[test]
    fn laps_that_all_took_the_same_time_have_no_quickest_one() {
        let mut watch = Stopwatch::default();
        watch.start(0);
        watch.lap(1_000).expect("lap storage");
        watch.lap(2_000).expect("lap storage");
        watch.lap(3_000).expect("lap storage");
        assert_eq!(watch.extremes(), None);
    }

    #[test]
    fn a_countdown_runs_out_at_the_moment_it_was_set_for() {
        let mut countdown = Countdown::started(5 * MINUTE, 1_000);
        assert!(countdown.is_running());
        assert_eq!(countdown.started_at(), Some(1_000));
        assert_eq!(countdown.ends_at(), Some(301_000));
        assert_eq!(countdown.remaining_at(1_000), 5 * MINUTE);
        assert_eq!(countdown.remaining_at(61_000), 4 * MINUTE);
        assert_eq!(countdown.settle(61_000), None, "not yet");

        let rang = countdown.settle(301_500).expect("it ran out");
        assert_eq!(
            rang,
            RanOut {
                total: 5 * MINUTE,
                at: 301_000,
                started: 1_000,
            },
            "the moment reported is when it ran out, not when that was noticed"
        );
        assert!(countdown.is_ringing());
        assert_eq!(countdown.overtime_at(302_000), 1_000);
        assert_eq!(countdown.settle(999_999), None, "it only rings once");
        assert_eq!(countdown.ends_at(), None);
    }

    #[test]
    fn holding_a_countdown_keeps_what_is_left_rather_than_the_moment() {
        let mut countdown = Countdown::started(10 * SECOND, 0);
        assert!(countdown.hold(4_000));
        assert_eq!(
            countdown,
            Countdown::Held(Rest {
                total: 10_000,
                left: 6_000,
                started: 0,
            })
        );
        assert_eq!(
            countdown.remaining_at(1_000_000),
            6_000,
            "a held countdown does not run down while nobody is looking"
        );
        assert!(countdown.resume(1_000_000));
        assert_eq!(
            countdown,
            Countdown::Running(Deadline {
                total: 10_000,
                ends: 1_006_000,
                started: 0,
            })
        );
        assert!(!countdown.resume(1_000_000), "it is already going");
    }

    #[test]
    fn the_moment_a_countdown_started_survives_being_held() {
        let mut countdown = Countdown::started(10 * MINUTE, 90_000);
        countdown.hold(150_000);
        assert_eq!(countdown.started_at(), Some(90_000));
        countdown.resume(900_000);
        assert_eq!(
            countdown.started_at(),
            Some(90_000),
            "going on is not starting again"
        );
        countdown.extend(MINUTE, 900_000);
        assert_eq!(countdown.started_at(), Some(90_000));
        countdown.settle(9_999_999);
        assert_eq!(countdown.started_at(), Some(90_000));
        assert!(countdown.restart(5_000_000_000));
        assert_eq!(
            countdown.started_at(),
            Some(5_000_000_000),
            "another round starts now"
        );
        assert_eq!(Countdown::Idle.started_at(), None);
        assert_eq!(
            Countdown::Held(Rest {
                total: 1,
                left: 1,
                started: 0
            })
            .started_at(),
            None,
            "a start the version before never wrote down is not a moment"
        );
    }

    #[test]
    fn the_ring_around_the_face_is_full_at_the_moment_it_rings() {
        let countdown = Countdown::started(100_000, 0);
        assert!((countdown.progress_at(0) - 0.0).abs() < 1e-9);
        assert!((countdown.progress_at(25_000) - 0.25).abs() < 1e-9);
        let mut countdown = countdown;
        countdown.settle(100_000);
        assert!((countdown.progress_at(100_000) - 1.0).abs() < 1e-9);
        assert!((countdown.progress_at(500_000) - 1.0).abs() < 1e-9);
        assert!((Countdown::Idle.progress_at(5) - 0.0).abs() < 1e-9);
    }

    #[test]
    fn another_minute_means_another_minute_from_now_once_it_has_rung() {
        let mut countdown = Countdown::started(MINUTE, 0);
        assert!(countdown.extend(MINUTE, 0));
        assert_eq!(countdown.remaining_at(0), 2 * MINUTE);

        countdown.settle(120_000);
        assert!(countdown.extend(MINUTE, 500_000));
        assert_eq!(
            countdown,
            Countdown::Running(Deadline {
                total: MINUTE,
                ends: 560_000,
                started: 500_000,
            })
        );
        assert!(
            !Countdown::Idle.extend(MINUTE, 0),
            "there is none to extend"
        );
        assert!(!countdown.extend(0, 0));
    }

    #[test]
    fn a_rung_countdown_is_one_keystroke_from_another_round() {
        let mut countdown = Countdown::started(3 * MINUTE, 0);
        countdown.settle(180_000);
        assert!(countdown.restart(500_000));
        assert_eq!(
            countdown,
            Countdown::Running(Deadline {
                total: 3 * MINUTE,
                ends: 680_000,
                started: 500_000,
            })
        );
        assert!(!Countdown::Idle.restart(0));
    }

    #[test]
    fn a_session_says_whether_anything_still_needs_drawing() {
        let mut session = Session::default();
        assert_eq!(session.countdowns.len(), 1, "one to show from the start");
        assert!(!session.is_counting());
        session.stopwatch.start(0);
        assert!(session.is_counting());
        session.stopwatch.stop(1_000);
        session.countdowns[0].countdown = Countdown::started(MINUTE, 1_000);
        assert!(session.is_counting());
        assert_eq!(session.settle(61_000), vec![0]);
        assert!(session.any_ringing());
        assert!(
            session.is_counting(),
            "a countdown that has rung is still counting how long ago that was"
        );
        session.countdowns[0].countdown.clear();
        assert!(!session.is_counting());
        assert!(!session.any_ringing());
    }

    #[test]
    fn several_countdowns_run_out_each_at_its_own_moment() {
        let mut session = Session::default();
        session.countdowns[0].countdown = Countdown::started(MINUTE, 0);
        session.add().expect("timer storage");
        session.countdowns[1].countdown = Countdown::started(3 * MINUTE, 0);
        session.add().expect("timer storage");
        assert_eq!(session.settle(30_000), Vec::<usize>::new());
        assert_eq!(session.settle(61_000), vec![0]);
        assert_eq!(session.settle(61_500), Vec::<usize>::new(), "once each");
        assert_eq!(session.settle(181_000), vec![1]);
        assert!(session.countdowns[2].countdown == Countdown::Idle);
    }

    #[test]
    fn a_countdown_is_added_with_a_name_nobody_else_on_the_list_has() {
        let mut session = Session::default();
        assert_eq!(session.countdowns[0].name, DEFAULT_NAME);
        session.last_set = 3 * MINUTE;
        assert_eq!(session.add().expect("timer storage"), 1);
        assert_eq!(session.countdowns[1].name, "Countdown 2");
        assert_eq!(
            session.countdowns[1].set,
            3 * MINUTE,
            "set for what was last run"
        );
        session.countdowns[0].name = "Pasta".to_owned();
        assert_eq!(session.add().expect("timer storage"), 2);
        assert_eq!(
            session.countdowns[2].name, DEFAULT_NAME,
            "the plain name is free again once nobody has it"
        );
        session.countdowns[2].name = "countdown".to_owned();
        assert_eq!(session.add().expect("timer storage"), 3);
        assert_eq!(
            session.countdowns[3].name, "Countdown 3",
            "names are compared without regard to case"
        );
    }

    #[test]
    fn the_list_keeps_every_countdown_the_person_adds() {
        let mut session = Session::default();
        for index in 1..100 {
            assert_eq!(session.add().expect("timer storage"), index);
        }
        session.normalize();
        assert_eq!(session.countdowns.len(), 100);
    }

    #[test]
    fn taking_the_last_countdown_away_leaves_a_fresh_one_in_its_place() {
        let mut session = Session::default();
        session.countdowns[0].name = "Tea".to_owned();
        session.countdowns[0].countdown = Countdown::started(MINUTE, 0);
        session.add().expect("timer storage");
        let removed = session.remove(0).expect("the first");
        assert_eq!(removed.name, "Tea");
        assert_eq!(session.countdowns.len(), 1);
        assert_eq!(
            session.countdowns[0].name, DEFAULT_NAME,
            "the plain name was free when the second was added"
        );
        let removed = session.remove(0).expect("the only one");
        assert_eq!(removed.name, DEFAULT_NAME);
        assert_eq!(session.countdowns.len(), 1, "never none");
        assert_eq!(
            session.countdowns[0],
            Timer::new(DEFAULT_NAME, session.last_set)
        );
        assert_eq!(session.remove(5), None);
    }

    #[test]
    fn a_countdown_is_called_something_even_when_nobody_named_it() {
        let mut timer = Timer::new("  Pasta  ", MINUTE);
        assert_eq!(timer.label(), "Pasta");
        timer.name = "   ".to_owned();
        assert_eq!(timer.label(), DEFAULT_NAME);
        assert_eq!(timer.length(), MINUTE);
        timer.countdown = Countdown::started(3 * MINUTE, 0);
        assert_eq!(
            timer.length(),
            3 * MINUTE,
            "a countdown that is going knows its own length"
        );
    }

    #[test]
    fn a_name_keeps_every_character() {
        let long = "界🕰".repeat(700);
        assert_eq!(trimmed_name(&long), long);
        assert_eq!(trimmed_name("  Tea  "), "Tea");
    }

    #[test]
    fn a_document_that_lacks_things_is_put_right_without_being_rewritten() {
        let mut session: Session = serde_json::from_str(r#"{}"#).expect("bare");
        assert!(session.countdowns.is_empty());
        session.normalize();
        assert_eq!(session.countdowns.len(), 1);
        assert_eq!(session.countdowns[0].name, DEFAULT_NAME);
        assert!(session.countdowns[0].set > 0, "set for something");

        let mut crowded = Session::default();
        for _ in 0..15 {
            crowded.countdowns.push(Timer::new("x".repeat(99), 1));
        }
        crowded.normalize();
        assert_eq!(crowded.countdowns.len(), 16);
        assert!(crowded
            .countdowns
            .iter()
            .skip(1)
            .all(|timer| timer.name == "x".repeat(99)));
    }

    #[test]
    fn a_written_session_comes_back_as_itself() {
        let mut session = Session::default();
        session.stopwatch.start(1_000);
        session.stopwatch.lap(2_000).expect("lap storage");
        session.countdowns[0].name = "Pasta".to_owned();
        session.countdowns[0].countdown = Countdown::started(90 * SECOND, 1_000);
        session.add().expect("timer storage");
        session.missed.push(Missed {
            name: "Tea".to_owned(),
            total: MINUTE,
            at: 5,
        });
        let encoded = serde_json::to_string(&session).expect("json");
        let read: Session = serde_json::from_str(&encoded).expect("the same session");
        assert_eq!(read, session);
        assert!(
            encoded.contains("\"running\""),
            "the state a countdown is in is named on the wire: {encoded}"
        );
        assert!(encoded.contains("\"started\":1000"), "{encoded}");
    }

    #[test]
    fn a_document_carrying_something_this_app_never_wrote_is_refused_whole() {
        assert!(serde_json::from_str::<Session>(r#"{"colour":"red"}"#).is_err());
        assert!(serde_json::from_str::<Session>(
            r#"{"countdowns":[{"countdown":{"running":{"total":1,"ends":2,"why":3}}}]}"#
        )
        .is_err());
        assert!(
            serde_json::from_str::<Session>(r#"{"countdowns":[{"countdown":"sideways"}]}"#)
                .is_err()
        );
        let bare: Session = serde_json::from_str(r#"{}"#).expect("a bare session");
        assert!(bare.countdowns.is_empty());
        assert!(bare.stopwatch.is_clear());
    }
    #[test]
    fn cached_laps_match_recomputation_and_marks_follow_the_visible_ring() {
        let mut watch = Stopwatch::default();
        watch.start(0);
        let mut cache = LapCache::default();
        for number in 1..=650 {
            watch.lap(number * number * 77).expect("lap storage");
            cache.update(&watch.laps, 180);
            assert_eq!(cache.extremes(), watch.extremes());
        }
        for diameter in [180, 80, 240] {
            cache.update(&watch.laps, diameter);
            let pixels = (f64::from(diameter) * std::f64::consts::PI).ceil() as usize;
            let mut reference = vec![false; pixels];
            for total in &watch.laps {
                let angle = (*total % crate::format::MINUTE) as f64 / crate::format::MINUTE as f64;
                reference[(angle * pixels as f64).round() as usize % pixels] = true;
            }
            assert_eq!(cache.marks, reference);
            assert!(cache.angles().count() <= pixels);
        }
        watch.reset();
        cache.update(&watch.laps, 180);
        assert_eq!(cache.extremes(), None);
        assert_eq!(cache.angles().count(), 0);
        watch.start(0);
        watch.lap(10).unwrap();
        watch.lap(30).unwrap();
        watch.lap(50).unwrap();
        watch.lap(60).unwrap();
        cache.update(&watch.laps, 180);
        assert_eq!(cache.extremes(), Some((1, 2)), "ties retain the first lap");
    }

    #[test]
    fn timer_restart_restores_original_set_duration_after_snooze() {
        let mut timer = Timer::new("Tea", 10 * MINUTE);
        timer.countdown = Countdown::started(10 * MINUTE, 1_000);
        assert!(timer.countdown.settle(1_000 + 10 * MINUTE).is_some());
        assert!(timer.countdown.is_ringing());
        assert!(timer.countdown.extend(MINUTE, 1_000 + 10 * MINUTE));
        assert_eq!(timer.countdown.total(), MINUTE);
        assert!(timer.countdown.settle(1_000 + 11 * MINUTE).is_some());
        assert!(timer.restart(1_000 + 11 * MINUTE + 500));
        assert_eq!(
            timer.countdown.total(),
            10 * MINUTE,
            "Restart restores the configured 10-minute duration, not the 1-minute snooze"
        );
    }
}
