//! What the Installations page lists when the scripted footage recorder started
//! it (`docs/agents/reference/FOOTAGE.md`, "Settings' Installations page").
//!
//! A recording runs sealed and cannot reach the host's saved-build helper, so
//! the page would say the helper is missing. When the script names saved
//! builds, the recorder hands the page the helper's own answer to
//! `seeddesk-saved-build list --json` for them ([`VARIABLE`]), and the stand-in
//! ([`StandIn`]) answers the page's requests with it: the list goes through the
//! very parser the helper's output goes through, which validates and sorts it,
//! so the rows, their badges, the Load buttons and the confirmation the page
//! asks for are the page's own.
//!
//! The answer describes a machine inside a live SeedDesk login whose saved
//! builds all speak its login contract, the ordinary case: confirming a load
//! there restarts SeedDesk, and the helper never answers the page before the
//! restart closes it. A recording restarts nothing, so the stand-in's load
//! stays under way: the page shows the load running, as a person sees it in
//! the moment before SeedDesk restarts. Nothing is run and nothing on the
//! recording machine is read or changed.
//!
//! The page knows it is recorded by the recorder's clock, which only the
//! footage build of the shared toolkit reads; the stand-in is compiled into
//! every build, tested with the page, and taken by none but a recording that
//! named saved builds.

use super::controller::{Job, Outcome};
use super::model::{parse_list_json, Operation};

/// The variable the recorder names the helper's `list --json` answer in.
pub const VARIABLE: &str = "SEEDDESK_FOOTAGE_SAVED_BUILDS";

#[derive(Clone, Debug)]
pub(super) struct StandIn {
    answer: Vec<u8>,
}

impl StandIn {
    /// The stand-in, when the footage recorder started this window and its
    /// script named saved builds; none otherwise, and the page asks the host's
    /// helper as ever.
    pub(super) fn from_environment() -> Option<Self> {
        seeddesk_app_window::footage::wall()?;
        let answer = std::env::var_os(VARIABLE)?;
        Some(Self::answering(answer.into_encoded_bytes()))
    }

    pub(super) fn answering(answer: Vec<u8>) -> Self {
        Self { answer }
    }

    /// The operation, answered on the window's own loop: a list is finished
    /// at once, so it reaches the frame of the request in every recording.
    pub(super) fn start(&self, operation: &Operation) -> Box<dyn Job> {
        match operation {
            Operation::List => Box::new(Answered(match parse_list_json(&self.answer) {
                Ok(snapshot) => Outcome {
                    snapshot: Some(snapshot),
                    status: None,
                    failure: None,
                },
                Err(failure) => Outcome {
                    snapshot: None,
                    status: None,
                    failure: Some(failure),
                },
            })),
            Operation::Load { .. } => Box::new(Restarting),
        }
    }
}

struct Answered(Outcome);

impl Job for Answered {
    fn is_finished(&self) -> bool {
        true
    }

    fn join(self: Box<Self>) -> Outcome {
        self.0
    }
}

/// A load in a live login: the restart that would end it never comes.
struct Restarting;

impl Job for Restarting {
    fn is_finished(&self) -> bool {
        false
    }

    fn join(self: Box<Self>) -> Outcome {
        Outcome::default()
    }
}

#[cfg(test)]
#[path = "footage_tests.rs"]
mod tests;
