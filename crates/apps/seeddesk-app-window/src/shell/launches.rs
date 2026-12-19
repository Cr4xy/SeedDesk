//! Holds press-triggered launches until the compositor grants a focus-stealing activation token or
//! PATIENCE elapses, after which they open without one.

use std::time::{Duration, Instant};

use seeddesk_app_ui::PendingActivationToken;

use super::{Application, Desk, WindowId};

pub const PATIENCE: Duration = Duration::from_millis(700);

struct Waiting<T> {
    what: T,
    token: Option<PendingActivationToken>,
    give_up_at: Instant,
}

pub struct Launches<T> {
    waiting: Vec<Waiting<T>>,
}

impl<T> Default for Launches<T> {
    fn default() -> Self {
        Self {
            waiting: Vec::new(),
        }
    }
}

impl<T> Launches<T> {
    /// Ask for a token for what the last press in `window` opens — `app_id`
    /// names the app it starts, when known — and hold `what` until it comes.
    pub fn ask<A: Application>(
        &mut self,
        desk: &mut Desk<A>,
        window: WindowId,
        app_id: Option<&str>,
        what: T,
    ) {
        let token = desk.activation_token(window, app_id);
        self.hold(what, token, Instant::now());
    }

    fn hold(&mut self, what: T, token: Option<PendingActivationToken>, now: Instant) {
        self.waiting.push(Waiting {
            what,
            token,
            give_up_at: now + PATIENCE,
        });
    }

    /// Everything whose token has arrived, with it, and everything that has
    /// waited long enough to be opened without one, in the order asked.
    pub fn ready(&mut self, now: Instant) -> Vec<(T, Option<String>)> {
        let mut ready = Vec::new();
        let mut waiting = Vec::new();
        for held in std::mem::take(&mut self.waiting) {
            match held.token.as_ref().and_then(PendingActivationToken::take) {
                Some(token) => ready.push((held.what, token)),
                None if held.token.is_none() || now >= held.give_up_at => {
                    ready.push((held.what, None));
                }
                None => waiting.push(held),
            }
        }
        self.waiting = waiting;
        ready
    }

    /// How long the loop may wait before something here has waited long
    /// enough; a token that arrives sooner wakes the loop itself.
    #[must_use]
    pub fn wait(&self, now: Instant) -> Option<Duration> {
        self.waiting
            .iter()
            .map(|held| held.give_up_at.saturating_duration_since(now))
            .min()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.waiting.is_empty()
    }

    pub fn retain(&mut self, mut keep: impl FnMut(&T) -> bool) {
        self.waiting.retain(|held| keep(&held.what));
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::{Launches, PATIENCE};

    #[test]
    fn without_a_token_to_wait_for_it_opens_at_once() {
        let now = Instant::now();
        let mut launches = Launches::default();
        launches.hold("https://example.org", None, now);
        assert_eq!(launches.ready(now), vec![("https://example.org", None)]);
        assert!(launches.is_empty());
    }

    #[test]
    fn a_token_that_never_comes_is_waited_for_only_so_long() {
        let now = Instant::now();
        let mut launches = Launches::default();
        launches.hold(
            "editor",
            Some(seeddesk_app_ui::PendingActivationToken::unanswered()),
            now,
        );
        assert!(launches.ready(now).is_empty(), "the token is still due");
        assert_eq!(launches.wait(now), Some(PATIENCE));
        assert!(launches
            .ready(now + PATIENCE - Duration::from_millis(1))
            .is_empty());
        assert_eq!(
            launches.ready(now + PATIENCE),
            vec![("editor", None)],
            "then it opens without one rather than not at all"
        );
    }

    #[test]
    fn what_a_closed_window_asked_for_is_forgotten() {
        let now = Instant::now();
        let mut launches = Launches::default();
        launches.hold((1, "a"), None, now);
        launches.hold((2, "b"), None, now);
        launches.retain(|(window, _)| *window != 1);
        assert_eq!(launches.ready(now), vec![((2, "b"), None)]);
    }
}
