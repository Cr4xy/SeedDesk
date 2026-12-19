//! Hosted gate and focused-command tests: backgrounding running gates, restart durability,
//! self-landing waits preserving merge offers, and Keep Going submission (harness in
//! frontend/headless/hosted.rs).

use super::hosted::{
    chat_with_an_open_worktree, codex_tool_record_path, continuations_from, say_in_chat,
};
use super::*;
use crate::frontend::headless::HeadlessMutator;
use crate::gate::parking::DurableGateWait;
use std::os::unix::fs::{FileTypeExt, OpenOptionsExt, PermissionsExt};

const RESUMED: &str = "Mutator resumed this conversation from its broker-owned gate wait.";
const PARKED_FOR_IT: &str = "so Mutator parked it for you";
/// What every diagnostic wake of a parked wait's observer reports.
const DIAGNOSTIC_WAKE: &str = "Repeated samples:";

/// The gate: say it is ready, then wait in the kernel for the outcome the test
/// writes into a FIFO in the worktree's ignored target directory, and finish
/// as an app-preview gate does.
const GATE_FIXTURE: &str = r#"#!/bin/sh
set -eu
mkdir -p target/release target/seeddesk-app-preview-catalog/seeddesk-app-catalog
rm -f target/gate-release
mkfifo target/gate-release
echo parking-gate-ready
while :; do
[ -p target/gate-release ] || exit 8
release=
read release <target/gate-release || release=
case "$release" in
'') ;;
stall) echo parking-gate-still-waiting ;;
*) break ;;
esac
done
if [ "$release" = failure ]; then echo parking-fixture-failed >&2; exit 9; fi
printf app >target/release/seeddesk-app-example-app # atomic-write: exempt read after the fixture gate exits
chmod 0500 target/release/seeddesk-app-example-app
printf '{"schema":CATALOG_SCHEMA,"build_id":"fixture","applications":[]}' >target/seeddesk-app-preview-catalog/seeddesk-app-catalog/catalog.json # atomic-write: exempt read after the fixture gate exits
echo parking-fixture-completed
"#;

const FOCUSED_COMMAND: &str = "./fake-focused.sh";
const RESUMED_FOCUSED: &str =
    "Mutator resumed this conversation from its broker-owned wait for your focused command.";

const FOCUSED_FIXTURE: &str = r#"#!/bin/sh
set -eu
mkdir -p target
rm -f target/gate-release
mkfifo target/gate-release
echo 'focused-fixture-started' >&2
release=
while [ -z "$release" ]; do
[ -p target/gate-release ] || exit 8
read release <target/gate-release || release=
done
echo "focused-fixture-compiled-$release"
[ "$release" = success ] || exit 7
"#;

/// Hosted window over a repo whose make check and make flake-gate use the gate fixture, with one
/// chat past its first turn and holding a committed app change.
struct GateChat {
    headless: HeadlessMutator,
    index: usize,
    identity: String,
    worktree: PathBuf,
}

impl GateChat {
    fn open() -> Self {
        let (temporary, repository) = test_repository_with_providers();
        let fixture = repository.join("fake-gate.sh");
        seeddesk_atomic_file::write(
            &fixture,
            GATE_FIXTURE.replace(
                "CATALOG_SCHEMA",
                &seeddesk_core::desktop_protocol::REPOSITORY_CATALOG_SCHEMA.to_string(),
            ),
        )
        .unwrap();
        fs::set_permissions(&fixture, fs::Permissions::from_mode(0o755)).unwrap();
        let focused = repository.join("fake-focused.sh");
        seeddesk_atomic_file::write(&focused, FOCUSED_FIXTURE).unwrap();
        fs::set_permissions(&focused, fs::Permissions::from_mode(0o755)).unwrap();
        seeddesk_atomic_file::write(
            repository.join("Makefile"),
            "check flake-gate:\n\t./fake-gate.sh\n",
        )
        .unwrap();
        run_git(
            &repository,
            &["add", "Makefile", "fake-gate.sh", "fake-focused.sh"],
        );
        run_git(&repository, &["commit", "-q", "-m", "gate fixture"]);
        let mut headless = HeadlessMutator::open_hosted(temporary, repository);
        // A host resumes an agent on its own only once a window has told it
        // the chat's merge stage.
        headless.report_idle_merge_manager();
        let (index, identity) = chat_with_an_open_worktree(&mut headless);
        let worktree = headless.mutator.chats[index].shared.worktree.clone();
        fs::create_dir_all(worktree.join("apps/example-app/src")).unwrap();
        seeddesk_atomic_file::write(
            worktree.join("apps/example-app/src/main.rs"),
            "fn main() {}\n",
        )
        .unwrap();
        run_git(&worktree, &["add", "apps/example-app"]);
        run_git(&worktree, &["commit", "-q", "-m", "app gate change"]);
        Self {
            headless,
            index,
            identity,
            worktree,
        }
    }

