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
    /// What the last reading of the desktop said is wrong.
    problem: Option<Problem>,
    /// Why the last thing the person asked for was not done. Reading again
    /// leaves it standing until they act again.
    refused: Option<Problem>,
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
            refused: None,
            stale: true,
            offset: 0,
            previous_offsets: Vec::new(),
        }
    }

    pub fn snapshot(&self) -> Option<&Snapshot> {
        self.snapshot.as_ref()
    }
    #[cfg(test)]
    pub fn problem(&self) -> Option<&Problem> {
        self.problems().next()
    }
    /// Everything there is to say is wrong, each thing once.
    pub fn problems(&self) -> impl Iterator<Item = &Problem> {
        let read = self
            .problem
            .as_ref()
            .filter(|problem| self.refused.as_ref() != Some(problem));
        self.refused.as_ref().into_iter().chain(read)
    }
    pub fn stale(&self) -> bool {
        self.stale
    }

    pub fn refresh(&mut self) {
        self.perform(Operation::Query);
    }

    /// The person does something new: what came of the last thing is read.
    pub fn acted(&mut self) {
        self.refused = None;
    }

    pub fn set_mode(&mut self, source: &str, mode: Mode) {
        if self.stale
            || !self
                .snapshot
                .as_ref()
                .is_some_and(|snapshot| snapshot.rows.iter().any(|row| row.source == source))
        {
            self.refused = Some(Problem::InvalidSelection);
            return;
        }
        self.perform(Operation::Set {
            source: source.into(),
            mode,
        });
    }

    pub fn set_do_not_disturb(&mut self, enabled: bool) {
        if self.stale {
            self.refused = Some(Problem::InvalidSelection);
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
                // The desktop says why it refused a change only in its answer
                // to that change, never to a later reading.
                if !query {
                    self.refused.clone_from(&self.problem);
                }
                self.offset = snapshot.offset;
                self.snapshot = Some(snapshot);
                self.stale = false;
            }
            Err(problem) => {
                if query {
                    self.problem = Some(problem);
                } else {
                    self.refused = Some(problem);
                }
                self.stale = true;
            }
        }
    }
}
