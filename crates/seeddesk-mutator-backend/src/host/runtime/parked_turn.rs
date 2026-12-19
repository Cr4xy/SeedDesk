//! Parks answer immediately once saved and reap the provider only after the turn ends. Reaping
//! inside the call prevented agents from writing a closing reply after the tool result, causing
//! answers to be lost in paraphrased reasoning.

use super::ChatHostRuntime;
use crate::{
    command_guard::{clear_parked_turn_files, GEMINI_PARK_YIELDED_FILE, PARK_ARM_FILE},
    diagnostic_line, ChatStatus,
};
use seeddesk_workflow::credential_mirror::read_regular;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// A wait id is 32 characters.
const MAX_YIELD_MARKER_BYTES: u64 = 64;

/// The wait Gemini's `Stop` hook named as finished. The hook runs in the
/// chat's sandbox, so only a small plain file counts as its marker.
fn yielded_wait(directory: &Path) -> Option<String> {
    let marker = directory.join(GEMINI_PARK_YIELDED_FILE);
    let bytes = read_regular(&marker, MAX_YIELD_MARKER_BYTES).ok()??;
    Some(std::str::from_utf8(&bytes).ok()?.trim().to_owned())
}

/// Grace limit (10m) before force-reaping a parked turn's provider: allows a closing reply while
/// catching hung turns/providers, draining written output and keeping the saved wait.
const PARKED_TURN_LIMIT: Duration = Duration::from_secs(10 * 60);

pub const PARKED_TURN: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("mutator.parked_turn_finish");

pub(super) fn finish_deadline() -> Instant {
    PARKED_TURN.deadline(PARKED_TURN_LIMIT)
}

pub const FINISH_THE_TURN: &str = "Now write what the person should read as your answer, then end your turn. Mutator reaps this provider, its tool watchers and its background tasks once the turn is over, and only then shows the person that you parked; call no other tool and start no other work before then.";

pub const ALREADY_PARKED: &str =
    "This turn has already parked. Write your answer and end your turn.";

/// How many background subagents a park refusal names by their
/// descriptions; the count beside them is always complete.
const NAMED_BACKGROUND_SUBAGENTS: usize = 3;

pub const PARKED_TURN_BUILD_REFUSAL: &str = "This turn has already parked. Write your answer and end your turn; do not start another gate, Flake Gate or diagnostic before Mutator resumes you.";

impl ChatHostRuntime {
    /// How many agents of this chat still work in the background: the
    /// provider's background subagents and Codex collaboration threads.
    pub(super) fn working_subagents(&self) -> usize {
        self.core.background_subagents() + self.core.live_subordinate_agents
    }

    /// Refuses parking while subagents run because reaping kills them unresumably and the armed
    /// guard blocks their tools. Background shells and monitors do not refuse parking as they are
    /// often what the broker waits on.
    pub(super) fn background_subagents_refuse_parking(&self) -> Option<String> {
        let working = self.working_subagents();
        if working == 0 {
            return None;
        }
        let named: Vec<String> = self
            .core
            .background_task_details
            .iter()
            .filter(|task| task.is_subagent() && !task.description.trim().is_empty())
            .take(NAMED_BACKGROUND_SUBAGENTS)
            .map(|task| format!("“{}”", task.description.trim()))
            .collect();
        let named = if named.is_empty() {
            String::new()
        } else {
            format!(", among them {}", named.join(", "))
        };
        let (count, are) = if working == 1 {
            ("1 background subagent".to_owned(), "is")
        } else {
            (format!("{working} background subagents"), "are")
        };
        Some(format!(
            "{count} of this chat {are} still working{named}. A park ends this turn's provider and every background task with it once the turn is over, so they would stop mid-task. Wait for them to finish, or stop them, then park."
        ))
    }

    /// Returns whether the parked turn's provider can be reaped (at rest with no pending events, or
    /// past finish_by). Background tasks do not keep the turn alive, and the armed tool guard
    /// prevents starting new subagents.
    pub(super) fn parked_turn_is_over(&self, finish_by: Option<Instant>) -> bool {
        let at_rest = self.host.session.runner.as_ref().is_none_or(|runner| {
            runner.stream_ended
                || runner.termination_started()
                || (runner.pending_event.is_none()
                    && matches!(self.core.status, ChatStatus::Ready | ChatStatus::Failed(_)))
        });
        at_rest || finish_by.is_some_and(|by| PARKED_TURN.expired(by))
    }