    fn say(&mut self, text: &str) {
        self.index = say_in_chat(&mut self.headless, &self.identity, text);
    }

    fn gate_wait(&self) -> Option<DurableGateWait> {
        self.headless
            .mutator
            .chat_store
            .read_gate_wait(&self.identity)
            .expect("read the chat's gate wait")
    }

    /// Every continuation a gate wait handed the agent, oldest first.
    fn continuations(&self) -> Vec<String> {
        continuations_from(&self.headless, RESUMED)
    }

    fn focused_continuations(&self) -> Vec<String> {
        continuations_from(&self.headless, RESUMED_FOCUSED)
    }

    /// Wait until the focused command has said it started, in its retained
    /// output, while its agent's wait is still open.
    fn await_started(&mut self) {
        let attempt = self.gate_wait().expect("the agent's own wait").attempt_id;
        let output = self
            .worktree
            .join(crate::gate::DIAGNOSTIC_LOG_DIRECTORY)
            .join(format!("{attempt}.log"));
        self.headless
            .run_until("the focused command to say it started", |_| {
                fs::read_to_string(&output)
                    .is_ok_and(|text| text.contains("focused-fixture-started"))
            });
        assert!(
            self.gate_wait()
                .is_some_and(|wait| wait.attempt_id == attempt && wait.outcome.is_none()),
            "the parked focused command woke its agent before it started"
        );
    }

    /// Wait until the gate is parked on the agent's behalf — `implicit` — or
    /// on its own request, with the provider that ran the turn reaped.
    fn await_parked(&mut self, implicit: bool) {
        let what = if implicit {
            "the gate the turn left running to be parked for the agent"
        } else {
            "the agent to park on its gate"
        };
        let identity = self.identity.clone();
        self.headless.run_until_shutdown(what, |headless| {
            headless
                .mutator
                .chat_store
                .read_gate_wait(&identity)
                .unwrap()
                .is_some_and(|wait| wait.implicit == implicit && wait.outcome.is_none())
                && !has_codex_provider(headless, &identity)
        });
    }

    fn release_gate(&mut self, outcome: &str) {
        release_gate(&mut self.headless, &self.worktree, outcome);
    }

    /// Wait until the agent has been handed `count` continuations in all and
    /// has finished the turn the last one began, with nothing left waiting.
    fn await_continuations(&mut self, count: usize) {
        let index = self.index;
        let identity = self.identity.clone();
        self.headless
            .run_until("the agent to be resumed and finish its turn", |headless| {
                headless
                    .hosted()
                    .provider_input_log()
                    .matches(RESUMED)
                    .count()
                    == count
                    && headless
                        .mutator
                        .chat_store
                        .read_gate_wait(&identity)
                        .unwrap()
                        .is_none()
                    && headless
                        .mutator
                        .chat_store
                        .read_chat_queued(&identity)
                        .unwrap()
                        .is_empty()
                    && !headless.mutator.chats[index].agent_is_running()
            });
    }
}

fn release_gate(headless: &mut HeadlessMutator, worktree: &Path, outcome: &str) {
    let release = worktree.join("target/gate-release");
    headless.run_until("the gate fixture to take its outcome", |_| {
        offer_outcome(&release, outcome)
    });
}

