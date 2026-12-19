//! Durable Release Gate parking over real hosts, real sandboxes, typed MCP
//! portal calls, inotify run-record watching, and pidfd supervisor watching.

use super::hosted::{
    await_message_taken, chat_after_a_first_turn, descendants_of, projection, select,
};
use super::*;
use crate::frontend::headless::{hosted::set_session, HeadlessMutator};
use crate::release_check_wait::DurableReleaseCheckWait;
use crate::release_checks;
use std::io::{BufRead, BufReader};
use std::process::{Child, ChildStdin, Command, Stdio};

const RESUMED: &str = "Mutator resumed this conversation from its Release Gate wait.";
const STEP: Duration = Duration::from_millis(250);
const RUN_ALL_A: &str = "20261216T210000Z-all-tests-a1b2c3";
const RUN_ALL_LATER: &str = "20261216T210200Z-all-tests-998877";
const RUN_MINT: &str = "20261216T210500Z-fresh-install-mint-d4e5f6";
const COMMIT: &str = "1111111111111111111111111111111111111111";

struct LiveSupervisor {
    child: Child,
    stdin: Option<ChildStdin>,
}

impl LiveSupervisor {
    fn spawn(check: &str) -> Self {
        let mut child = Command::new("python3")
            .args([
                "-c",
                "import sys; sys.stdout.write('R\\n'); sys.stdout.flush(); sys.stdin.read()",
                "release_checks.py",
                "supervise",
                "--check",
                check,
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn test release-check supervisor");
        let stdout = child.stdout.take().unwrap();
        let mut line = String::new();
        BufReader::new(stdout).read_line(&mut line).unwrap();
        assert_eq!(line.trim(), "R");
        let stdin = child.stdin.take();
        Self { child, stdin }
    }

    fn pid(&self) -> i32 {
        i32::try_from(self.child.id()).unwrap()
    }

    fn kill_and_reap(&mut self) {
        self.stdin = None;
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for LiveSupervisor {
    fn drop(&mut self) {
        self.kill_and_reap();
    }
}

struct RunFixture<'a> {
    run_id: &'a str,
    check: &'a str,
    name: &'a str,
    state: &'a str,
    supervisor_pid: Option<i32>,
    detail: Option<&'a str>,
    attempts: serde_json::Value,
}

struct ReleaseCheckChat {
    headless: HeadlessMutator,
    identity: String,
}

impl ReleaseCheckChat {
    fn open() -> Self {
        set_session("release-check-park-before");
        let (temporary, repository) = test_repository_with_providers();
        commit_file(
            &repository,
            "config/release_checks.json",
            &serde_json::to_string_pretty(&serde_json::json!({
                "schema": 1,
                "checks": [
                    {
                        "id": "all-tests",
                        "name": {"en": "All tests", "de": "Alle Tests"},
                        "description": {"en": "Runs every test job."},
                        "repeatable": true,
                        "steps": [["true"]]
                    },
                    {
                        "id": "fresh-install-mint",
                        "name": {"en": "Fresh install: Linux Mint", "de": "Frische Installation: Linux Mint"},
                        "description": {"en": "Installs into Mint."},
                        "repeatable": false,
                        "steps": [["true"]]
                    }
                ]
            }))
            .unwrap(),
            "add release checks config",
        );
        let mut headless =
            HeadlessMutator::open_hosted_with(temporary, repository, &[Backend::Codex]);
        headless.report_idle_merge_manager();
        let (_, identity) = chat_after_a_first_turn(&mut headless);
        Self { headless, identity }
    }

    fn home(&self) -> PathBuf {
        self.headless
            .mutator
            .chat_store
            .shared_state_directory
            .join(release_checks::HOME_DIRECTORY)
    }

    fn write_run(&self, fixture: RunFixture<'_>) -> PathBuf {
        let dir = release_checks::run_directory(&self.home(), fixture.run_id);
        fs::create_dir_all(&dir).unwrap();
        let record = serde_json::json!({
            "schema": 1,
            "run_id": fixture.run_id,
            "check": fixture.check,
            "name": fixture.name,
            "commit": COMMIT,
            "runs": 1,
            "state": fixture.state,
            "requested_unix_ms": 1_000,
            "started_unix_ms": 1_000,
            "finished_unix_ms": if fixture.state == "running" { serde_json::Value::Null } else { serde_json::json!(2_000) },
            "supervisor_pid": fixture.supervisor_pid,
            "detail": fixture.detail,
            "attempts": fixture.attempts,
        });
        seeddesk_atomic_file::write(
            dir.join(release_checks::RECORD_FILE),
            serde_json::to_vec_pretty(&record).unwrap(),
        )
        .unwrap();
        dir
    }

    fn say(&mut self, text: &str) {
        let index = self
            .headless
            .mutator
            .chats
            .iter()
            .position(|entry| entry.identity() == self.identity)
            .unwrap();
        if self.headless.mutator.active_chat != Some(index) {
            select(&mut self.headless, &self.identity);
        }
        self.headless.focus();
        self.headless.type_text(text);
        self.headless.press_key(Keysym::Return, None);
        await_message_taken(&mut self.headless, &self.identity, text);
    }

    fn answer_path(&self) -> PathBuf {
        crate::frontend::headless::hosted::ProviderDoubles::input_log(
            &self.headless.hosted().home,
            Backend::Codex,
        )
        .with_file_name(format!(
            "seeddesk-mutator-tool-{}",
            crate::release_check_wait::TOOL_NAME
        ))
    }

    fn ask(&mut self, args: serde_json::Value) {
        let _ = fs::remove_file(self.answer_path());
        self.say(&format!(
            "CallTool {} {args}",
            crate::release_check_wait::TOOL_NAME,
        ));
    }

    fn answer(&mut self) -> serde_json::Value {
        let path = self.answer_path();
        self.headless
            .run_until_time_passes("the tool answer", STEP, |_| {
                fs::read_to_string(&path)
                    .ok()
                    .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
                    .is_some()
            });
        let result: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
        assert!(result.get("probe_error").is_none(), "{result}");
        result
    }

    fn await_idle(&mut self) {
        let identity = self.identity.clone();
        self.headless
            .run_until_time_passes("the chat turn to finish idle", STEP, |headless| {
                headless
                    .mutator
                    .chats
                    .iter()
                    .any(|entry| entry.identity() == identity && !entry.agent_is_running())
            });
    }

    fn wait(&self) -> Option<DurableReleaseCheckWait> {
        self.headless
            .mutator
            .chat_store
            .read_release_check_wait(&self.identity)
            .unwrap()
    }

    fn await_parked_status(&mut self, expected_status: &str) {
        let identity = self.identity.clone();
        let expected = expected_status.to_owned();
        self.headless.run_until_time_passes(
            "the Release Gate park and status text to show in the chat",
            STEP,
            |headless| {
                headless
                    .mutator
                    .chat_store
                    .read_release_check_wait(&identity)
                    .unwrap()
                    .is_some_and(|wait| wait.woke.is_none())
                    && headless
                        .hosted()
                        .host_pid(&identity)
                        .is_some_and(|host| descendants_of(host).is_empty())
                    && headless.mutator.chats.iter().any(|entry| {
                        entry.identity() == identity
                            && entry.shared.provider_parked
                            && entry.shared.release_check_wait.is_some()
                            && entry.agent_is_running()
                            && entry.status_line(now_unix_ms()).0 == expected
                    })
                    && projection(headless, &identity)
                        .iter()
                        .any(|(_, text)| text.contains("Agent parked until "))
            },
        );
    }

    fn restart(mut self, session: &str) -> Self {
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

    fn await_resumed(&mut self, expected_count: usize) -> String {
        let identity = self.identity.clone();
        self.headless.run_until_time_passes(
            "the Release Gate continuation and its turn to finish",
            STEP,
            |headless| {
                headless
                    .hosted()
                    .provider_input_log()
                    .matches(RESUMED)
                    .count()
                    == expected_count
                    && headless
                        .mutator
                        .chat_store
                        .read_release_check_wait(&identity)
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
        let log = self.headless.hosted().provider_input_log();
        log.split(RESUMED).nth(expected_count).unwrap().to_owned()
    }
}

#[test]
fn validation_unknown_ids_and_already_settled_runs_answer_without_parking() {
    seeddesk_test_seal::seal_test!();
    let mut chat = ReleaseCheckChat::open();

    chat.ask(serde_json::json!({"runs": [RUN_ALL_A]}));
    let answer = chat.answer().to_string();
    assert!(answer.contains("Nothing was parked"), "{answer}");
    assert!(answer.contains(RUN_ALL_A), "{answer}");
    chat.await_idle();
    assert!(chat.wait().is_none());

    chat.ask(serde_json::json!({"runs": ["no-such-check"]}));
    let answer = chat.answer().to_string();
    assert!(
        answer.contains("Unknown Release Gate check no-such-check"),
        "{answer}"
    );
    chat.await_idle();

    // 3. Known check ID with only a finished run refuses check-ID parking.
    let passed_dir = chat.write_run(RunFixture {
        run_id: RUN_ALL_A,
        check: "all-tests",
        name: "All tests",
        state: "passed",
        supervisor_pid: None,
        detail: None,
        attempts: serde_json::json!([{
            "number": 1,
            "state": "passed",
            "steps": [{
                "command": ["make", "test-all-profile"],
                "exit_code": 0,
                "log": "run-1-step-1.log",
                "artifacts": null,
                "failures": []
            }]
        }]),
    });
    chat.ask(serde_json::json!({"runs": ["all-tests"]}));
    let answer = chat.answer().to_string();
    assert!(
        answer.contains("has no currently running run") && answer.contains(RUN_ALL_A),
        "{answer}"
    );
    chat.await_idle();

    chat.ask(serde_json::json!({"runs": [RUN_ALL_A]}));
    let answer = chat.answer().to_string();
    assert!(answer.contains("already satisfied"), "{answer}");
    assert!(answer.contains(RUN_ALL_A), "{answer}");
    assert!(answer.contains("state: passed"), "{answer}");
    assert!(
        answer.contains(&passed_dir.display().to_string()),
        "{answer}"
    );
    assert!(
        answer.contains(&passed_dir.join("run-1-step-1.log").display().to_string()),
        "{answer}"
    );
    chat.await_idle();
    assert!(chat.wait().is_none());

    // 5. Exact run_id whose supervisor is dead is reconciled to `interrupted`
    // and answers immediately without parking.
    chat.write_run(RunFixture {
        run_id: RUN_MINT,
        check: "fresh-install-mint",
        name: "Fresh install: Linux Mint",
        state: "running",
        supervisor_pid: Some(i32::MAX),
        detail: None,
        attempts: serde_json::json!([]),
    });
    chat.ask(serde_json::json!({"runs": [RUN_MINT]}));
    let answer = chat.answer().to_string();
    assert!(answer.contains("already satisfied"), "{answer}");
    assert!(answer.contains("state: interrupted"), "{answer}");
    assert!(answer.contains("supervisor ended"), "{answer}");
    chat.await_idle();
    let reconciled = release_checks::read_run(&chat.home(), RUN_MINT)
        .unwrap()
        .unwrap();
    assert_eq!(reconciled.state, release_checks::RunState::Interrupted);
}

#[test]
fn check_id_pins_exact_active_run_and_all_mode_tracks_progress_and_survives_restart() {
    seeddesk_test_seal::seal_test!();
    let mut chat = ReleaseCheckChat::open();
    let mut sup_all = LiveSupervisor::spawn("all-tests");
    let mut sup_mint = LiveSupervisor::spawn("fresh-install-mint");

    let dir_all = chat.write_run(RunFixture {
        run_id: RUN_ALL_A,
        check: "all-tests",
        name: "All tests",
        state: "running",
        supervisor_pid: Some(sup_all.pid()),
        detail: None,
        attempts: serde_json::json!([]),
    });
    let dir_mint = chat.write_run(RunFixture {
        run_id: RUN_MINT,
        check: "fresh-install-mint",
        name: "Fresh install: Linux Mint",
        state: "running",
        supervisor_pid: Some(sup_mint.pid()),
        detail: None,
        attempts: serde_json::json!([]),
    });
    seeddesk_atomic_file::write(dir_mint.join(release_checks::SUPERVISOR_LOG), "supervisor")
        .unwrap();

    chat.ask(serde_json::json!({"runs": ["all-tests", RUN_MINT]}));
    let answer = chat.answer().to_string();
    assert!(
        answer.contains("Parked until all 2 Release Gate runs finish")
            && answer.contains(RUN_ALL_A)
            && answer.contains(RUN_MINT),
        "{answer}"
    );
    chat.await_parked_status(
        "Waiting for 2 Release Gate runs (All tests, Fresh install: Linux Mint) · 0 of 2 finished",
    );
    let saved = chat.wait().unwrap();
    assert_eq!(saved.runs.len(), 2);
    assert_eq!(saved.runs[0].run_id, RUN_ALL_A);
    assert_eq!(saved.runs[1].run_id, RUN_MINT);
    let wait_id = saved.id.clone();

    // A later unrelated finished run of `all-tests` must NOT satisfy the pinned RUN_ALL_A.
    chat.write_run(RunFixture {
        run_id: RUN_ALL_LATER,
        check: "all-tests",
        name: "All tests",
        state: "passed",
        supervisor_pid: None,
        detail: None,
        attempts: serde_json::json!([]),
    });

    // Finish RUN_MINT as failed: under wake_on="all", the chat stays parked and
    // updates its UI status to 1 of 2 finished.
    chat.write_run(RunFixture {
        run_id: RUN_MINT,
        check: "fresh-install-mint",
        name: "Fresh install: Linux Mint",
        state: "failed",
        supervisor_pid: Some(sup_mint.pid()),
        detail: Some("fresh install failed in step 2"),
        attempts: serde_json::json!([{
            "number": 1,
            "state": "failed",
            "steps": [{
                "command": ["make", "fresh-install-test"],
                "exit_code": 1,
                "log": "run-1-step-1.log",
                "artifacts": "run-1-step-1-artifacts",
                "failures": ["fresh install mint failed: missing footprint"]
            }]
        }]),
    });
    sup_mint.kill_and_reap();
    chat.await_parked_status(
        "Waiting for 2 Release Gate runs (All tests, Fresh install: Linux Mint) · 1 of 2 finished",
    );
    assert_eq!(chat.resumed(), 0);

    chat = chat.restart("release-check-park-after");
    chat.await_parked_status(
        "Waiting for 2 Release Gate runs (All tests, Fresh install: Linux Mint) · 1 of 2 finished",
    );
    assert_eq!(chat.wait().unwrap().id, wait_id);
    assert_eq!(chat.resumed(), 0);

    chat.write_run(RunFixture {
        run_id: RUN_ALL_A,
        check: "all-tests",
        name: "All tests",
        state: "passed",
        supervisor_pid: Some(sup_all.pid()),
        detail: None,
        attempts: serde_json::json!([{
            "number": 1,
            "state": "passed",
            "steps": [{
                "command": ["make", "test-all-profile"],
                "exit_code": 0,
                "log": "run-1-step-1.log",
                "artifacts": null,
                "failures": []
            }]
        }]),
    });
    sup_all.kill_and_reap();
    let wake = chat.await_resumed(1);
    for expected in [
        "All watched Release Gate runs have finished.",
        RUN_ALL_A,
        RUN_MINT,
        "All tests (all-tests)",
        "Fresh install: Linux Mint (fresh-install-mint)",
        COMMIT,
        "state: passed",
        "state: failed",
        "fresh install failed in step 2",
        "fresh install mint failed: missing footprint",
        &dir_all.display().to_string(),
        &dir_all.join("run.json").display().to_string(),
        &dir_all.join("run-1-step-1.log").display().to_string(),
        &dir_mint.display().to_string(),
        &dir_mint.join("run.json").display().to_string(),
        &dir_mint.join("supervisor.log").display().to_string(),
        &dir_mint.join("run-1-step-1.log").display().to_string(),
        &dir_mint
            .join("run-1-step-1-artifacts")
            .display()
            .to_string(),
    ] {
        assert!(wake.contains(expected), "missing {expected:?} in:\n{wake}");
    }

    // Another restart never wakes a second time.
    chat = chat.restart("release-check-park-final");
    chat.await_idle();
    assert_eq!(chat.resumed(), 1);
}

#[test]
fn wake_on_any_wakes_immediately_when_a_supervisor_dies_abruptly() {
    seeddesk_test_seal::seal_test!();
    let mut chat = ReleaseCheckChat::open();
    let mut sup_all = LiveSupervisor::spawn("all-tests");
    let _sup_mint = LiveSupervisor::spawn("fresh-install-mint");

    chat.write_run(RunFixture {
        run_id: RUN_ALL_A,
        check: "all-tests",
        name: "All tests",
        state: "running",
        supervisor_pid: Some(sup_all.pid()),
        detail: None,
        attempts: serde_json::json!([]),
    });
    chat.write_run(RunFixture {
        run_id: RUN_MINT,
        check: "fresh-install-mint",
        name: "Fresh install: Linux Mint",
        state: "running",
        supervisor_pid: Some(_sup_mint.pid()),
        detail: None,
        attempts: serde_json::json!([]),
    });

    chat.ask(serde_json::json!({"runs": [RUN_ALL_A, RUN_MINT], "wake_on": "any"}));
    let answer = chat.answer().to_string();
    assert!(
        answer.contains("Parked until the first of 2 Release Gate runs finishes"),
        "{answer}"
    );
    chat.await_parked_status(
        "Waiting for the first of 2 Release Gate runs (All tests, Fresh install: Linux Mint)",
    );

    // Kill RUN_ALL_A's supervisor WITHOUT touching run.json: pidfd wakes the host
    // immediately, reconciles RUN_ALL_A to `interrupted`, and wakes the chat.
    sup_all.kill_and_reap();
    let wake = chat.await_resumed(1);
    assert!(
        wake.contains(&format!(
            "A watched Release Gate run finished ({RUN_ALL_A})."
        )),
        "{wake}"
    );
    assert!(wake.contains("state: interrupted"), "{wake}");
    assert!(wake.contains("supervisor ended"), "{wake}");
    assert!(wake.contains("state: running"), "{wake}");
    let reconciled = release_checks::read_run(&chat.home(), RUN_ALL_A)
        .unwrap()
        .unwrap();
    assert_eq!(reconciled.state, release_checks::RunState::Interrupted);
}

#[test]
fn release_check_wait_ends_early_on_person_input() {
    seeddesk_test_seal::seal_test!();
    let mut chat = ReleaseCheckChat::open();
    let _sup_all = LiveSupervisor::spawn("all-tests");
    chat.write_run(RunFixture {
        run_id: RUN_ALL_A,
        check: "all-tests",
        name: "All tests",
        state: "running",
        supervisor_pid: Some(_sup_all.pid()),
        detail: None,
        attempts: serde_json::json!([]),
    });

    chat.ask(serde_json::json!({"runs": [RUN_ALL_A]}));
    let answer = chat.answer().to_string();
    assert!(answer.contains("Parked until Release Gate run"), "{answer}");
    chat.await_parked_status("Waiting for Release Gate: All tests");

    chat.say("Check what happened so far instead");
    let wake = chat.await_resumed(1);
    assert!(
        wake.contains("The person sent new input, which ended the wait early."),
        "{wake}"
    );
    assert!(wake.contains(RUN_ALL_A), "{wake}");
    assert!(wake.contains("state: running"), "{wake}");
    assert!(
        wake.contains("Check what happened so far instead"),
        "{wake}"
    );
}
