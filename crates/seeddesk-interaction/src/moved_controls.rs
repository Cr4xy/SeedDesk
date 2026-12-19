//! Protects pointer input on moved/new controls for TARGET_SETTLE; never filter keyboard or paste
//! input.

use crate::TARGET_SETTLE;
use std::time::{Duration, Instant};

#[derive(Clone, Debug)]
struct Target<K, R> {
    key: K,
    rect: R,
    changed_at: Option<Instant>,
    generation: u64,
}

#[derive(Clone, Debug)]
pub struct MovedControls<K, R, C> {
    cause: Option<C>,
    targets: Vec<Target<K, R>>,
    generation: u64,
    pressed: Option<(K, u64)>,
}

impl<K, R, C> Default for MovedControls<K, R, C> {
    fn default() -> Self {
        Self {
            cause: None,
            targets: Vec::new(),
            generation: 0,
            pressed: None,
        }
    }
}

impl<K: Eq + Clone, R: Eq, C: Eq> MovedControls<K, R, C> {
    /// Install a layout. Unchanged rectangles keep their original deadline;
    /// another automatic move starts a fresh interval at this observation.
    pub fn observe(&mut self, cause: C, targets: impl IntoIterator<Item = (K, R)>, now: Instant) {
        let automatic = self.cause.as_ref().is_some_and(|old| old != &cause);
        self.cause = Some(cause);
        self.generation = self.generation.wrapping_add(1);
        self.targets = targets
            .into_iter()
            .map(|(key, rect)| {
                let old = self.targets.iter().find(|old| old.key == key);
                let moved = old.is_none_or(|old| old.rect != rect);
                let protect = automatic && moved;
                Target {
                    key,
                    rect,
                    changed_at: if protect {
                        Some(now)
                    } else {
                        old.and_then(|old| old.changed_at)
                    },
                    generation: if moved {
                        self.generation
                    } else {
                        old.map_or(self.generation, |old| old.generation)
                    },
                }
            })
            .collect();
    }

    /// Forget a closed surface, or start an explicit new human navigation.
    pub fn reset(&mut self) {
        self.cause = None;
        self.targets.clear();
        self.pressed = None;
    }

    fn inactive(target: &Target<K, R>, now: Instant) -> bool {
        target
            .changed_at
            .is_some_and(|at| now.saturating_duration_since(at) < TARGET_SETTLE)
    }

    pub fn enabled(&self, key: &K, now: Instant) -> bool {
        self.targets
            .iter()
            .find(|target| &target.key == key)
            .is_none_or(|target| !Self::inactive(target, now))
    }

    /// Consume an input at a disabled rectangle before looking for another hit.
    pub fn blocked_at(&self, now: Instant, contains: impl Fn(&R) -> bool) -> bool {
        self.targets
            .iter()
            .any(|target| Self::inactive(target, now) && contains(&target.rect))
    }

    /// Draw these rectangles with disabled styling (or the shared fade).
    pub fn inactive_rects(&self, now: Instant) -> impl Iterator<Item = &R> {
        self.targets
            .iter()
            .filter(move |target| Self::inactive(target, now))
            .map(|target| &target.rect)
    }

    /// Time until the next protected control becomes usable. Merge this with
    /// the surface's next wake instead of polling an otherwise idle window.
    pub fn wait(&self, now: Instant) -> Option<Duration> {
        self.next_deadline()
            .map(|deadline| deadline.saturating_duration_since(now))
    }

    /// Earliest retained expiry, for window loops that schedule absolute wakes.
    pub fn next_deadline(&self) -> Option<Instant> {
        self.targets
            .iter()
            .filter_map(|target| target.changed_at)
            .map(|at| at + TARGET_SETTLE)
            .min()
    }

    /// Use on the surface's existing timer to redraw once the interval ends.
    /// This schedules no polling or timer of its own.
    pub fn expire(&mut self, now: Instant) -> bool {
        let mut changed = false;
        for target in &mut self.targets {
            if target.changed_at.is_some() && !Self::inactive(target, now) {
                target.changed_at = None;
                changed = true;
            }
        }
        changed
    }

    /// Pair pointer presses and releases as well as keeping the app's identity
    /// check. A press during protection, or before a move, never activates later.
    pub fn press(&mut self, key: Option<&K>, now: Instant) -> bool {
        self.pressed = key
            .and_then(|key| self.targets.iter().find(|target| &target.key == key))
            .filter(|target| !Self::inactive(target, now))
            .map(|target| (target.key.clone(), target.generation));
        key.is_none_or(|key| self.enabled(key, now))
    }

    pub fn release(&mut self, key: &K, now: Instant) -> bool {
        let pressed = self.pressed.take();
        self.targets
            .iter()
            .find(|target| &target.key == key)
            .is_none_or(|target| {
                !Self::inactive(target, now)
                    && pressed.as_ref().is_some_and(|(key, generation)| {
                        key == &target.key && *generation == target.generation
                    })
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn only_an_automatic_move_or_arrival_disables_a_target() {
        let now = crate::clock::behaviour();
        let mut guard = MovedControls::default();
        guard.observe(0, [(1, (0, 10)), (2, (10, 20))], now);
        guard.observe(0, [(1, (1, 11)), (2, (10, 20))], now);
        assert!(guard.enabled(&1, now));
        guard.observe(1, [(1, (2, 12)), (2, (10, 20)), (3, (20, 30))], now);
        assert!(!guard.enabled(&1, now));
        assert!(guard.enabled(&2, now));
        assert!(!guard.enabled(&3, now));
        assert_eq!(guard.inactive_rects(now).count(), 2);
        assert_eq!(guard.next_deadline(), Some(now + TARGET_SETTLE));
        assert!(guard.blocked_at(now, |&(start, end)| (start..end).contains(&5)));
        assert!(!guard.enabled(&1, now + Duration::from_millis(499)));
        assert!(guard.enabled(&1, now + Duration::from_millis(500)));
        assert!(guard.expire(now + TARGET_SETTLE));
        assert_eq!(guard.next_deadline(), None);
        assert!(!guard.expire(now + TARGET_SETTLE));
    }

    #[test]
    fn repeated_observations_keep_the_deadline_and_latest_moves_restart_it() {
        let now = crate::clock::behaviour();
        let mut guard = MovedControls::default();
        guard.observe(0, [(1, 0)], now);
        guard.observe(1, [(1, 1)], now);
        guard.observe(1, [(1, 1)], now + Duration::from_millis(400));
        assert!(guard.enabled(&1, now + TARGET_SETTLE));
        guard.observe(2, [(1, 2)], now + Duration::from_millis(450));
        assert!(!guard.enabled(&1, now + Duration::from_millis(949)));
        assert!(guard.enabled(&1, now + Duration::from_millis(950)));
        guard.observe(3, [], now);
        assert_eq!(guard.inactive_rects(now).count(), 0);
    }

    #[test]
    fn a_blocked_press_and_a_press_before_a_move_never_activate_after_settling() {
        let now = crate::clock::behaviour();
        let mut guard = MovedControls::default();
        guard.observe(0, [(1, 0)], now);
        assert!(guard.press(Some(&1), now));
        guard.observe(1, [(1, 1)], now);
        assert!(!guard.release(&1, now + TARGET_SETTLE));
        assert!(!guard.press(Some(&1), now));
        assert!(!guard.release(&1, now + TARGET_SETTLE));
        assert!(guard.press(Some(&1), now + TARGET_SETTLE));
        assert!(guard.release(&1, now + TARGET_SETTLE));
        guard.reset();
        guard.observe(9, [(1, 2)], now);
        assert!(guard.enabled(&1, now));
    }
}
