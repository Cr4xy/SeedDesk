//! Nonvisual client state. A page runs these methods on its form actor or
//! owned worker, never from painting or an input callback.

use super::service::{self, Mode, Operation, Relay, Request, Snapshot};
use seeddesk_app_services::desktop_service::NoAnswer;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Problem {
    Unavailable(String),
    Unconfirmed(String),
    InvalidReply,
    InvalidSelection,
    Refused(String),
}

pub struct Controller {
    relay: Relay,
    snapshot: Option<Snapshot>,
    problem: Option<Problem>,
    stale: bool,
    offset: usize,
    previous_offsets: Vec<usize>,
}

impl Controller {
    pub fn new() -> Self {
        Self::with_relay(service::relay())
    }

    pub(super) fn with_relay(relay: Relay) -> Self {
        Self {
            relay,
            snapshot: None,
            problem: None,
            stale: true,
            offset: 0,
            previous_offsets: Vec::new(),
        }
    }

    pub fn snapshot(&self) -> Option<&Snapshot> {
        self.snapshot.as_ref()
    }
    pub fn problem(&self) -> Option<&Problem> {
        self.problem.as_ref()
    }
    pub fn stale(&self) -> bool {
        self.stale
    }

    pub fn refresh(&mut self) {
        self.perform(Operation::Query);
    }

    pub fn set_mode(&mut self, source: &str, mode: Mode) {
        if self.stale
            || !self
                .snapshot
                .as_ref()
                .is_some_and(|snapshot| snapshot.rows.iter().any(|row| row.source == source))
        {
            self.problem = Some(Problem::InvalidSelection);
            return;
        }
        self.perform(Operation::Set {
            source: source.into(),
            mode,
        });
    }

    pub fn set_do_not_disturb(&mut self, enabled: bool) {
        if self.stale {
            self.problem = Some(Problem::InvalidSelection);
            return;
        }
        self.perform(Operation::SetDnd { enabled });
    }

    pub fn retry(&mut self) {
        // An unanswered mutation may still have happened. Read first rather
        // than silently replaying what the desktop did not confirm.
        if self.stale {
            self.refresh();
        } else if self
            .snapshot
            .as_ref()
            .is_some_and(|snapshot| snapshot.unsaved)
        {
            self.perform(Operation::Retry);
        } else {
            self.refresh();
        }
    }

    pub fn next_page(&mut self) {
        if let Some(next) = self
            .snapshot
            .as_ref()
            .filter(|_| !self.stale)
            .and_then(|s| s.next)
        {
            // Encoded-size limits may shorten a page. Keep the actual cursor
            // trail, bounded even if a desktop returns an endless sequence.
            if self.previous_offsets.len() == 512 {
                self.previous_offsets.remove(0);
            }
            self.previous_offsets.push(self.offset);
            self.offset = next;
            self.refresh();
        }
    }

    pub fn previous_page(&mut self) {
        if !self.stale {
            self.offset = self.previous_offsets.pop().unwrap_or(0);
            self.refresh();
        }
    }

    fn ask(&mut self, operation: Operation) -> Result<Snapshot, Problem> {
        let body = serde_json::to_vec(&Request::new(self.offset, operation))
            .expect("notification request is small typed data");
        let answer = (self.relay)(&body).map_err(|error| match error {
            NoAnswer::StillWorking(reason) => Problem::Unconfirmed(reason),
            NoAnswer::Unreachable(reason) => Problem::Unavailable(reason),
        })?;
        service::decode(&answer).map_err(|_| Problem::InvalidReply)
    }

    fn perform(&mut self, operation: Operation) {
        let query = matches!(operation, Operation::Query);
        let mut answer = self.ask(operation);
        if !query && matches!(answer, Err(Problem::Unconfirmed(_))) {
            // Query is read-only. It may establish the result of the single
            // mutation already sent, and never sends that mutation twice.
            let uncertain = answer;
            answer = self.ask(Operation::Query).or(uncertain);
        }
        match answer {
            Ok(snapshot) => {
                self.problem = snapshot.error.clone().map(Problem::Refused);
                self.offset = snapshot.offset;
                self.snapshot = Some(snapshot);
                self.stale = false;
            }
            Err(problem) => {
                self.problem = Some(problem);
                self.stale = true;
            }
        }
    }
}
