//! Shared network refresh scheduler: callers supply explicit Moment timestamps (no clock reads) for
//! deterministic tests and persisted units.
//! Offline pauses all polling; reconnecting immediately makes sources due and clears
//! network-induced failures.

use std::fmt::Debug;
use std::time::{Duration, Instant};

pub mod network;

pub trait Moment: Copy + Ord + Debug {
    #[must_use]
    fn after(self, delay: Duration) -> Self;

    /// How long after `earlier` this moment is; nothing when it is not after
    /// it.
    #[must_use]
    fn since(self, earlier: Self) -> Duration;
}

impl Moment for Instant {
    fn after(self, delay: Duration) -> Self {
        self.checked_add(delay).unwrap_or(self)
    }

    fn since(self, earlier: Self) -> Duration {
        self.saturating_duration_since(earlier)
    }
}

/// Whole seconds since the epoch, as [`crate::localtime::now`] answers them
/// and as apps write them down. A delay is rounded up to whole seconds, so a
/// source is never due before its time.
impl Moment for i64 {
    fn after(self, delay: Duration) -> Self {
        let seconds = delay
            .as_secs()
            .saturating_add(u64::from(delay.subsec_nanos() > 0));
        self.saturating_add(i64::try_from(seconds).unwrap_or(i64::MAX))
    }

