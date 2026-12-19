//! Hosted park_until_landed tests: Codex double calls the real tool while the test feeds merge
//! manager snapshots to the window for stored sibling chats (harness in
//! frontend/headless/hosted.rs).

use super::hosted::{
    chat_after_a_first_turn, codex_tool_record_path, continuations_from, projection, say_in_chat,
};
use super::*;
use crate::frontend::headless::HeadlessMutator;
use crate::frontend::restart::{arm_restart_notices, RestartNoticeTarget};
use crate::landing_wait::DurableLandingWait;
use seeddesk_workflow::merge_manager_protocol::{ProposalRecord, ProposalStatus};

const RESUMED: &str = "Mutator resumed this conversation from its wait for other chats to land.";
const FIRST: &str = "1111111111111111111111111111111a";
const SECOND: &str = "2222222222222222222222222222222b";
/// Session clock step between window turns while waiting for a host; the window polls chats on its
/// own time-driven cadence.
const STEP: Duration = Duration::from_millis(500);

fn proposal(
    chat: &str,
    id: &str,
    submitted_unix_ms: u64,
    status: ProposalStatus,
) -> ProposalRecord {
    let mut proposal = test_proposal(&format!("mutator/{chat}/chat-3"), status);
    proposal.proposal_id = id.to_owned();
    proposal.submitted_unix_ms = submitted_unix_ms;
    proposal
}

fn landed(chat: &str, id: &str, submitted_unix_ms: u64, oid: char) -> ProposalRecord {
    proposal(
        chat,
        id,
        submitted_unix_ms,
        ProposalStatus::Landed {
            canonical_oid: oid.to_string().repeat(40),
        },
    )
}

/// A hosted window with one Codex chat that has had a first turn, and the
/// two chats it waits for stored beside it.
struct WaitingChat {
    headless: HeadlessMutator,
    identity: String,
}

impl WaitingChat {
    fn open() -> Self {
        let mut headless = HeadlessMutator::open_hosted_with_providers();
        headless.report_idle_merge_manager();
        let (_, identity) = chat_after_a_first_turn(&mut headless);
        headless.store_chat(FIRST);
        headless.store_chat(SECOND);
        Self { headless, identity }
    }

    fn index(&self) -> usize {
        self.headless.chat_index_of(&self.identity)
    }

    fn say(&mut self, text: &str) {
        say_in_chat(&mut self.headless, &self.identity, text);
    }

    fn ask_to_wait(&mut self, chats: &[&str]) {
        let _ = fs::remove_file(codex_tool_record_path(
            &self.headless,
            "seeddesk-mutator-landing-park",
        ));
        self.say(&format!("ParkUntilLanded {}", chats.join(" ")));
    }

    /// Restart the SeedDesk session over the same store with restart notices armed for notices,
    /// waiting until the old host's process tree has exited.
    fn restart(self, notices: &[RestartNoticeTarget], before: &str, after: &str) -> Self {
        let store = self.headless.mutator.chat_store.clone();
        arm_restart_notices(&store, notices, Some(before));
        let WaitingChat { headless, identity } = self;
        let headless = headless.restart_hosted(after);
        let exited =
            crate::tests_prelude::test_deadline(crate::frontend::headless::hosted::HANG_GUARD);
        let process_lock = store.process_lock_path(&identity);
        assert!(
            seeddesk_wait::lock_free(&process_lock, &|| {
                seeddesk_test_seal::hang_guard::remaining(exited)
            })
            .expect("wait for the chat's process exclusion"),
            "the old host's process tree never exited: its process lock is {}",
            crate::frontend::headless::hosted::holders_of(&process_lock)
        );
        Self { headless, identity }
    }

    fn wait(&self) -> Option<DurableLandingWait> {
        self.headless
            .mutator
            .chat_store
            .read_landing_wait(&self.identity)
            .expect("read the chat's wait")
    }

    /// Wait until the agent is parked (provider reaped and notice written in chat); the host writes
    /// the notice once it reaps the provider rather than waiting for process exit.
    fn await_parked(&mut self) {
        let identity = self.identity.clone();
        self.headless.run_until_time_passes(
            "the agent to park until its chats land",
            STEP,
            |headless| {
                headless
                    .mutator
                    .chat_store
                    .read_landing_wait(&identity)
                    .unwrap()
                    .is_some()
                    && !has_codex_provider(headless, &identity)
                    && parked_notice(headless, &identity).is_some()
            },
        );
    }