/// Write `outcome` into the FIFO at `release` if a fixture is reading it,
/// and say whether it was handed over.
fn offer_outcome(release: &Path, outcome: &str) -> bool {
    match fs::OpenOptions::new()
        .write(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(release)
    {
        Ok(mut fifo) => {
            if !fifo
                .metadata()
                .expect("inspect what the release path opened")
                .file_type()
                .is_fifo()
            {
                return false;
            }
            fifo.write_all(format!("{outcome}\n").as_bytes())
                .expect("hand the gate fixture its outcome");
            true
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        Err(error) if error.raw_os_error() == Some(libc::ENXIO) => false,
        Err(error) => panic!("open the gate fixture's FIFO: {error}"),
    }
}

#[test]
fn a_turn_that_ends_with_its_gate_running_is_resumed_once_when_the_gate_passes() {
    seeddesk_test_seal::seal_test!();
    let mut chat = GateChat::open();
    chat.say("StartGate acceptance");
    chat.await_parked(true);
    chat.release_gate("success");
    chat.await_continuations(1);
    let continuations = chat.continuations();
    let resumed = &continuations[0];
    assert!(
        resumed.contains("Authoritative result: passed"),
        "{resumed}"
    );
    assert!(resumed.contains(PARKED_FOR_IT), "{resumed}");
    assert!(
        resumed.contains("Output (complete, retained):"),
        "{resumed}"
    );
    assert!(!resumed.contains(DIAGNOSTIC_WAKE), "{resumed}");
}

/// The real tool can park on its own accepted work. The same host keeps
/// manual and automatic merge eligibility, and an older landing is ignored.
#[test]
fn a_self_landing_wait_keeps_manual_and_automatic_merge_offers_and_wakes_for_its_submission() {
    seeddesk_test_seal::seal_test!();
    let mut chat = GateChat::open();
    chat.say("StartGate acceptance");
    chat.await_parked(true);
    chat.release_gate("success");
    chat.await_continuations(1);
    let identity = chat.identity.clone();
    let index = chat.index;
    chat.say(&format!("ParkUntilLanded {identity}"));
    chat.headless.run_until_time_passes(
        "the accepted self wait to park and retain both merge offers",
        Duration::from_millis(500),
        |headless| {
            let entry = &headless.mutator.chats[index];
            entry
                .shared
                .landing_wait
                .as_ref()
                .is_some_and(|wait| wait.parked && wait.submission().is_some())
                && entry.header_candidate_action(None, true)
                    == Some(CandidateAction::MergeUnreviewed)
        },
    );
    let entry = &mut chat.headless.mutator.chats[index];
    assert_eq!(
        entry.header_candidate_action(None, true),
        Some(CandidateAction::MergeUnreviewed),
        "ordinary={:?} shift={:?} ready={} dirty={} workspace={:?} detail={:?} status={:?} liveness={:?} wait={:?}",
        entry.shared.candidate_action, entry.shared.unreviewed_candidate_action,
        entry.shared.build_ready, entry.shared.workspace_dirty, entry.shared.workspace_status,
        entry.shared.blocked_try_reason, entry.chat.status, entry.shared.liveness,
        entry.shared.landing_wait,
    );
    assert!(
        entry.auto_merge_press(None).is_none(),
        "parking grants no automatic approval"
    );
    entry.chat.auto_merge = true;
    assert_eq!(
        entry.auto_merge_press(None),
        Some((
            CandidateAction::MergeUnreviewed,
            CandidateRequest::AutomaticMerge
        ))
    );
    entry.chat.auto_merge = false;
    let saved = chat
        .headless
        .mutator
        .chat_store
        .read_landing_wait(&identity)
        .unwrap()
        .unwrap();
    let submission = saved.submission().unwrap().clone();
    let mut earlier = test_proposal(
        &format!("mutator/{identity}/chat-3"),
        ProposalStatus::Landed {
            canonical_oid: "d".repeat(40),
        },
    );
    earlier.commit_oid = "a".repeat(40);
    chat.headless.report_merge_manager_holding(vec![earlier]);
    chat.headless.run_until_time_passes(
        "the earlier landing to be reported",
        Duration::from_millis(500),
        |headless| {
            headless.mutator.chats[index]
                .shared
                .landing_records_sent
                .as_ref()
                .is_some_and(|(_, records)| {
                    records
                        .first()
                        .is_some_and(|record| record.submission.as_ref() == Some(&submission))
                })
        },
    );
    assert!(chat
        .headless
        .mutator
        .chat_store
        .read_landing_wait(&identity)
        .unwrap()
        .is_some());
    let mut landed = test_proposal(
        &format!("mutator/{identity}/chat-3"),
        ProposalStatus::Landed {
            canonical_oid: "e".repeat(40),
        },
    );
    landed.commit_oid = submission.commit.clone();
    chat.headless.report_merge_manager_holding(vec![landed]);
    chat.headless.run_until_time_passes(
        "the exact submission to resume its agent once",
        Duration::from_millis(500),
        |headless| {
            headless
                .hosted()
                .provider_input_log()
                .contains("wait for its own submission to land")
                && headless
                    .mutator
                    .chat_store
                    .read_landing_wait(&identity)
                    .unwrap()
                    .is_none()
        },
    );
    let input = chat.headless.hosted().provider_input_log();
    assert_eq!(
        input.matches("wait for its own submission to land").count(),
        1
    );
    assert!(input.contains(&submission.commit), "{input}");
    assert!(input.contains(&"e".repeat(40)), "{input}");
}

/// Mutator-parked waits survive restarts: the old host's gate ends, the new host restarts the same
/// gate without waking the agent, and the agent is resumed once with both the restart and
/// interrupted attempt.
#[test]
fn a_gate_parked_for_the_agent_is_taken_up_after_a_restart_and_resumed_once() {
    use crate::frontend::headless::hosted::set_session;
    use crate::frontend::restart::{
        arm_restart_notices, restart_notice_model, RestartNoticeTarget,
    };
    seeddesk_test_seal::seal_test!();
    set_session("seeddesk-session-before");
    let mut chat = GateChat::open();
    chat.say("StartGate acceptance");
    chat.await_parked(true);
    // What the window whose person confirms the restart writes for every
    // chat it sees working, which a parked chat is.
    let store = chat.headless.mutator.chat_store.clone();
    // The window hears the chat is parked from the host's next snapshot.
    let index = chat.index;
    chat.headless.run_until(
        "the window to read the parked chat as working",
        |headless| headless.mutator.chats[index].agent_is_running(),
    );
    let entry = &chat.headless.mutator.chats[index];
    let model =
        restart_notice_model(entry.chat.agent, entry.chat.voice).expect("a single-model chat");
    let identity = chat.identity.clone();
    arm_restart_notices(
        &store,
        &[RestartNoticeTarget {
            identity: identity.clone(),
            model,
        }],
        Some("seeddesk-session-before"),
    );
    let worktree = chat.worktree.clone();
    let interrupted = chat.gate_wait().expect("the parked wait").attempt_id;
    let mut headless = chat.headless.restart_hosted("seeddesk-session-after");
    // Wait in real time for the old sandbox lock to clear before advancing the fake session clock.
    let exited = crate::tests_prelude::test_deadline(crate::frontend::headless::hosted::HANG_GUARD);
    let process_lock = store.process_lock_path(&identity);
    assert!(
        seeddesk_wait::lock_free(&process_lock, &|| {
            seeddesk_test_seal::hang_guard::remaining(exited)
        })
        .expect("wait for the chat's process exclusion"),
        "the old host's process tree never exited: its process lock is {}",
        crate::frontend::headless::hosted::holders_of(&process_lock)
    );
    headless.report_idle_merge_manager();
    headless.run_until("the new window to list the parked chat", |headless| {
        headless
            .mutator
            .chats
            .iter()
            .any(|entry| entry.identity() == identity)
    });
    headless.run_until_time_passes(
        "the parked chat to be taken up and its gate started again",
        Duration::from_millis(500),
        |_| {
            store
                .read_gate_wait(&identity)
                .unwrap()
                .is_some_and(|wait| {
                    wait.implicit
                        && wait.interrupted_attempt.as_deref() == Some(interrupted.as_str())
                })
        },
    );
    assert!(
        !headless.hosted().provider_input_log().contains(RESUMED),
        "the agent was woken to run the gate again"
    );
    release_gate(&mut headless, &worktree, "success");
    headless.run_until_time_passes(
        "the agent to be resumed with the gate's verdict",
        Duration::from_millis(500),
        |headless| {
            headless
                .hosted()
                .provider_input_log()
                .matches(RESUMED)
                .count()
                == 1
                && store.read_gate_wait(&identity).unwrap().is_none()
                && store.read_chat_queued(&identity).unwrap().is_empty()
                && headless
                    .mutator
                    .chats
                    .iter()
                    .any(|entry| entry.identity() == identity && !entry.agent_is_running())
        },
    );
    let log = headless.hosted().provider_input_log();
    let resumed = log.split(RESUMED).nth(1).expect("the continuation");
    assert!(
        resumed.contains("Authoritative result: passed"),
        "{resumed}"
    );
    assert!(
        resumed.contains(&format!("Attempt {interrupted} ended without a verdict")),
        "{resumed}"
    );
    assert!(resumed.contains(PARKED_FOR_IT), "{resumed}");
    assert!(
        log.contains("SeedDesk was restarted while you were waiting on this gate."),
        "{log}"
    );
    assert!(
        !log.contains("SeedDesk was restarted while you were working."),
        "the restart was told twice: {log}"
    );
}

/// Parked focused commands belong to the broker: the provider is reaped, and on failure the agent
/// is resumed once with exit status, output tail, full-output path, and notice that it accepts
/// nothing.
#[test]
fn a_parked_focused_command_resumes_its_agent_with_its_exit_status() {
    seeddesk_test_seal::seal_test!();
    let mut chat = GateChat::open();
    chat.say(&format!("StartFocused {FOCUSED_COMMAND} and park"));
    chat.await_parked(false);
    let wait = chat.gate_wait().expect("the agent's own wait");
    let diagnostic = wait.diagnostic.expect("a focused command's wait names it");
    assert_eq!(diagnostic.operation, "focused_command");
    assert_eq!(diagnostic.command.as_deref(), Some(FOCUSED_COMMAND));
    assert!(!wait.flake_gate);
    chat.await_started();
    let identity = chat.identity.clone();
    assert!(
        !has_codex_provider(&chat.headless, &identity),
        "the parked agent's provider is running"
    );
    chat.release_gate("failure");
    let index = chat.index;
    chat.headless
        .run_until("the agent to be resumed and finish its turn", |headless| {
            headless
                .hosted()
                .provider_input_log()
                .matches(RESUMED_FOCUSED)
                .count()
                == 1
                && headless
                    .mutator
                    .chat_store
                    .read_gate_wait(&identity)
                    .unwrap()
                    .is_none()
                && !headless.mutator.chats[index].agent_is_running()
        });
    let continuations = chat.focused_continuations();
    let resumed = &continuations[0];
    assert!(resumed.contains("exit status 7"), "{resumed}");
    assert!(
        resumed.contains("focused-fixture-compiled-failure"),
        "{resumed}"
    );
    assert!(resumed.contains(FOCUSED_COMMAND), "{resumed}");
    assert!(resumed.contains("accepts nothing"), "{resumed}");
    let retained = chat
        .worktree
        .join(crate::gate::DIAGNOSTIC_LOG_DIRECTORY)
        .join(format!("{}.log", wait.attempt_id));
    assert!(
        resumed.contains(&format!(
            "Output (complete, retained): {}",
            retained.display()
        )),
        "{resumed}"
    );
    let log = fs::read_to_string(&retained).expect("the retained output");
    assert!(
        log.contains("focused-fixture-compiled-failure") && log.contains("SEEDDESK_GATE_LOG_END"),
        "{log}"
    );
    assert!(
        chat.continuations().is_empty(),
        "a focused command was reported as a gate"
    );
}

/// A Keep Going agent submits its exact accepted commit to the Merge Manager right after its gate
/// while the chat continues, the person's later press approves that exact proposal, and the resting
/// agent is reminded of its goal.
#[test]
fn a_keep_going_agent_submits_its_accepted_work_for_the_persons_later_press() {
    use seeddesk_workflow::merge_manager_protocol::{
        ManagerAction, ManagerRequest, ManagerResponse,
    };
    use std::io::{BufRead as _, Write as _};

    seeddesk_test_seal::seal_test!();
    let mut chat = GateChat::open();
    chat.say("StartGate acceptance");
    chat.await_parked(true);
    chat.release_gate("success");
    chat.await_continuations(1);
    let identity = chat.identity.clone();
    let index = chat.index;

    let sockets = tempfile::tempdir().unwrap();
    let socket_path = sockets.path().join("merge-manager.sock");
    let listener = std::os::unix::net::UnixListener::bind(&socket_path).unwrap();
    let (asked, actions) = std::sync::mpsc::channel::<ManagerAction>();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            let mut line = String::new();
            if std::io::BufReader::new(stream.try_clone().unwrap())
                .read_line(&mut line)
                .is_err()
            {
                continue;
            }
            let Ok(ManagerRequest::Act { action }) = serde_json::from_str(&line) else {
                continue;
            };
            let _ = serde_json::to_writer(
                &mut stream,
                &ManagerResponse::ActionAccepted {
                    proposal_id: Some("keep-going-proposal".to_owned()),
                    operation_id: None,
                    message: "accepted".to_owned(),
                },
            );
            let _ = stream.write_all(b"\n");
            if asked.send(action).is_err() {
                return;
            }
        }
    });
    chat.headless.mutator.merge_manager.socket_path = Some(socket_path);

    // Stopped, the agent is reminded of nothing until the person writes, so
    // the tool call below is the next thing it does whatever the timing.
    chat.headless.mutator.select_chat(index);
    chat.headless.mutator.stop_active_agent();
    chat.headless
        .run_until("the person's Stop to end the provider", |headless| {
            !has_codex_provider(headless, &identity)
        });
    chat.headless
        .mutator
        .chat_store
        .change_keep_going(
            &identity,
            &crate::KeepGoingChange::SwitchOn {
                goal: "Make the example app start faster.".to_owned(),
            },
        )
        .unwrap();
    // Typed as the person does. The stopped chat's host starts again for
    // it on the session's clock, which the wait below moves.
    chat.headless.focus();
    chat.headless.type_text(&format!(
        "CallTool {} {{}}",
        seeddesk_mutator_backend::keep_going::SUBMIT_TOOL_NAME
    ));
    chat.headless.press_key(Keysym::Return, None);
    let outcome = codex_tool_record_path(
        &chat.headless,
        &format!(
            "seeddesk-mutator-tool-{}",
            seeddesk_mutator_backend::keep_going::SUBMIT_TOOL_NAME
        ),
    );
    chat.headless.run_until_time_passes(
        "the submission to be handed over and answered",
        Duration::from_millis(500),
        |_| {
            fs::read_to_string(&outcome)
                .ok()
                .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
                .is_some()
        },
    );
    let answer = fs::read_to_string(&outcome).unwrap();
    assert!(
        answer.contains("waits for the person's Merge press"),
        "{answer}\nits hosts said:\n{}",
        chat.headless.hang_diagnostics()
    );
    let ManagerAction::SubmitProposal {
        automatic,
        commit_oid,
        ..
    } = actions.recv_timeout(Duration::from_secs(60)).unwrap()
    else {
        panic!("the window asked the manager something other than a submission");
    };
    assert!(!automatic, "Auto merge is off, so the person presses");
    let kept = chat
        .headless
        .mutator
        .chat_store
        .read_kept_submission(&identity)
        .unwrap()
        .expect("the submission is kept for the person's press");
    assert_eq!(kept.proposal_id, "keep-going-proposal");
    assert_eq!(kept.submission.commit, commit_oid);

    chat.headless.run_until_time_passes(
        "the chat to offer its submitted work",
        Duration::from_millis(500),
        |headless| {
            headless.mutator.chats[index]
                .shared
                .kept_submission
                .as_ref()
                .is_some_and(|kept| kept.proposal_id == "keep-going-proposal")
        },
    );
    chat.headless.mutator.select_chat(index);
    chat.headless.mutator.merge_active_kept_submission();
    let approval = loop {
        if let action @ (ManagerAction::ApproveUnreviewedProposal { .. }
        | ManagerAction::ApproveStableProposal { .. }) =
            actions.recv_timeout(Duration::from_secs(60)).unwrap()
        {
            break action;
        }
    };
    let (ManagerAction::ApproveUnreviewedProposal {
        proposal_id,
        expected_commit_oid,
    }
    | ManagerAction::ApproveStableProposal {
        proposal_id,
        expected_commit_oid,
    }) = approval
    else {
        unreachable!()
    };
    assert_eq!(proposal_id, "keep-going-proposal");
    assert_eq!(expected_commit_oid, commit_oid);
    chat.headless.run_until_time_passes(
        "the kept offer to be spent",
        Duration::from_millis(500),
        |headless| {
            headless
                .mutator
                .chat_store
                .read_kept_submission(&identity)
                .unwrap()
                .is_none()
                && headless.mutator.chats[index].header_candidate_action(None, false)
                    != Some(CandidateAction::MergeSubmitted)
        },
    );

    // At rest the agent is reminded of its goal; reminder brake timing depends on the session clock
    // (covered by host tests), so switching Keep Going off stops reminders here.
    const REMINDED: &str = "Keep Going is on for this chat, and your turn ended";
    chat.headless.run_until_time_passes(
        "the resting agent to be reminded of its goal",
        Duration::from_millis(500),
        |headless| headless.hosted().provider_input_log().contains(REMINDED),
    );
    let input = chat.headless.hosted().provider_input_log();
    let reminder = &input[input.find(REMINDED).unwrap()..];
    assert!(
        reminder.contains("Make the example app start faster.")
            && reminder.contains(seeddesk_mutator_backend::keep_going::LEAVE_TOOL_NAME),
        "{input}"
    );
    chat.headless
        .mutator
        .chat_store
        .change_keep_going(&identity, &crate::KeepGoingChange::SwitchOff)
        .unwrap();
}