    /// Host directory mirrored into Claude/Gemini isolated state for PreToolUse park-arm and Gemini
    /// Stop-hook yield files; returns None for Quarantine providers, which cannot park.
    pub(super) fn parked_turn_arm_directory(&self) -> Option<&std::path::Path> {
        self.host
            .session
            .runner
            .as_ref()
            .and_then(|runner| runner.client.park_arm_directory())
    }

    /// Arms parked-turn guards before replying: blocks broker builds and VmGateway MCP tools
    /// (covering hookless Codex) and writes PARK_ARM_FILE so Claude/Gemini PreToolUse refuse tools
    /// and Gemini's Stop hook can yield if background tasks hold agy acp's session/prompt open.
    pub(super) fn arm_parked_turn(&self, wait_id: &str) {
        self.host
            .session
            .build_broker
            .set_parked_turn_finishing(true);
        let Some(directory) = self.parked_turn_arm_directory() else {
            return;
        };
        let _ = std::fs::remove_file(directory.join(GEMINI_PARK_YIELDED_FILE));
        if let Err(error) =
            seeddesk_atomic_file::write(directory.join(PARK_ARM_FILE), wait_id.as_bytes())
        {
            let _ = diagnostic_line(format!(
                "mutator_park_arm_failed chat={} wait={wait_id} reason={}\n",
                self.host.session.workspace.identity,
                serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
            ));
        }
    }

    pub(super) fn clear_parked_turn(&self) {
        self.host
            .session
            .build_broker
            .set_parked_turn_finishing(false);
        if let Some(directory) = self.parked_turn_arm_directory() {
            clear_parked_turn_files(directory);
        }
    }

    fn unreaped_parked_wait_id(&self) -> Option<&str> {
        self.suspension
            .gate()
            .filter(|wait| !wait.reaped && wait.finish_by.is_some())
            .map(|wait| wait.durable.id.as_str())
            .or_else(|| {
                self.suspension
                    .landing()
                    .filter(|wait| !wait.reaped && wait.finish_by.is_some())
                    .map(|wait| wait.durable.id.as_str())
            })
            .or_else(|| {
                self.suspension
                    .restart()
                    .filter(|wait| !wait.reaped && wait.finish_by.is_some())
                    .map(|wait| wait.durable.id.as_str())
            })
            .or_else(|| {
                self.suspension
                    .release_check()
                    .filter(|wait| !wait.reaped && wait.finish_by.is_some())
                    .map(|wait| wait.durable.id.as_str())
            })
    }

    /// Filesystem path watched via `inotify` while an un-reaped parked Gemini
    /// turn is finishing its closing answer.
    pub(in crate::host::runtime) fn parked_turn_yield_paths(&self) -> Vec<PathBuf> {
        let Some(_) = self.unreaped_parked_wait_id() else {
            return Vec::new();
        };
        self.host
            .session
            .runner
            .as_ref()
            .and_then(|runner| runner.client.gemini_park_yield_directory())
            .map(|directory| vec![directory.join(GEMINI_PARK_YIELDED_FILE)])
            .unwrap_or_default()
    }

    pub(in crate::host::runtime) fn has_pending_parked_turn_yield(&self) -> bool {
        let Some(wait_id) = self.unreaped_parked_wait_id() else {
            return false;
        };
        let Some(directory) = self
            .host
            .session
            .runner
            .as_ref()
            .and_then(|runner| runner.client.gemini_park_yield_directory())
        else {
            return false;
        };
        yielded_wait(directory).is_some_and(|id| id == wait_id)
    }

