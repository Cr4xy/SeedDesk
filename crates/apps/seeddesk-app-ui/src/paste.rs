//! Pair a delayed window paste with the destination that requested it.
use crate::clipboard::{Clipboard, Want};

pub struct PendingPaste<D> {
    destination: Option<D>,
}

impl<D> Default for PendingPaste<D> {
    fn default() -> Self {
        Self { destination: None }
    }
}

impl<D> PendingPaste<D> {
    /// A later request replaces the earlier one, just as the clipboard does.
    pub fn request(&mut self, clipboard: &mut Clipboard, want: Want, destination: D) -> bool {
        self.request_with(destination, || clipboard.paste_for_window(want))
    }

    /// Bind only a transfer that actually started. Also serves transports
    /// whose acceptance is already known, and deterministic callers.
    pub fn request_with(&mut self, destination: D, start: impl FnOnce() -> bool) -> bool {
        let started = start();
        self.destination = started.then_some(destination);
        started
    }

    pub fn take<R>(&mut self, result: R) -> Option<(D, R)> {
        self.destination
            .take()
            .map(|destination| (destination, result))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_the_latest_started_destination_receives_one_answer() {
        let mut pending = PendingPaste::default();
        assert_eq!(pending.take(1), None);
        pending.request_with("old", || true);
        pending.request_with("new", || true);
        assert_eq!(pending.take(2), Some(("new", 2)));
        assert_eq!(pending.take(3), None);
        pending.request_with("started", || true);
        assert!(!pending.request_with("empty", || false));
        assert_eq!(pending.take(4), None);
    }
}
