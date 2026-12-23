//! Folds a burst of changes into one look at the result. A build or an
//! archive being extracted changes a folder hundreds of times a second, and
//! reading it again after each would keep the disk and the window busy with
//! states nobody sees.

use std::time::{Duration, Instant};

/// How long nothing may change before what changed is looked at: longer than
/// the steps of one save or one `git` command are apart, and short enough
/// that a single change still shows at once.
pub const QUIET: Duration = Duration::from_millis(160);
/// The longest a change waits while others keep coming.
pub const LONGEST: Duration = Duration::from_millis(800);

/// Changes that were heard and not looked at yet, on the caller's clock.
#[derive(Clone, Copy, Debug, Default)]
pub struct Settle {
    /// When the first and the newest of them were heard.
    heard: Option<(Instant, Instant)>,
}

impl Settle {
    pub fn changed(&mut self, now: Instant) {
        let first = self.heard.map_or(now, |(first, _)| first);
        self.heard = Some((first, now));
    }

    /// What changed is being looked at for another reason.
    pub fn clear(&mut self) {
        self.heard = None;
    }

    /// How long until what changed is looked at; nothing while nothing did.
    #[must_use]
    pub fn wait(&self, now: Instant) -> Option<Duration> {
        let (first, newest) = self.heard?;
        let due = (newest + QUIET).min(first + LONGEST);
        Some(due.saturating_duration_since(now))
    }

    /// Whether it is time to look, which starts the next burst afresh.
    #[must_use]
    pub fn take_due(&mut self, now: Instant) -> bool {
        let due = self.wait(now).is_some_and(|left| left.is_zero());
        if due {
            self.clear();
        }
        due
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_change_is_looked_at_once_it_is_quiet() {
        let start = Instant::now();
        let mut settle = Settle::default();
        assert_eq!(settle.wait(start), None);
        assert!(!settle.take_due(start));
        settle.changed(start);
        assert_eq!(settle.wait(start), Some(QUIET));
        assert!(!settle.take_due(start + QUIET / 2));
        assert!(settle.take_due(start + QUIET));
        assert_eq!(settle.wait(start + QUIET), None, "and only once");
    }

    #[test]
    fn a_burst_is_looked_at_once_after_it() {
        let start = Instant::now();
        let mut settle = Settle::default();
        let step = QUIET / 4;
        for change in 0..4 {
            settle.changed(start + step * change);
            assert!(!settle.take_due(start + step * change));
        }
        let last = start + step * 3;
        assert!(!settle.take_due(last + QUIET - Duration::from_millis(1)));
        assert!(settle.take_due(last + QUIET));
    }

    #[test]
    fn changes_that_never_end_are_still_looked_at() {
        let start = Instant::now();
        let mut settle = Settle::default();
        let mut looks = 0;
        for step in 0..1000_u32 {
            let now = start + Duration::from_millis(10) * step;
            settle.changed(now);
            looks += u32::from(settle.take_due(now));
        }
        let most = Duration::from_secs(10).as_millis() / LONGEST.as_millis();
        assert!(
            (most - 1..=most).contains(&u128::from(looks)),
            "{looks} looks in ten seconds"
        );
    }
}
