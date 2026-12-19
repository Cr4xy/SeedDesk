use super::super::ChatHostRuntime;
use crate::flake_declaration::{
    declaration_line, recorded_reply, FLAKE_CLAIM_ITEM_PREFIX, MAX_PENDING_DECLARATIONS,
};
use crate::vm_bridge::{VmPortalOutcome, VmPortalReply};
use crate::{bounded_chat_control_text, diagnostic_line, MAX_CHAT_CONTROL_RECEIPT_TEXT_BYTES};
use anyhow::{ensure, Context, Result};
use serde_json::json;

impl ChatHostRuntime {
    /// Poll after provider output so preceding agent text precedes the declaration in the
    /// transcript.
    pub(in crate::host::runtime) fn poll_flake_declarations(&mut self) {
        let Some(declarations) = self
            .host
            .session
            .build_broker
            .vm_gateway()
            .flake_declarations
            .clone()
        else {
            return;
        };
        for _ in 0..MAX_PENDING_DECLARATIONS {
            let Some(request) = declarations.take() else {
                break;
            };
            let reply = match self.record_flake_declaration(&request.test) {
                Ok(at_unix_ms) => recorded_reply(&request.test, at_unix_ms),
                Err(error) => VmPortalReply::new(
                    VmPortalOutcome::Refused,
                    bounded_chat_control_text(
                        &format!("Mutator did not record the declaration: {error:#}"),
                        MAX_CHAT_CONTROL_RECEIPT_TEXT_BYTES,
                    ),
                    json!({"tool": "declare_flaky_test", "test": request.test}),
                ),
            };
            let _ = request.reply.try_send(reply);
        }
    }

