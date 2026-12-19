//! Nonvisual client state for the "Access to SeedDesk's files" page.

use super::service::{self, Entry, Operation, Relay, Reply, Request};
use seeddesk_app_services::desktop_service::NoAnswer;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Problem {
    Unavailable,
    Unconfirmed,
    InvalidReply,
    InvalidSelection,
    DesktopMismatch,
    DesktopInvalidEntry,
    DesktopRefused,
}

pub struct Controller {
    relay: Relay,
    entries: Option<Vec<Entry>>,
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
            entries: None,
            problem: None,
            stale: true,
        }
    }

    pub fn entries(&self) -> Option<&[Entry]> {
        self.entries.as_deref()
    }

    pub fn problem(&self) -> Option<&Problem> {
        self.problem.as_ref()
    }

    pub fn stale(&self) -> bool {
        self.stale
    }

    pub fn refresh(&mut self) {
        self.perform(Operation::List);
    }

    pub fn forget(&mut self, key: &str) {
        if self.stale
            || !self
                .entries
                .as_ref()
                .is_some_and(|entries| entries.iter().any(|entry| entry.key == key))
        {
            self.problem = Some(Problem::InvalidSelection);
            return;
        }
        self.perform(Operation::Forget {
            key: key.to_owned(),
        });
    }

    fn ask(&mut self, operation: Operation) -> Result<Vec<Entry>, Problem> {
        let body = serde_json::to_vec(&Request::new(operation))
            .expect("own_files request is small typed data");
        let answer = (self.relay)(&body).map_err(|error| match error {
            NoAnswer::StillWorking(_) => Problem::Unconfirmed,
            NoAnswer::Unreachable(_) => Problem::Unavailable,
        })?;
        match service::decode(&answer).map_err(|_| Problem::InvalidReply)? {
            Reply::OwnFiles { entries } => Ok(entries),
            Reply::Unavailable { code } => Err(match code.as_str() {
                "mismatch" => Problem::DesktopMismatch,
                "invalid_entry" => Problem::DesktopInvalidEntry,
                _ => Problem::DesktopRefused,
            }),
        }
    }

    fn perform(&mut self, operation: Operation) {
        let listing = matches!(operation, Operation::List);
        let mut answer = self.ask(operation);
        if !listing && matches!(answer, Err(Problem::Unconfirmed)) {
            // List is read-only. Asking once may establish the result of the
            // single forget already sent, without ever sending it twice.
            let uncertain = answer;
            answer = self.ask(Operation::List).or(uncertain);
        }
        match answer {
            Ok(entries) => {
                self.problem = None;
                self.entries = Some(entries);
                self.stale = false;
            }
            Err(problem) => {
                // Leave any previously listed entries intact so a refused or
                // lost reply never clears what the person was looking at.
                self.problem = Some(problem);
                self.stale = true;
            }
        }
    }
}