    fn await_landed(&mut self, count: usize) {
        let identity = self.identity.clone();
        self.headless.run_until_time_passes(
            "the wait to note the chats that landed",
            STEP,
            |headless| {
                headless
                    .mutator
                    .chat_store
                    .read_landing_wait(&identity)
                    .unwrap()
                    .is_some_and(|wait| wait.landed() == count)
            },
        );
    }

    fn manager_holds(&mut self, proposals: Vec<ProposalRecord>) {
        self.headless.report_merge_manager_holding(proposals);
    }

    /// Every continuation a wait handed the agent, oldest first.
    fn continuations(&self) -> Vec<String> {
        continuations_from(&self.headless, RESUMED)
    }

    /// Wait until the agent has been handed `count` continuations and has
    /// finished the turn the last one began, with no wait left standing.
    fn await_resumed(&mut self, count: usize) {
        let identity = self.identity.clone();
        self.headless.run_until_time_passes(
            "the agent to be resumed and finish its turn",
            STEP,
            |headless| {
                headless
                    .hosted()
                    .provider_input_log()
                    .matches(RESUMED)
                    .count()
                    == count
                    && headless
                        .mutator
                        .chat_store
                        .read_landing_wait(&identity)
                        .unwrap()
                        .is_none()
                    && headless
                        .mutator
                        .chat_store
                        .read_chat_queued(&identity)
                        .unwrap()
                        .is_empty()
                    && headless
                        .mutator
                        .chats
                        .iter()
                        .any(|entry| entry.identity() == identity && !entry.agent_is_running())
            },
        );
    }

    fn await_turn_end(&mut self) {
        let identity = self.identity.clone();
        self.headless
            .run_until_time_passes("the agent's turn to end", STEP, |headless| {
                headless
                    .mutator
                    .chat_store
                    .read_chat_queued(&identity)
                    .unwrap()
                    .is_empty()
                    && headless
                        .mutator
                        .chats
                        .iter()
                        .any(|entry| entry.identity() == identity && !entry.agent_is_running())
            });
    }

    fn transcript_of(&self, chat: &str) -> String {
        self.headless
            .mutator
            .chat_store
            .log_path(chat)
            .display()
            .to_string()
    }
}

fn parked_notice(headless: &HeadlessMutator, identity: &str) -> Option<usize> {
    projection(headless, identity)
        .iter()
        .position(|(speaker, text)| {
            *speaker == Speaker::System && text.starts_with("Agent parked until")
        })
}

/// First waited chat landing updates the notice with chat links and shared header/sidebar status
/// without waking the agent; the last landing resumes the agent once with each canonical commit and
/// transcript path.
#[test]
fn a_wait_resumes_its_agent_once_after_the_last_of_its_chats_has_landed() {
    seeddesk_test_seal::seal_test!();
    let mut chat = WaitingChat::open();
    chat.ask_to_wait(&[FIRST, SECOND]);
    chat.await_parked();
    let parked = chat.wait().expect("the wait");
    assert_eq!(parked.landed(), 0);
    let index = chat.index();
    chat.headless
        .run_until_time_passes("the window to show the wait", STEP, |headless| {
            headless.mutator.chats[index].status_line(0).0
                == "Waiting for 2 chats' work to land · 0 of 2 landed"
        });

    chat.manager_holds(vec![landed(FIRST, "p-1", 1, 'd')]);
    chat.await_landed(1);
    chat.headless
        .run_until_time_passes("the window to show the first landing", STEP, |headless| {
            headless.mutator.chats[index].status_line(0).0
                == "Waiting for 2 chats' work to land · 1 of 2 landed"
        });
    assert!(
        chat.continuations().is_empty(),
        "one landing woke the agent"
    );
    let notice = projection(&chat.headless, &chat.identity)
        .into_iter()
        .rev()
        .find(|(speaker, text)| {
            *speaker == Speaker::System && text.starts_with("Agent parked until")
        })
        .expect("the wait's notice")
        .1;
    assert!(
        notice.contains(&format!("(chat:{FIRST}) · landed in dddddddddd")),
        "{notice}"
    );
    assert!(
        notice.contains(&format!("(chat:{SECOND}) · not landed yet")),
        "{notice}"
    );

    chat.manager_holds(vec![
        landed(FIRST, "p-1", 1, 'd'),
        landed(SECOND, "p-2", 2, 'e'),
    ]);
    chat.await_resumed(1);
    let resumed = &chat.continuations()[0];
    assert!(
        resumed.contains("Every chat you waited for has landed on canonical."),
        "{resumed}"
    );
    for (waited, oid) in [(FIRST, 'd'), (SECOND, 'e')] {
        assert!(
            resumed.contains(&format!(
                "[chat {waited}](chat:{waited}) landed on canonical in {}. Transcript: {}",
                oid.to_string().repeat(40),
                chat.transcript_of(waited)
            )),
            "{resumed}"
        );
    }
    // Nothing further wakes the agent for the same wait, however often the
    // window reports on those chats again over another whole exchange.
    chat.say("Smoke again");
    chat.await_turn_end();
    assert!(chat
        .headless
        .hosted()
        .provider_input_log()
        .ends_with("Smoke again\n"));
    assert_eq!(chat.continuations().len(), 1);
}

