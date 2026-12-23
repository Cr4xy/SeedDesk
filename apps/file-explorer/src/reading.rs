//! When the open folder is read: once something follows it, so that no change
//! falls between the two; again when a burst of changes has come to rest; and
//! from time to time where nothing can follow it.

use std::time::{Duration, Instant};

use seeddesk_app_file_browser::app::{ListOwner, Request};
use seeddesk_app_file_browser::settle::Settle;

/// How long a folder just opened waits to be followed before it is read
/// anyway: far longer than a healthy disk takes, and too short to be noticed
/// on one that does not answer.
pub(crate) const ARMING: Duration = Duration::from_millis(100);
/// How often a folder nothing can follow is read again while its window has
/// the keyboard. Coming back to the window reads it at once.
pub(crate) const REFRESH: Duration = Duration::from_secs(12);

#[derive(Default)]
pub(crate) struct Reading {
    /// Until when a folder just opened waits to be followed.
    until: Option<Instant>,
    /// What is asked about that folder meanwhile.
    kept: Vec<Request>,
    /// It was read before anything followed it, so a change in between may
    /// have gone unheard.
    early: bool,
    settle: Settle,
    refresh: Option<Instant>,
}

/// Whether `request` reads what the list shows, or asks Git about it.
fn reads(request: &Request) -> bool {
    matches!(
        request,
        Request::Listing(_)
            | Request::ListDirectory {
                owner: ListOwner::Main,
                ..
            }
            | Request::RemoteListing {
                owner: ListOwner::Main,
                ..
            }
            | Request::TrashList { .. }
            | Request::Git { .. }
    )
}

impl Reading {
    /// Another folder was opened.
    pub(crate) fn opened(&mut self, now: Instant) {
        self.until = Some(now + ARMING);
        self.early = false;
        self.settle.clear();
        self.refresh = None;
    }

    /// What may be asked now of everything the window has to ask. While the
    /// open folder is being armed its readings are kept back; leaving it
    /// withdraws them.
    pub(crate) fn admit(
        &mut self,
        requests: Vec<Request>,
        arming: bool,
        followed: bool,
        now: Instant,
    ) -> Vec<Request> {
        if requests
            .iter()
            .any(|request| matches!(request, Request::CancelMainListing))
        {
            // A model's commands are one slot the browser keeps filling, so
            // its request stays and carries whatever is in it by then.
            self.kept
                .retain(|request| matches!(request, Request::Listing(_)));
        }
        if arming && self.until.is_some_and(|until| now < until) {
            let mut admitted = Vec::new();
            for request in requests {
                if !reads(&request) {
                    admitted.push(request);
                    continue;
                }
                if matches!(request, Request::Git { .. }) {
                    self.kept
                        .retain(|request| !matches!(request, Request::Git { .. }));
                }
                self.kept.push(request);
            }
            return admitted;
        }
        self.until = None;
        let mut admitted = std::mem::take(&mut self.kept);
        admitted.extend(requests);
        self.early |= !followed && admitted.iter().any(reads);
        admitted
    }

    /// Something follows the open folder from now on. Whether it has to be
    /// read again for that.
    pub(crate) fn followed(&mut self) -> bool {
        std::mem::take(&mut self.early)
    }

    pub(crate) fn changed(&mut self, now: Instant) {
        self.settle.changed(now);
    }

    /// Whether what was heard has come to rest and is to be read.
    pub(crate) fn settled(&mut self, now: Instant) -> bool {
        self.settle.take_due(now)
    }

    /// Whether it is time to read a folder again that nothing follows.
    /// `wanted` is whether anybody would see it; the time counts from when
    /// that began.
    pub(crate) fn refresh(&mut self, wanted: bool, now: Instant) -> bool {
        if !wanted {
            self.refresh = None;
            return false;
        }
        let at = *self.refresh.get_or_insert(now + REFRESH);
        if now < at {
            return false;
        }
        self.refresh = Some(now + REFRESH);
        true
    }

    pub(crate) fn wait(&self, now: Instant) -> Option<Duration> {
        let until = self.until.filter(|_| !self.kept.is_empty());
        until
            .into_iter()
            .chain(self.refresh)
            .map(|at| at.saturating_duration_since(now))
            .chain(self.settle.wait(now))
            .min()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn list(request: u64) -> Request {
        Request::ListDirectory {
            owner: ListOwner::Main,
            request,
            path: PathBuf::from("/folder"),
        }
    }

    fn git(request: u64) -> Request {
        Request::Git {
            request,
            path: None,
        }
    }

    #[test]
    fn a_folder_is_read_once_it_is_followed_and_not_again_for_that() {
        let now = Instant::now();
        let mut reading = Reading::default();
        reading.opened(now);
        let space = Request::ClearHistory;
        assert_eq!(
            reading.admit(vec![space.clone(), list(1), git(1)], true, false, now),
            [space],
            "only what reads the folder waits"
        );
        assert_eq!(reading.wait(now), Some(ARMING));
        assert_eq!(reading.admit(vec![git(2)], true, false, now), []);
        assert!(!reading.followed(), "nothing was read too early");
        assert_eq!(
            reading.admit(Vec::new(), false, true, now),
            [list(1), git(2)],
            "and Git is asked once"
        );
        assert_eq!(reading.wait(now), None);
    }

    #[test]
    fn a_folder_that_cannot_be_followed_soon_is_read_anyway_and_again_once_it_is() {
        let now = Instant::now();
        let mut reading = Reading::default();
        reading.opened(now);
        assert_eq!(reading.admit(vec![list(1)], true, false, now), []);
        let late = now + ARMING;
        assert_eq!(reading.admit(Vec::new(), true, false, late), [list(1)]);
        assert!(reading.followed(), "a change in between went unheard");
        assert!(!reading.followed(), "and is made up for once");
    }

    #[test]
    fn leaving_a_folder_before_it_was_read_withdraws_its_reading() {
        let now = Instant::now();
        let mut reading = Reading::default();
        reading.opened(now);
        assert_eq!(reading.admit(vec![list(1), git(1)], true, false, now), []);
        reading.opened(now);
        let left = Request::CancelMainListing;
        assert_eq!(
            reading.admit(vec![left.clone(), list(2)], true, false, now),
            [left]
        );
        assert_eq!(reading.admit(Vec::new(), false, true, now), [list(2)]);
    }

    #[test]
    fn an_unfollowed_folder_is_refreshed_only_while_somebody_looks() {
        let now = Instant::now();
        let mut reading = Reading::default();
        assert!(!reading.refresh(true, now));
        assert_eq!(reading.wait(now), Some(REFRESH));
        assert!(!reading.refresh(true, now + REFRESH / 2));
        assert!(reading.refresh(true, now + REFRESH));
        assert!(!reading.refresh(false, now + REFRESH * 2));
        assert_eq!(reading.wait(now + REFRESH * 2), None, "nothing wakes it");
        assert!(
            !reading.refresh(true, now + REFRESH * 5),
            "the time away is not made up for here"
        );
    }
}
