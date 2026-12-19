//! Nonvisual client state. The form actor runs these methods, never painting
//! or an input callback.

use super::service::{self, Operation, Relay, Request, Snapshot};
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

    pub fn set_remember(&mut self, remember: bool) {
        if self.stale {
            self.problem = Some(Problem::InvalidSelection);
            return;
        }
        self.perform(Operation::SetRemember { remember });
    }

    pub fn forget(&mut self, program: &str) {
        if self.stale
            || !self
                .snapshot
                .as_ref()
                .is_some_and(|snapshot| snapshot.programs.iter().any(|row| row.program == program))
        {
            self.problem = Some(Problem::InvalidSelection);
            return;
        }
        self.perform(Operation::Forget {
            program: program.into(),
        });
    }

    fn ask(&mut self, operation: Operation) -> Result<Snapshot, Problem> {
        let body = serde_json::to_vec(&Request::new(operation))
            .expect("screen sharing request is small typed data");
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
            // change already sent, and never sends that change twice.
            let uncertain = answer;
            answer = self.ask(Operation::Query).or(uncertain);
        }
        match answer {
            Ok(snapshot) => {
                self.problem = snapshot.error.clone().map(Problem::Refused);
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