/// The person writing to a parked chat ends the wait: the agent is handed
/// the wait's ending and then the person's words, as one turn.
#[test]
fn the_person_writing_to_the_chat_ends_the_wait_as_one_turn() {
    seeddesk_test_seal::seal_test!();
    let mut chat = WaitingChat::open();
    chat.ask_to_wait(&[FIRST, SECOND]);
    chat.await_parked();
    chat.say("Stop waiting and summarize the first wave.");
    chat.await_resumed(1);
    let log = chat.headless.hosted().provider_input_log();
    let resumed = log.find(RESUMED).expect("the continuation");
    let woke = log
        .find("The person sent new input, which ended the wait. 0 of 2 chats had landed.")
        .expect("why the wait ended");
    let words = log
        .find("Stop waiting and summarize the first wave.")
        .expect("the person's words");
    assert!(resumed < woke && woke < words, "{log}");
    assert_eq!(chat.continuations().len(), 1);
}

/// A landing wait survives a SeedDesk restart without waking the agent, resuming it once when all
/// waited chats land with the restart noted in that same message.
#[test]
fn a_wait_is_taken_up_after_a_restart_and_resumes_its_agent_once() {
    use crate::frontend::headless::hosted::set_session;
    seeddesk_test_seal::seal_test!();
    set_session("seeddesk-session-before");
    let mut chat = WaitingChat::open();
    chat.ask_to_wait(&[FIRST, SECOND]);
    chat.await_parked();
    let index = chat.index();
    chat.headless.run_until_time_passes(
        "the window to read the parked chat as working",
        STEP,
        |headless| headless.mutator.chats[index].agent_is_running(),
    );
    // What the window whose person confirms the restart writes for every
    // chat it sees working, which a parked chat is.
    let notices = chat.headless.mutator.restart_notice_targets();
    assert_eq!(
        notices
            .iter()
            .map(|notice| notice.identity.as_str())
            .collect::<Vec<_>>(),
        [chat.identity.as_str()]
    );
    let before = chat.wait().expect("the wait");
    let mut chat = chat.restart(
        &notices,
        "seeddesk-session-before",
        "seeddesk-session-after",
    );
    chat.manager_holds(vec![landed(FIRST, "p-1", 1, 'd')]);
    let identity = chat.identity.clone();
    chat.headless.run_until_time_passes(
        "the parked chat to be taken up and its wait to note the first landing",
        STEP,
        |headless| {
            headless.hosted().host_pid(&identity).is_some()
                && headless
                    .mutator
                    .chat_store
                    .read_landing_wait(&identity)
                    .unwrap()
                    .is_some_and(|wait| wait.landed() == 1)
        },
    );
    assert_eq!(chat.wait().unwrap().id, before.id, "the same wait goes on");
    assert!(
        chat.continuations().is_empty(),
        "the restart woke the agent"
    );

    chat.manager_holds(vec![
        landed(FIRST, "p-1", 1, 'd'),
        landed(SECOND, "p-2", 2, 'e'),
    ]);
    chat.await_resumed(1);
    let log = chat.headless.hosted().provider_input_log();
    let resumed = &chat.continuations()[0];
    assert!(
        resumed.contains("SeedDesk was restarted while you were waiting for other chats to land."),
        "{resumed}"
    );
    assert!(
        resumed.contains("Every chat you waited for has landed on canonical."),
        "{resumed}"
    );
    assert!(
        !log.contains("SeedDesk was restarted while you were working."),
        "the restart was told twice: {log}"
    );
}