/// The header offers a Keep Going chat's submitted work only while its host makes no offer of its
/// own; once the host offers the chat's commit, that merge carries the submitted work too.
#[test]
fn the_header_offers_submitted_work_only_where_the_chat_offers_nothing_else() {
    seeddesk_test_seal::seal_test!();
    let mut headless = HeadlessMutator::open();
    let index = headless.store_chat("0000000000000000000000000000c0f2");
    headless.attach_host(index);
    let entry = &mut headless.mutator.chats[index];
    assert_eq!(entry.header_candidate_action(None, false), None);
    entry.shared.kept_submission = Some(seeddesk_mutator_backend::keep_going::KeptSubmissionWire {
        proposal_id: "keep-going-proposal".to_owned(),
        commit: "a".repeat(40),
        approval: crate::KeptApproval::Unreviewed,
    });
    assert_eq!(
        entry.header_candidate_action(None, false),
        Some(CandidateAction::MergeSubmitted)
    );
    entry.shared.candidate_action = Some(CandidateAction::MergeUnreviewed);
    assert_eq!(
        entry.header_candidate_action(None, false),
        Some(CandidateAction::MergeUnreviewed)
    );
    entry.shared.candidate_action = None;
    entry.shared.kept_submission_press_in_flight = true;
    assert_eq!(
        entry.header_candidate_action(None, false),
        None,
        "a press on its way is not offered twice"
    );
}