    /// If Gemini's `Stop` hook reported that this parked turn finished its
    /// closing reply while background tasks kept `session/prompt` open, send
    /// `session/cancel` once so `agy acp` finishes the prompt cleanly right away.
    pub(super) fn poll_parked_turn_yield(&mut self, wait_id: &str) {
        let Some(runner) = self.host.session.runner.as_mut() else {
            return;
        };
        let Some(directory) = runner
            .client
            .gemini_park_yield_directory()
            .map(PathBuf::from)
        else {
            return;
        };
        if yielded_wait(&directory).as_deref() != Some(wait_id) {
            return;
        }
        // Consume the yield marker but keep `PARK_ARM_FILE` armed until the
        // turn is actually reaped so `PreToolUse` refuses every tool call
        // right up to reaping.
        let _ = std::fs::remove_file(directory.join(GEMINI_PARK_YIELDED_FILE));
        if runner.client.cancel_parked_gemini_yield() {
            let _ = diagnostic_line(format!(
                "mutator_gemini_parked_turn_cancelled chat={} wait={wait_id}\n",
                self.host.session.workspace.identity
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gate::parking::DurableGateWait;
    use crate::host::runtime::gate_wait::GateWait;
    use crate::host::runtime::provider::AgentRunner;
    use crate::host::runtime::test_support::{
        reap_portal_requester, test_agent_runner, test_claude_runner_with, test_durable_gate_wait,
        HostTestRig,
    };
    use crate::tests_prelude::*;
    use crate::{AgentClient, AgentEvent, AgentIdentity, AgentModel, GeminiClient};
    use serde_json::{json, Value};

    #[track_caller]
    fn gemini_park_fixture(
        chat_id: u64,
        socket: &str,
        session_id: &str,
        prompt: &str,
    ) -> (HostTestRig, std::path::PathBuf, u64) {
        let mut rig = HostTestRig::single_socket(chat_id, socket);
        let gemini_dir = rig.temporary.path().join("gemini-state");
        std::fs::create_dir_all(&gemini_dir).unwrap();
        let gemini = GeminiClient::for_park_yield_test(
            rig.runtime.host.session.workspace.directory.clone(),
            session_id,
            gemini_dir.clone(),
        );
        let mut client = AgentClient::Gemini(gemini);
        client.submit(prompt, 1).unwrap();
        let prompt_id = next_echoed_json(&client)["id"].as_u64().unwrap();
        rig.runtime.core.status = ChatStatus::Streaming;
        let identity =
            AgentIdentity::of_mixed_member(AgentModel::GeminiNeon, &rig.identity).unwrap();
        rig.runtime.host.session.runner = Some(AgentRunner {
            turn_epoch: 1,
            ..test_agent_runner(identity, client)
        });
        (rig, gemini_dir, prompt_id)
    }

    #[track_caller]
    fn next_echoed_json(client: &AgentClient) -> Value {
        let timeout = crate::tests_prelude::test_budget(Duration::from_secs(5));
        loop {
            match client
                .events()
                .recv_timeout(timeout)
                .expect("expected echoed JSON-RPC frame")
            {
                AgentEvent::Message { bytes, .. } => {
                    return serde_json::from_slice(&bytes).expect("valid JSON-RPC frame");
                }
                AgentEvent::InputWritten { .. } => continue,
                AgentEvent::TransportProblem { detail, .. } | AgentEvent::Failed(detail) => {
                    panic!("unexpected loopback failure: {detail}");
                }
                AgentEvent::Ended => panic!("unexpected EOF from loopback"),
            }
        }
    }

    #[test]
    fn gemini_stop_hook_yield_cancels_parked_prompt_and_ends_parked_turn_immediately() {
        let (mut rig, gemini_dir, prompt_id) =
            gemini_park_fixture(2651, "i-2651.sock", "gem-park-1", "Run gate and park");
        let runtime = &mut rig.runtime;

        let wait_id = "fedcba9876543210fedcba9876543210".to_owned();
        let durable = DurableGateWait {
            id: wait_id.clone(),
            revision_oid: "a".repeat(40),
            model: AgentModel::GeminiNeon,
            ..test_durable_gate_wait("0123456789abcdef0123456789abcdef")
        };
        let mut wait = GateWait::recovered(durable);
        wait.reaped = false;
        wait.finish_by = Some(finish_deadline());
        runtime.suspension.set_gate(Some(wait)).unwrap();

        runtime.arm_parked_turn(&wait_id);
        assert_eq!(
            runtime.parked_turn_yield_paths(),
            vec![gemini_dir.join(GEMINI_PARK_YIELDED_FILE)]
        );
        assert!(!runtime.has_pending_parked_turn_yield());
        assert!(!runtime.parked_turn_is_over(runtime.suspension.gate().unwrap().finish_by));

        // Simulate `agy`'s `Stop` hook firing once Gemini wrote its closing reply
        // while its background `make check` task still keeps `session/prompt` open.
        let stop_payload = json!({
            "hookEventName": "Stop",
            "terminationReason": "NO_TOOL_CALL",
            "fullyIdle": false,
            "continuationActive": false
        })
        .to_string();
        let decision = crate::command_guard::run_gemini_hook_with_policy_and_dir(
            stop_payload.as_bytes(),
            false,
            Some(&gemini_dir),
        );
        assert_eq!(decision["decision"], "allow");
        assert!(runtime.has_pending_parked_turn_yield());

        runtime.poll_parked_turn_yield(&wait_id);
        assert!(!runtime.has_pending_parked_turn_yield());
        let cancel = next_echoed_json(&runtime.host.session.runner.as_ref().unwrap().client);
        assert_eq!(cancel["method"], "session/cancel");
        assert_eq!(cancel["params"]["sessionId"], "gem-park-1");

        // `agy acp` answers `session/prompt` with `stopReason: "cancelled"`.
        let chat_id = runtime.host.session.id;
        let runner = runtime.host.session.runner.as_mut().unwrap();
        runner
            .client
            .handle_message(
                json!({
                    "jsonrpc": "2.0",
                    "id": prompt_id,
                    "result": {"stopReason": "cancelled"}
                }),
                &mut runtime.core,
                chat_id,
                runner.turn_epoch,
            )
            .unwrap();
        assert_eq!(runtime.core.status, ChatStatus::Ready);
        assert_eq!(runtime.core.completed_turns, 1);
        assert!(runtime.parked_turn_is_over(runtime.suspension.gate().unwrap().finish_by));
    }

    #[test]
    fn gemini_park_yield_marker_must_be_a_small_regular_file() {
        let (mut rig, gemini_dir, _) =
            gemini_park_fixture(2656, "i-2656.sock", "gem-park-3", "Run gate and park");
        let runtime = &mut rig.runtime;

        let wait_id = "fedcba9876543210fedcba9876543210".to_owned();
        let durable = DurableGateWait {
            id: wait_id.clone(),
            revision_oid: "b".repeat(40),
            model: AgentModel::GeminiNeon,
            ..test_durable_gate_wait("0123456789abcdef0123456789abcdef")
        };
        let mut wait = GateWait::recovered(durable);
        wait.reaped = false;
        wait.finish_by = Some(finish_deadline());
        runtime.suspension.set_gate(Some(wait)).unwrap();
        runtime.arm_parked_turn(&wait_id);

        let marker = gemini_dir.join(GEMINI_PARK_YIELDED_FILE);

        let target = rig.temporary.path().join("outside-yield");
        seeddesk_atomic_file::write(&target, wait_id.as_bytes()).unwrap();
        std::os::unix::fs::symlink(&target, &marker).unwrap();
        assert!(!runtime.has_pending_parked_turn_yield());
        runtime.poll_parked_turn_yield(&wait_id);
        assert!(
            std::fs::symlink_metadata(&marker).is_ok(),
            "poll must not accept or remove a linked yield marker"
        );
        std::fs::remove_file(&marker).unwrap();

        let padded = format!("{wait_id}{}", " ".repeat(40));
        assert!(padded.len() as u64 > MAX_YIELD_MARKER_BYTES);
        seeddesk_atomic_file::write(&marker, padded.as_bytes()).unwrap();
        assert!(!runtime.has_pending_parked_turn_yield());
        runtime.poll_parked_turn_yield(&wait_id);
        assert!(
            marker.is_file(),
            "poll must not accept or remove an oversized yield marker"
        );
        std::fs::remove_file(&marker).unwrap();

        // 3. Named pipe is refused without blocking and left untouched.
        let fifo = std::ffi::CString::new(marker.as_os_str().as_encoded_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        assert!(!runtime.has_pending_parked_turn_yield());
        runtime.poll_parked_turn_yield(&wait_id);
        assert!(
            std::fs::symlink_metadata(&marker).is_ok(),
            "poll must not accept or remove a FIFO yield marker"
        );
        std::fs::remove_file(&marker).unwrap();

        seeddesk_atomic_file::write(&marker, wait_id.as_bytes()).unwrap();
        assert!(runtime.has_pending_parked_turn_yield());
        runtime.poll_parked_turn_yield(&wait_id);
        assert!(!marker.exists());
        let cancel = next_echoed_json(&runtime.host.session.runner.as_ref().unwrap().client);
        assert_eq!(cancel["method"], "session/cancel");
        assert_eq!(cancel["params"]["sessionId"], "gem-park-3");
    }

    #[test]
    fn accepted_park_arms_and_clears_claude_and_gemini_pre_tool_use_refusals() {
        let mut claude_rig = HostTestRig::single_socket(2652, "i-2652.sock");
        let claude_dir = claude_rig.temporary.path().join("claude-state");
        std::fs::create_dir_all(&claude_dir).unwrap();
        let agent_identity =
            AgentIdentity::of_chat(claude_rig.runtime.core.agent, &claude_rig.identity)
                .unwrap()
                .unwrap();
        let mut process = crate::agents::AgentProcess::start(
            std::process::Command::new("/bin/cat"),
            crate::Backend::Claude,
        )
        .unwrap();
        process.provider_state = Some(crate::agents::ProviderState::for_test_root(
            claude_dir.clone(),
        ));
        claude_rig.runtime.core.status = ChatStatus::Streaming;
        claude_rig.runtime.host.session.runner =
            Some(test_claude_runner_with(agent_identity, process, 1));
        let claude_rt = &mut claude_rig.runtime;

        let wait_id = "0123456789abcdef0123456789abcdef";
        let read_call =
            json!({"tool_name": "Read", "tool_input": {"file_path": "/tmp/x"}}).to_string();
        let bash_call =
            json!({"tool_name": "Bash", "tool_input": {"command": "make check"}}).to_string();
        assert_eq!(
            crate::command_guard::run_with_quarantine_and_dir(
                read_call.as_bytes(),
                false,
                Some(&claude_dir),
            ),
            (0, None)
        );
        claude_rt.arm_parked_turn(wait_id);
        assert!(claude_dir.join(PARK_ARM_FILE).is_file());
        for payload in [&read_call, &bash_call] {
            assert_eq!(
                crate::command_guard::run_with_quarantine_and_dir(
                    payload.as_bytes(),
                    false,
                    Some(&claude_dir),
                ),
                (2, Some(crate::command_guard::PARKED_TURN_TOOL_REFUSAL)),
                "{payload}"
            );
        }
        reap_portal_requester(claude_rt);
        claude_rt.clear_parked_turn();
        assert!(!claude_dir.join(PARK_ARM_FILE).exists());
        assert_eq!(
            crate::command_guard::run_with_quarantine_and_dir(
                bash_call.as_bytes(),
                false,
                Some(&claude_dir),
            ),
            (0, None)
        );

        // 2. Gemini: arming refuses every tool call while still letting the
        // `Stop` hook yield; `poll_parked_turn_yield` keeps `PreToolUse` armed
        // until the provider is actually reaped.
        let (mut gemini_rig, gemini_dir, _) =
            gemini_park_fixture(2653, "i-2653.sock", "gem-park-2", "Park on gate");
        let gemini_rt = &mut gemini_rig.runtime;

        gemini_rt.arm_parked_turn(wait_id);
        let run_cmd = json!({
            "toolCall": {"name": "run_command", "args": {"CommandLine": "make check"}}
        })
        .to_string();
        let mcp_inspect = json!({
            "toolCall": {"name": "mcp_seeddesk_vm_inspect_gate", "args": {}}
        })
        .to_string();
        for payload in [&run_cmd, &mcp_inspect] {
            let decision = crate::command_guard::run_gemini_hook_with_policy_and_dir(
                payload.as_bytes(),
                false,
                Some(&gemini_dir),
            );
            assert_eq!(decision["decision"], "deny", "{payload}");
            assert_eq!(
                decision["reason"],
                crate::command_guard::PARKED_TURN_TOOL_REFUSAL
            );
        }
        let stop_busy = json!({
            "hookEventName": "Stop",
            "terminationReason": "NO_TOOL_CALL",
            "fullyIdle": false,
            "continuationActive": false
        })
        .to_string();
        assert_eq!(
            crate::command_guard::run_gemini_hook_with_policy_and_dir(
                stop_busy.as_bytes(),
                false,
                Some(&gemini_dir),
            )["decision"],
            "allow"
        );
        gemini_rt.poll_parked_turn_yield(wait_id);
        assert_eq!(
            crate::command_guard::run_gemini_hook_with_policy_and_dir(
                run_cmd.as_bytes(),
                false,
                Some(&gemini_dir),
            )["decision"],
            "deny",
            "PreToolUse must remain armed until the turn is reaped"
        );
        reap_portal_requester(gemini_rt);
        gemini_rt.clear_parked_turn();
        assert!(!gemini_dir.join(PARK_ARM_FILE).exists());
        assert_eq!(
            crate::command_guard::run_gemini_hook_with_policy_and_dir(
                run_cmd.as_bytes(),
                false,
                Some(&gemini_dir),
            )["decision"],
            "allow"
        );
    }

    #[test]
    fn quarantine_provider_stop_removes_no_park_marker_by_path() {
        let park_id = b"0123456789abcdef0123456789abcdef";
        for (model, chat_id, socket) in [
            (AgentModel::ClaudeOpus, 2654, "i-2654.sock"),
            (AgentModel::GeminiNeon, 2655, "i-2655.sock"),
        ] {
            let mut rig = HostTestRig::single_socket(chat_id, socket);
            let cell = rig.temporary.path().join("cell");
            let profile = rig.temporary.path().join("profile");
            std::fs::create_dir_all(&cell).unwrap();
            std::fs::create_dir_all(&profile).unwrap();
            let state =
                crate::agents::ProviderState::prepare_quarantine(model, &profile, &cell, None)
                    .unwrap();

            let key = model.context_key();
            let elsewhere = rig.temporary.path().join("elsewhere");
            std::fs::create_dir_all(elsewhere.join(key)).unwrap();
            for marker_name in [PARK_ARM_FILE, GEMINI_PARK_YIELDED_FILE] {
                seeddesk_atomic_file::write(elsewhere.join(key).join(marker_name), park_id)
                    .unwrap();
            }

            let provider_state_dir = cell.join(".provider-state");
            std::fs::rename(&provider_state_dir, cell.join(".provider-state.moved")).unwrap();
            std::os::unix::fs::symlink(&elsewhere, &provider_state_dir).unwrap();

            let runner_identity = AgentIdentity::of_mixed_member(model, &rig.identity).unwrap();
            let runner = match model {
                AgentModel::ClaudeOpus => {
                    let mut process = crate::agents::AgentProcess::start(
                        std::process::Command::new("/bin/cat"),
                        crate::Backend::Claude,
                    )
                    .unwrap();
                    process.provider_state = Some(state);
                    test_claude_runner_with(runner_identity, process, 1)
                }
                AgentModel::GeminiNeon => {
                    let mut gemini = GeminiClient::for_park_yield_test(
                        rig.runtime.host.session.workspace.directory.clone(),
                        "gem-quarantine-stop",
                        rig.temporary.path().join("unused-state"),
                    );
                    gemini.process.provider_state = Some(state);
                    AgentRunner {
                        turn_epoch: 1,
                        ..test_agent_runner(runner_identity, AgentClient::Gemini(gemini))
                    }
                }
                _ => unreachable!(),
            };
            rig.runtime.host.session.runner = Some(runner);

            assert_eq!(
                rig.runtime.parked_turn_arm_directory(),
                None,
                "{model:?} must have no park arm directory"
            );
            assert_eq!(
                rig.runtime
                    .host
                    .session
                    .runner
                    .as_ref()
                    .unwrap()
                    .client
                    .gemini_park_yield_directory(),
                None,
                "{model:?} must have no Gemini park yield directory"
            );

            rig.runtime.abandon_landing_wait().unwrap();
            rig.runtime.abandon_restart_wait().unwrap();
            rig.runtime.clear_parked_turn();

            for marker_name in [PARK_ARM_FILE, GEMINI_PARK_YIELDED_FILE] {
                assert_eq!(
                    std::fs::read(elsewhere.join(key).join(marker_name)).unwrap(),
                    park_id,
                    "{model:?} Stop must leave {marker_name} in the linked folder untouched"
                );
            }
        }
    }
}
