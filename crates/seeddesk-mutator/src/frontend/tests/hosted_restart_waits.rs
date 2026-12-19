//! Restart waits over real hosts, the real sandbox and typed MCP portal.
//! Only the session launch records are simulated; no model polls the wait.

use super::hosted::{
    chat_after_a_first_turn, codex_tool_record_path, descendants_of, projection, say_in_chat,
};
use super::*;
use crate::frontend::headless::{hosted::set_session, HeadlessMutator};
use crate::restart_wait::DurableRestartWait;

const RESUMED: &str = "Mutator resumed this conversation from its wait for a SeedDesk restart.";
const STEP: Duration = Duration::from_millis(500);
const START: u64 = 1_790_000_000;

fn commit(repository: &Path, label: &str) -> String {
    assert!(Command::new("git")
        .arg("-C")
        .arg(repository)
        .args(["commit", "--allow-empty", "-m", label])
        .status()
        .unwrap()
        .success());
    head_of(repository)
}

fn session_record(directory: &Path, session: &str, broker: &str, host: &str) {
    fs::create_dir_all(directory.join("performance")).unwrap();
    seeddesk_atomic_file::write(directory.join("host-build-id"), host).unwrap();
    seeddesk_atomic_file::write(
        directory.join("performance/current.json"),
        serde_json::to_vec(&serde_json::json!({
            "run_id": session, "broker_build_id": broker, "generation_build_id": broker,
            "captured_unix_seconds": START + 60, "session_uptime_seconds": 60.0
        }))
        .unwrap(),
    )
    .unwrap();
}

fn shows_restart_wait(status: &str) -> bool {
    status.starts_with("Waiting for SeedDesk to restart onto ")
        || status == "Waiting for a SeedDesk restart"
}

struct WaitingChat {
    headless: HeadlessMutator,
    identity: String,
    directory: PathBuf,
    old: String,
    needed: String,
    newer: String,
}

impl WaitingChat {
    fn open() -> Self {
        set_session("restart-wait-before");
        let (temporary, repository) = test_repository_with_providers();
        let directory = temporary.path().to_path_buf();
        let old = head_of(&repository);
        let needed = commit(&repository, "the landed host fix");
        let newer = commit(&repository, "later canonical work");
        session_record(&directory, "restart-wait-before", &old, &old);
        let mut headless =
            HeadlessMutator::open_hosted_with(temporary, repository, &[Backend::Codex]);
        headless.report_idle_merge_manager();
        let (_, identity) = chat_after_a_first_turn(&mut headless);
        Self {
            headless,
            identity,
            directory,
            old,
            needed,
            newer,
        }
    }

    fn say(&mut self, text: &str) {
        say_in_chat(&mut self.headless, &self.identity, text);
    }

    fn ask(&mut self, commit: Option<&str>) {
        let _ = fs::remove_file(self.answer_path());
        self.say(&commit.map_or_else(
            || "ParkUntilRestarted".to_owned(),
            |commit| format!("ParkUntilRestarted {commit}"),
        ));
    }

    fn wait(&self) -> Option<DurableRestartWait> {
        self.headless
            .mutator
            .chat_store
            .read_restart_wait(&self.identity)
            .unwrap()
    }

    /// Wait for all UI-visible parked-restart state, not just persisted wait/reaped provider: the
    /// window updates a tick after host reaping, and after restart shows "Starting this chat" until
    /// a turn after adopting the restarted host.
    fn await_parked(&mut self) {
        let identity = self.identity.clone();
        self.headless.run_until_time_passes(
            "the parked wait to show in the chat",
            STEP,
            |headless| {
                headless
                    .mutator
                    .chat_store
                    .read_restart_wait(&identity)
                    .unwrap()
                    .is_some()
                    && headless
                        .hosted()
                        .host_pid(&identity)
                        .is_some_and(|host| descendants_of(host).is_empty())
                    && headless.mutator.chats.iter().any(|entry| {
                        entry.identity() == identity
                            && entry.shared.provider_parked
                            && entry.shared.restart_wait.is_some()
                            && entry.agent_is_running()
                            && shows_restart_wait(&entry.status_line(now_unix_ms()).0)
                    })
                    && projection(headless, &identity)
                        .iter()
                        .any(|(_, text)| text.contains("Use Restart SeedDesk in the title bar"))
            },
        );
    }

    fn restart(mut self, session: &str, broker: &str, host: &str) -> Self {
        session_record(&self.directory, session, broker, host);
        self.headless = self.headless.restart_hosted(session);
        self.headless.report_idle_merge_manager();
        self
    }

    fn resumed(&self) -> usize {
        self.headless
            .hosted()
            .provider_input_log()
            .matches(RESUMED)
            .count()
    }