    fn since(self, earlier: Self) -> Duration {
        Duration::from_secs(u64::try_from(self.saturating_sub(earlier)).unwrap_or(0))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cadence {
    pub every: Duration,
    pub first_retry: Duration,
    pub longest_retry: Duration,
}

const FIRST_RETRY: Duration = Duration::from_secs(60);

impl Cadence {
    /// Caps retry backoff at every (and first_retry at min(every, 60s)) so failing sources poll
    /// neither more nor less often than healthy ones.
    #[must_use]
    pub const fn every(every: Duration) -> Self {
        let first_retry = if every.as_nanos() < FIRST_RETRY.as_nanos() {
            every
        } else {
            FIRST_RETRY
        };
        Self {
            every,
            first_retry,
            longest_retry: every,
        }
    }

    #[must_use]
    pub const fn retrying(self, first: Duration, longest: Duration) -> Self {
        let longest = if longest.as_nanos() < first.as_nanos() {
            first
        } else {
            longest
        };
        Self {
            every: self.every,
            first_retry: first,
            longest_retry: longest,
        }
    }

    #[must_use]
    pub fn retry_after(&self, failures: u32) -> Duration {
        if failures == 0 {
            return Duration::ZERO;
        }
        let doublings = failures - 1;
        // Thirty-two doublings of even a nanosecond pass any longest wait an
        // app would name; past that the product is the cap anyway.
        let factor = 1_u32.checked_shl(doublings.min(31)).unwrap_or(u32::MAX);
        self.first_retry
            .checked_mul(factor)
            .unwrap_or(self.longest_retry)
            .min(self.longest_retry)
    }

    /// Returns None when never asked (due immediately). In-flight requests without an answer fall
    /// back to every after asked so lost replies never stall polling.
    #[must_use]
    pub fn due<M: Moment>(&self, record: &Record<M>) -> Option<M> {
        if record.failures > 0 {
            return record
                .asked
                .or(record.succeeded)
                .map(|asked| asked.after(self.retry_after(record.failures)));
        }
        match (record.succeeded, record.asked) {
            (Some(answered), Some(asked)) if asked > answered => Some(asked.after(self.every)),
            (Some(answered), _) => Some(answered.after(self.every)),
            (None, Some(asked)) => Some(asked.after(self.every)),
            (None, None) => None,
        }
    }

    #[must_use]
    pub fn is_due<M: Moment>(&self, record: &Record<M>, now: M) -> bool {
        self.due(record).is_none_or(|due| due <= now)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Record<M> {
    pub succeeded: Option<M>,
    pub asked: Option<M>,
    pub failures: u32,
}

impl<M> Default for Record<M> {
    fn default() -> Self {
        Self {
            succeeded: None,
            asked: None,
            failures: 0,
        }
    }
}

impl<M: Moment> Record<M> {
    pub fn asking(&mut self, now: M) {
        self.asked = Some(now);
    }

    pub fn answered(&mut self, now: M) {
        self.succeeded = Some(now);
        self.failures = 0;
    }

    pub fn failed(&mut self, now: M) {
        self.asked = Some(self.asked.map_or(now, |asked| asked.max(now)));
        self.failures = self.failures.saturating_add(1);
    }

    /// Forget its failures, and the attempts that failed: it is due again
    /// [`Cadence::every`] after its last answer, as though it had never
    /// failed — the network its failures were about came back, say.
    pub fn forgive(&mut self) {
        if self.failures > 0 {
            self.asked = self.succeeded;
        }
        self.failures = 0;
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Reach {
    /// Nobody says: no network manager answers, or it has not said yet. A
    /// schedule asks as usual, and a source's failures say the rest.
    #[default]
    Unknown,
    Offline,
    Online,
}

impl Reach {
    #[must_use]
    pub fn came_back(self, now: Self) -> bool {
        self == Self::Offline && now != Self::Offline
    }
}

#[derive(Clone, Debug)]
struct Source<K, M> {
    key: K,
    cadence: Cadence,
    record: Record<M>,
    asking: bool,
    /// Due at once, whatever its record says: the person asked for it, or
    /// the network came back.
    forced: bool,
}

impl<K, M: Moment> Source<K, M> {
    fn due(&self) -> Option<M> {
        if self.forced {
            return None;
        }
        self.cadence.due(&self.record)
    }

    /// Make it due at once with its failures forgotten, unless it is being
    /// asked now, in which case its answer comes first.
    fn force(&mut self) {
        if !self.asking {
            self.record.forgive();
            self.forced = true;
        }
    }
}

#[derive(Clone, Debug)]
pub struct Schedule<K, M> {
    sources: Vec<Source<K, M>>,
    reach: Reach,
}

impl<K, M> Default for Schedule<K, M> {
    fn default() -> Self {
        Self {
            sources: Vec::new(),
            reach: Reach::Unknown,
        }
    }
}

impl<K: Clone + PartialEq, M: Moment> Schedule<K, M> {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add(&mut self, key: K, cadence: Cadence) {
        self.add_with(key, cadence, Record::default());
    }

    /// Inserts or updates key's cadence and persisted record so known last-answer timing is
    /// respected instead of polling early.
    pub fn add_with(&mut self, key: K, cadence: Cadence, record: Record<M>) {
        if let Some(source) = self.source_mut(&key) {
            source.cadence = cadence;
            source.record = record;
            return;
        }
        self.sources.push(Source {
            key,
            cadence,
            record,
            asking: false,
            forced: false,
        });
    }

    /// Stop keeping `key`. An answer that still arrives for it is ignored.
    pub fn remove(&mut self, key: &K) {
        self.sources.retain(|source| source.key != *key);
    }

    pub fn clear(&mut self) {
        self.sources.clear();
    }

    pub fn set_cadence(&mut self, key: &K, cadence: Cadence) {
        if let Some(source) = self.source_mut(key) {
            source.cadence = cadence;
        }
    }

    fn source(&self, key: &K) -> Option<&Source<K, M>> {
        self.sources.iter().find(|source| source.key == *key)
    }

    fn source_mut(&mut self, key: &K) -> Option<&mut Source<K, M>> {
        self.sources.iter_mut().find(|source| source.key == *key)
    }

    /// The sources due at `now`, in the order they were added, now counted
    /// as asked. Nothing while the machine is [`Reach::Offline`].
    pub fn due(&mut self, now: M) -> Vec<K> {
        if self.reach == Reach::Offline {
            return Vec::new();
        }
        let mut due = Vec::new();
        for source in &mut self.sources {
            if source.due().is_none_or(|due| due <= now) {
                source.record.asking(now);
                source.asking = true;
                source.forced = false;
                due.push(source.key.clone());
            }
        }
        due
    }

    /// Records an out-of-band request (e.g. manual refresh or changed target) even if already in
    /// flight, clearing prior failures.
    pub fn asked(&mut self, key: &K, now: M) {
        if let Some(source) = self.source_mut(key) {
            source.record.forgive();
            source.record.asking(now);
            source.asking = true;
            source.forced = false;
        }
    }

    pub fn succeeded(&mut self, key: &K, now: M) {
        if let Some(source) = self.source_mut(key) {
            source.record.answered(now);
            source.asking = false;
        }
    }

    pub fn failed(&mut self, key: &K, now: M) {
        if let Some(source) = self.source_mut(key) {
            source.record.failed(now);
            source.asking = false;
        }
    }

    pub fn answered(&mut self, key: &K, succeeded: bool, now: M) {
        if succeeded {
            self.succeeded(key, now);
        } else {
            self.failed(key, now);
        }
    }

    /// Make `key` due at once, its failures forgotten: the person asked for
    /// it. One already being asked is left to answer.
    pub fn now(&mut self, key: &K) {
        if let Some(source) = self.source_mut(key) {
            source.force();
        }
    }

    pub fn all_now(&mut self) {
        for source in &mut self.sources {
            source.force();
        }
    }

    pub fn set_reach(&mut self, reach: Reach) -> bool {
        let back = self.reach.came_back(reach);
        self.reach = reach;
        if back {
            for source in &mut self.sources {
                // An answer that went out before the network did was lost
                // with it.
                source.asking = false;
                source.force();
            }
        }
        back
    }

    #[must_use]
    pub const fn reach(&self) -> Reach {
        self.reach
    }

    /// Returns None when empty or offline, or Some(Duration::ZERO) when a source is already due.
    #[must_use]
    pub fn wait(&self, now: M) -> Option<Duration> {
        self.next(now).map(|next| next.since(now))
    }

    #[must_use]
    pub fn next(&self, now: M) -> Option<M> {
        if self.reach == Reach::Offline {
            return None;
        }
        self.sources
            .iter()
            .map(|source| source.due().unwrap_or(now).max(now))
            .min()
    }

    #[must_use]
    pub fn next_for(&self, key: &K, now: M) -> Option<M> {
        let source = self.source(key)?;
        Some(source.due().unwrap_or(now).max(now))
    }

    #[must_use]
    pub fn record(&self, key: &K) -> Option<&Record<M>> {
        self.source(key).map(|source| &source.record)
    }

    #[must_use]
    pub fn asking(&self, key: &K) -> bool {
        self.source(key).is_some_and(|source| source.asking)
    }

    #[must_use]
    pub fn retrying_at(&self, key: &K) -> Option<M> {
        let source = self.source(key)?;
        (source.record.failures > 0)
            .then(|| source.cadence.due(&source.record))
            .flatten()
    }

    pub fn keys(&self) -> impl Iterator<Item = &K> + '_ {
        self.sources.iter().map(|source| &source.key)
    }
}

#[cfg(test)]
mod tests;
