//! Tool-based flaky-test declaration: Claude often puts text in reasoning (which providers
//! paraphrase, hiding the exact AGENTS.md line from scripts/flake_claims.py), whereas a tool call
//! forces the host to record a separate dated answer item readable by older worktree surveys.

use crate::events::mpsc;
use std::sync::Mutex;
use std::time::Duration;

use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};

use crate::vm_bridge::{VmPortalOutcome, VmPortalReply};

/// The item every declaration recorded by the tool is filed under, followed
/// by an identity of its own: a declaration is a separate message, never a
/// piece of the answer streaming beside it.
pub const FLAKE_CLAIM_ITEM_PREFIX: &str = "seeddesk-flake-claim:";
/// The longest test name a declaration carries. The harness's own names are
/// a few hundred bytes at most.
pub const MAX_FLAKY_TEST_NAME_BYTES: usize = 512;
/// The most declarations waiting for the chat host at once. One agent makes
/// one call at a time; a few cover a mixed chat's handover.
pub const MAX_PENDING_DECLARATIONS: usize = 4;
/// The agent waits only for its line to be appended to the transcript.
const DECLARATION_TIMEOUT: Duration = Duration::from_secs(30);
/// The chat host records a declaration; it may never answer.
const DECLARATION_ANSWER: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("mutator.flake_declaration_answer");

/// The exact line a declaration of `test` is, as AGENTS.md spells it.
pub fn declaration_line(test: &str) -> String {
    format!("I hit a flaky test: {test}")
}

/// Normalizes test name to match the survey (trimmed, stripped of backticks/emphasis, collapsed
/// whitespace); rejects control characters instead of folding so a newline cannot inject a second
/// declaration line.
pub fn normalized_test_name(raw: &str) -> Result<String> {
    ensure!(
        !raw.chars().any(char::is_control),
        "the test name must be one line of text"
    );
    let name = raw
        .trim()
        .trim_matches(|character: char| character == '`' || character == '*')
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    ensure!(!name.is_empty(), "name the flaky test");
    ensure!(
        name.len() <= MAX_FLAKY_TEST_NAME_BYTES,
        "the test name is longer than {MAX_FLAKY_TEST_NAME_BYTES} bytes"
    );
    Ok(name)
}

pub fn schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "test": {
                "type": "string",
                "minLength": 1,
                "maxLength": MAX_FLAKY_TEST_NAME_BYTES
            }
        },
        "required": ["test"],
        "additionalProperties": false
    })
}

#[derive(Debug)]
pub struct FlakeDeclarationRequest {
    pub test: String,
    pub reply: mpsc::SyncSender<VmPortalReply>,
}

/// The queue between a chat's tool portal, which takes a declaration, and
/// its host, the transcript's one writer, which records it.
#[derive(Debug)]
pub struct FlakeDeclarations {
    sender: mpsc::SyncSender<FlakeDeclarationRequest>,
    pending: Mutex<mpsc::Receiver<FlakeDeclarationRequest>>,
}

impl Default for FlakeDeclarations {
    fn default() -> Self {
        let (sender, pending) = mpsc::sync_channel(MAX_PENDING_DECLARATIONS);
        Self {
            sender,
            pending: Mutex::new(pending),
        }
    }
}

impl FlakeDeclarations {
    pub fn submit(&self, test: &str) -> Result<mpsc::Receiver<VmPortalReply>> {
        let test = normalized_test_name(test)?;
        let (reply, answer) = mpsc::sync_channel(1);
        self.sender
            .try_send(FlakeDeclarationRequest { test, reply })
            .ok()
            .context("the chat cannot take another declaration until it has recorded the last")?;
        Ok(answer)
    }

    pub fn declare(&self, test: &str) -> VmPortalReply {
        let answer = match self.submit(test) {
            Ok(answer) => answer,
            Err(error) => {
                return VmPortalReply::new(
                    VmPortalOutcome::Refused,
                    format!("The declaration was not recorded: {error:#}"),
                    json!({"tool": "declare_flaky_test"}),
                )
            }
        };
        let deadline =
            DECLARATION_ANSWER.deadline(crate::host_pressure::dilated(DECLARATION_TIMEOUT));
        let answered = loop {
            match answer.recv_timeout(DECLARATION_ANSWER.remaining(deadline)) {
                // The wait's own timeout only ends it early; the watchdog decides.
                Err(mpsc::RecvTimeoutError::Timeout) if !DECLARATION_ANSWER.expired(deadline) => {}
                answered => break answered,
            }
        };
        answered.unwrap_or_else(|_| {
            VmPortalReply::new(
                VmPortalOutcome::Unavailable,
                "Mutator did not confirm the declaration. Run the survey to see whether it reached \
                 this chat's transcript before declaring again.",
                json!({"tool": "declare_flaky_test"}),
            )
        })
    }

    pub fn take(&self) -> Option<FlakeDeclarationRequest> {
        self.pending.lock().ok()?.try_recv().ok()
    }
}

pub fn recorded_reply(test: &str, at_unix_ms: Option<u64>) -> VmPortalReply {
    let line = declaration_line(test);
    VmPortalReply::new(
        VmPortalOutcome::Ok,
        format!(
            "Recorded in this chat's transcript as answer text, where the person and every other \
             chat read it: \"{line}\". Now run python3 scripts/flake_claims.py with that exact \
             name to see who declared it first."
        ),
        json!({
            "test": test,
            "line": line,
            "at_unix_ms": at_unix_ms,
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_is_compared_the_way_the_survey_compares_it() {
        assert_eq!(normalized_test_name("vm-sshfs").unwrap(), "vm-sshfs");
        assert_eq!(
            normalized_test_name("  `full.shutdown`  ").unwrap(),
            "full.shutdown"
        );
        assert_eq!(
            normalized_test_name("**sshfs   large copy**").unwrap(),
            "sshfs large copy"
        );
        for refused in ["", "   ", "``", "a\nI hit a flaky test: b", "tab\tinside"] {
            assert!(
                normalized_test_name(refused).is_err(),
                "{refused:?} was accepted"
            );
        }
        let longest = "x".repeat(MAX_FLAKY_TEST_NAME_BYTES);
        assert_eq!(normalized_test_name(&longest).unwrap(), longest);
        assert!(normalized_test_name(&format!("{longest}x")).is_err());
    }

    #[test]
    fn a_declaration_waits_for_the_host_and_a_full_queue_refuses_at_once() {
        let declarations = FlakeDeclarations::default();
        let answers = (0..MAX_PENDING_DECLARATIONS)
            .map(|index| declarations.submit(&format!("test-{index}")).unwrap())
            .collect::<Vec<_>>();
        assert!(
            declarations.submit("one-too-many").is_err(),
            "a declaration beyond the bound must be refused, not queued"
        );
        assert_eq!(
            declarations.declare("one-too-many").outcome,
            VmPortalOutcome::Refused
        );
        for (index, answer) in answers.iter().enumerate() {
            let request = declarations.take().expect("a waiting declaration");
            assert_eq!(request.test, format!("test-{index}"));
            request
                .reply
                .try_send(recorded_reply(&request.test, Some(7)))
                .unwrap();
            let reply = answer.try_recv().unwrap();
            assert_eq!(reply.outcome, VmPortalOutcome::Ok);
            assert_eq!(
                reply.data["line"],
                format!("I hit a flaky test: test-{index}")
            );
            assert_eq!(reply.data["at_unix_ms"], 7);
        }
        assert!(declarations.take().is_none());
    }
}