    fn await_resumed(&mut self) {
        let identity = self.identity.clone();
        self.headless.run_until_time_passes(
            "the single continuation and its turn to finish",
            STEP,
            |headless| {
                headless
                    .hosted()
                    .provider_input_log_of(Backend::Codex)
                    .matches(RESUMED)
                    .count()
                    == 1
                    && headless
                        .mutator
                        .chat_store
                        .read_restart_wait(&identity)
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

    fn answer_path(&self) -> PathBuf {
        codex_tool_record_path(&self.headless, "seeddesk-mutator-restart-park")
    }

    fn answer(&mut self) -> String {
        let path = self.answer_path();
        self.headless
            .run_until_time_passes("the immediate answer", STEP, |_| {
                fs::read_to_string(&path)
                    .ok()
                    .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
                    .is_some()
            });
        let result: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
        assert!(result.get("probe_error").is_none(), "{result}");
        result["tool_result"]["call"]["text"]
            .as_array()
            .unwrap()
            .iter()
            .map(|text| text.as_str().unwrap())
            .collect::<Vec<_>>()
            .join("\n")
    }
}

#[test]
fn restart_wait_survives_wrong_builds_and_resumes_once_on_a_containing_build() {
    seeddesk_test_seal::seal_test!();
    let mut chat = WaitingChat::open();
    chat.ask(Some(&chat.needed.clone()));
    chat.await_parked();
    let saved = chat.wait().unwrap();
    chat.headless
        .mutator
        .chat_store
        .write_restart_notice(
            &chat.identity,
            &crate::DurableRestartNotice::new("restart-wait-before", saved.model),
        )
        .unwrap();
    let (old, newer) = (chat.old.clone(), chat.newer.clone());
    // Replacing Mutator/hosts inside the same session is not a restart,
    // even if they are now built from the required source.
    chat = chat.restart("restart-wait-before", &newer, &newer);
    chat.await_parked();
    assert_eq!(chat.resumed(), 0);
    assert_eq!(chat.wait().unwrap().id, saved.id);
    chat = chat.restart("restart-wait-wrong-broker", &old, &newer);
    chat.await_parked();
    assert_eq!(chat.resumed(), 0);
    chat = chat.restart("restart-wait-wrong-host", &newer, &old);
    chat.await_parked();
    assert_eq!(chat.resumed(), 0);
    chat = chat.restart("restart-wait-containing", &newer, &newer);
    chat.await_resumed();
    let log = chat.headless.hosted().provider_input_log();
    let wake = log.split(RESUMED).nth(1).unwrap();
    assert!(
        wake.contains(&format!("Running SeedDesk source commit: {newer}")),
        "{wake}"
    );
    assert!(
        wake.contains(&format!("Running Mutator chat-host source commit: {newer}")),
        "{wake}"
    );
    assert!(wake.contains("included in both running builds"), "{wake}");
    assert!(
        wake.contains(&crate::manager::send_time_label(START * 1000)),
        "{wake}"
    );
    assert!(
        !log.contains("SeedDesk was restarted while you were working."),
        "a courtesy notice woke the wait too"
    );
    // Simulate death after the continuation became durable but before
    // retiring the wait. The recovered ending retains the same outbox ID.
    let mut ending = saved;
    ending.woke = Some(crate::restart_wait::RestartWake::Restarted);
    ending.running = crate::restart_wait::RunningSession {
        session: "restart-wait-containing".to_owned(),
        seeddesk_commit: Some(newer.clone()),
        host_commit: Some(newer.clone()),
        started_unix_seconds: Some(START),
        includes_requested_commit: Some(true),
    };
    chat.headless
        .mutator
        .chat_store
        .write_restart_wait(&chat.identity, &ending)
        .unwrap();
    chat = chat.restart("restart-wait-another", &newer, &newer);
    let identity = chat.identity.clone();
    chat.headless
        .run_until_time_passes("the restored chat to be listed", STEP, |headless| {
            headless
                .mutator
                .chats
                .iter()
                .any(|entry| entry.identity() == identity && !entry.agent_is_running())
                && headless
                    .mutator
                    .chat_store
                    .read_restart_wait(&identity)
                    .unwrap()
                    .is_none()
        });
    assert_eq!(chat.resumed(), 1);
}

#[test]
fn a_restart_wait_ends_early_when_the_person_writes() {
    seeddesk_test_seal::seal_test!();
    let mut chat = WaitingChat::open();
    chat.ask(Some(&chat.needed.clone()));
    chat.await_parked();
    chat.say("Continue with independent work");
    chat.await_resumed();
    let log = chat.headless.hosted().provider_input_log();
    let wake = log.split(RESUMED).nth(1).unwrap();
    assert!(
        wake.contains("The person sent new input, which ended the wait early."),
        "{wake}"
    );
    assert!(
        wake.contains("not included in both running builds"),
        "{wake}"
    );
    assert!(wake.contains("Continue with independent work"), "{wake}");
}

#[test]
fn unknown_and_unlanded_commits_are_refused_without_parking() {
    seeddesk_test_seal::seal_test!();
    let mut chat = WaitingChat::open();
    chat.ask(Some(&"f".repeat(40)));
    assert!(chat.answer().contains("unknown to this repository"));
    let canonical = chat.headless.mutator.project_root.clone();
    let unlanded = commit(&canonical, "an unlanded detached fixture");
    assert!(Command::new("git")
        .arg("-C")
        .arg(&canonical)
        .args(["reset", "--hard", &chat.newer])
        .status()
        .unwrap()
        .success());
    chat.ask(Some(&unlanded));
    assert!(chat.answer().contains("not reachable from canonical"));
    assert_eq!(chat.wait(), None);
    assert_eq!(chat.resumed(), 0);
}