    /// Emit as an independent delta record (compat with older survey copies) with its own identity
    /// so repeat declarations aren't merged.
    fn record_flake_declaration(&mut self, test: &str) -> Result<Option<u64>> {
        if let Some(reason) = crate::coordination::quarantine_refusal(
            &self.host.session.ownership.store,
            &self.host.session.workspace.identity,
        ) {
            anyhow::bail!(reason);
        }
        ensure!(
            !self.transcript_durability_frozen,
            "this chat's transcript is waiting to recover"
        );
        ensure!(
            self.requesting_turn_is_running(),
            "the turn that declared it is no longer running"
        );
        let runner_model = self
            .host
            .session
            .runner
            .as_ref()
            .map(|runner| runner.identity.model)
            .context("the turn that declared it is no longer running")?;
        if self.core.agent.is_mixed() {
            ensure!(
                self.core.voice == Some(runner_model),
                "the model declaring it no longer holds this chat's turn"
            );
        }
        let item = format!("{FLAKE_CLAIM_ITEM_PREFIX}{}", uuid::Uuid::new_v4().simple());
        ensure!(
            self.core
                .append_assistant_delta(&item, &declaration_line(test)),
            "the declaration could not be recorded durably"
        );
        self.revision = self.revision.wrapping_add(1).max(1);
        let _ = diagnostic_line(format!(
            "mutator_flake_declared chat={} model={}\n",
            self.host.session.workspace.identity,
            runner_model.context_key()
        ));
        Ok(self
            .core
            .messages
            .iter()
            .rev()
            .find(|message| {
                message
                    .item_id
                    .as_deref()
                    .is_some_and(|recorded| recorded.ends_with(&item))
            })
            .and_then(|message| message.at_unix_ms))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::runtime::test_support::*;
    use crate::tests_prelude::*;
    use crate::vm_bridge::VmToolRequest;
    use crate::*;
    use std::{path::Path, process::Command, sync::Arc, time::Duration};

    #[track_caller]
    fn chat_with_a_running_turn(chat_id: u64) -> HostTestRig {
        let mut rig = HostTestRig::single_socket(chat_id, "i-46-09abcdef.sock");
        rig.install_claude_runner(9);
        rig.runtime.core.status = ChatStatus::Streaming;
        rig
    }

    fn records(path: &Path) -> Vec<serde_json::Value> {
        std::fs::read_to_string(path)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    fn claim_records(path: &Path) -> Vec<serde_json::Value> {
        records(path)
            .into_iter()
            .filter(|record| {
                record["item"]
                    .as_str()
                    .is_some_and(|item| item.starts_with(FLAKE_CLAIM_ITEM_PREFIX))
            })
            .collect()
    }

    /// Guards the flake-survey path: declarations written in reasoning before a tool call get
    /// paraphrased and missed, so this verifies answer-text declarations via the tool call are
    /// dated and found.
    #[test]
    fn a_flake_declared_on_the_tool_mid_turn_is_dated_answer_text_the_survey_finds() {
        let mut rig = chat_with_a_running_turn(1890);
        let log = rig.store.log_path(&rig.identity);
        assert!(rig.runtime.core.append_assistant_delta(
            "msg_A#1",
            "Run 4 hung on the cursor test, and another chat met the same hang."
        ));

        let gateway = Arc::clone(rig.runtime.host.session.build_broker.vm_gateway());
        let before = now_unix_ms();
        let call = std::thread::spawn(move || {
            gateway.answer(&VmToolRequest::DeclareFlakyTest {
                test: "x11_cursor::a_named_cursor".to_owned(),
            })
        });
        let deadline = seeddesk_test_seal::hang_guard::now() + test_budget(Duration::from_secs(20));
        step_until_assert(
            &mut rig.runtime,
            deadline,
            |runtime| runtime.poll_flake_declarations(),
            |_| call.is_finished(),
            "the host never answered the declaration",
        );
        let reply = call.join().unwrap();
        let after = now_unix_ms();
        assert_eq!(reply.outcome, VmPortalOutcome::Ok, "{}", reply.summary);
        assert_eq!(
            reply.data["line"],
            "I hit a flaky test: x11_cursor::a_named_cursor"
        );
        assert!(
            reply.summary.contains("scripts/flake_claims.py"),
            "{}",
            reply.summary
        );
        let at = reply.data["at_unix_ms"].as_u64().expect("the line's date");
        assert!(
            (before..=after).contains(&at),
            "{before} <= {at} <= {after}"
        );

        let written = records(&log);
        let claims = claim_records(&log);
        assert_eq!(claims.len(), 1, "{claims:?}");
        assert_eq!(
            claims[0]["kind"], "delta",
            "the record kind every copy of the survey reads"
        );
        assert_eq!(
            claims[0]["text"],
            "I hit a flaky test: x11_cursor::a_named_cursor"
        );
        assert_eq!(claims[0]["at_unix_ms"].as_u64(), Some(at));
        let position = |item: &str| {
            written
                .iter()
                .position(|record| record["item"].as_str() == Some(item))
                .unwrap()
        };
        assert!(
            position("msg_A#1") < position(claims[0]["item"].as_str().unwrap()),
            "the declaration stands after the text written before it"
        );
        let restored = open_chat_log(&log).unwrap().unwrap();
        let declaration = restored.messages.last().unwrap();
        assert_eq!(declaration.speaker, Speaker::Agent);
        assert_eq!(
            declaration.text,
            "I hit a flaky test: x11_cursor::a_named_cursor"
        );

        let survey = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/flake_claims.py");
        let output = Command::new("/usr/bin/python3")
            .arg("-B")
            .arg(survey)
            .arg("x11_cursor::a_named_cursor")
            .arg("--logs")
            .arg(log.parent().unwrap())
            .arg("--chat")
            .arg(&rig.identity)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success(),
            "{stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let line = stdout
            .lines()
            .find(|line| line.starts_with("* "))
            .unwrap_or_else(|| panic!("the survey marked no declaration: {stdout}"));
        assert!(
            line.ends_with(&format!(
                "{} (this chat) x11_cursor::a_named_cursor",
                rig.identity
            )),
            "{line}"
        );
        assert!(
            !line.contains("(no time)"),
            "the claim lost its date: {line}"
        );
        assert!(stdout.contains("the repair is yours"), "{stdout}");
    }

    #[test]
    fn a_declaration_after_the_turn_ended_is_refused_and_records_nothing() {
        let mut rig = chat_with_a_running_turn(1891);
        let log = rig.store.log_path(&rig.identity);
        rig.runtime
            .host
            .session
            .runner
            .as_mut()
            .unwrap()
            .stream_ended = true;
        let declarations = rig
            .runtime
            .host
            .session
            .build_broker
            .vm_gateway()
            .flake_declarations
            .clone()
            .unwrap();
        let answer = declarations.submit("vm-sshfs").unwrap();
        rig.runtime.poll_flake_declarations();
        let reply = answer.try_recv().unwrap();
        assert_eq!(reply.outcome, VmPortalOutcome::Refused);
        assert!(
            reply.summary.contains("no longer running"),
            "{}",
            reply.summary
        );
        assert!(claim_records(&log).is_empty());
        assert!(declarations.take().is_none());
    }

    #[test]
    fn the_portal_refuses_a_name_that_is_not_one_normalized_line() {
        let gateway = vm_controller::VmGateway::new();
        for test in ["", "two\nlines", "  padded  ", "`quoted`"] {
            let reply = gateway.answer(&VmToolRequest::DeclareFlakyTest {
                test: test.to_owned(),
            });
            assert_eq!(reply.outcome, VmPortalOutcome::Refused, "{test:?}");
        }
        let reply = gateway.answer(&VmToolRequest::DeclareFlakyTest {
            test: "vm-sshfs".to_owned(),
        });
        assert_eq!(
            reply.outcome,
            VmPortalOutcome::Unavailable,
            "a gateway without a host to record it says so: {}",
            reply.summary
        );
    }
}
