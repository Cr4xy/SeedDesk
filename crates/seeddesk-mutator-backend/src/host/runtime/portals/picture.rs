use super::super::ChatHostRuntime;
use crate::events::mpsc::TryRecvError;
use crate::{
    bounded_chat_control_text, diagnostic_line, now_unix_ms, PicturePortalDecision,
    PreparedAttachment, MAX_CHAT_CONTROL_RECEIPT_TEXT_BYTES, MAX_PICTURE_PORTAL_CONNECTIONS,
};
use anyhow::{ensure, Context, Result};

impl ChatHostRuntime {
    /// Fence image file before recording bubble so crashes never leave a bubble referencing an
    /// unpublished image.
    pub(in crate::host::runtime) fn poll_picture_portal(&mut self) {
        for _ in 0..MAX_PICTURE_PORTAL_CONNECTIONS {
            let request = match self.host.session.build_broker.try_recv_picture() {
                Ok(request) => request,
                Err(TryRecvError::Empty | TryRecvError::Disconnected) => break,
            };
            let decision = self.accept_agent_picture(&request.png).map_or_else(
                |error| {
                    PicturePortalDecision::Rejected(bounded_chat_control_text(
                        &format!("Mutator could not send the picture: {error:#}"),
                        MAX_CHAT_CONTROL_RECEIPT_TEXT_BYTES,
                    ))
                },
                |()| PicturePortalDecision::Sent,
            );
            let _ = request.reply.try_send(decision);
        }
    }

    fn accept_agent_picture(&mut self, png: &[u8]) -> Result<()> {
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
            "the backend turn that sent the picture is no longer active"
        );
        let runner_model = self
            .host
            .session
            .runner
            .as_ref()
            .map(|runner| runner.identity.model)
            .context("the backend turn that sent the picture is no longer active")?;
        if self.core.agent.is_mixed() {
            ensure!(
                self.core.voice == Some(runner_model),
                "the model sending the picture no longer holds this chat's turn"
            );
        }
        let identity = self.host.session.workspace.identity.clone();
        let directory = self
            .host
            .session
            .ownership
            .store
            .attachment_directory(&identity)?;
        let prepared = PreparedAttachment::stage_agent_picture(&directory, png, now_unix_ms())?;
        let path = prepared.publish_before_transcript()?;
        let item = format!("seeddesk-picture:{}", uuid::Uuid::new_v4().simple());
        ensure!(
            self.core
                .complete_assistant_item(&item, &path.display().to_string()),
            "the picture's transcript bubble could not be recorded durably"
        );
        self.revision = self.revision.wrapping_add(1).max(1);
        let _ = diagnostic_line(format!(
            "mutator_agent_picture_sent chat={identity} model={} bytes={}\n",
            runner_model.context_key(),
            png.len()
        ));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use crate::host::runtime::test_support::*;
    use crate::tests_prelude::*;
    use crate::*;
    use serde_json::{json, Value};

    /// Deliver a real framed provider notification through the child's pipes
    /// and the host's ordinary poll, without submitting a Mutator message.
    #[track_caller]
    fn emit(runtime: &mut ChatHostRuntime, notification: Value) {
        let AgentClient::Codex(client) = &mut runtime.host.session.runner.as_mut().unwrap().client
        else {
            panic!("the fixture is Codex");
        };
        let mut bytes = serde_json::to_vec(&notification).unwrap();
        bytes.push(b'\n');
        client.process.input.send(bytes, false).unwrap();
        let deadline = seeddesk_core::clock::behaviour() + TEST_LOADED_PROCESS_DEADLINE;
        loop {
            let mut budget = AgentPollBudget::for_ui_turn();
            if runtime
                .host
                .session
                .poll_agent(&mut runtime.core, &mut budget, false)
                .unwrap()
            {
                assert!(
                    !matches!(runtime.core.status, ChatStatus::Failed(_)),
                    "{:?}",
                    runtime.core.status
                );
                break;
            }
            assert!(
                seeddesk_core::clock::behaviour() < deadline,
                "the provider notification never arrived"
            );
            // The runtime announces none of what it waits for; step it again.
            std::thread::yield_now();
        }
    }

    #[test]
    fn a_provider_started_turn_can_send_a_durable_picture_and_ends_its_authority() {
        let mut rig =
            HostTestRig::single_for_socket(1948, AgentModel::CodexSol, "i-1948-09abcdef.sock");
        let identity = AgentIdentity::of_chat(rig.runtime.core.agent, &rig.identity)
            .unwrap()
            .unwrap();
        rig.runtime.host.session.runner = Some(test_agent_runner(
            identity,
            AgentClient::Codex(CodexClient::resumed_test_client("resumed-thread")),
        ));
        rig.runtime.core.status = ChatStatus::Ready;
        let png =
            std::fs::read(attached_picture(rig.temporary.path(), "paste-fixture.png")).unwrap();
        assert!(rig.runtime.accept_agent_picture(&png).is_err());

        // A notification from another thread cannot grant the root's portals.
        emit(
            &mut rig.runtime,
            json!({"method":"turn/started", "params":{
            "threadId":"another-thread", "turn":{"id":"foreign-turn"}}}),
        );
        assert_eq!(
            rig.runtime.host.session.runner.as_ref().unwrap().turn_epoch,
            0
        );
        assert!(!rig.runtime.requesting_turn_is_running());

        emit(
            &mut rig.runtime,
            json!({"method":"turn/started", "params":{
            "threadId":"resumed-thread", "turn":{"id":"automatic-turn"}}}),
        );
        assert_eq!(
            rig.runtime.host.session.runner.as_ref().unwrap().turn_epoch,
            1
        );
        assert!(rig.runtime.requesting_turn_is_running());
        rig.runtime.accept_agent_picture(&png).unwrap();
        let picture = rig.runtime.core.messages.last().unwrap();
        assert!(picture
            .item_id
            .as_deref()
            .unwrap()
            .starts_with("seeddesk-picture:"));
        let path = std::path::Path::new(&picture.text);
        assert_eq!(std::fs::read(path).unwrap(), png);
        assert!(
            read_transcript_picture(path).is_some(),
            "the saved bubble is drawable"
        );
        let log = rig.store.log_path(&rig.identity);
        assert!(std::fs::read_to_string(log)
            .unwrap()
            .contains(&picture.text));

        // The fence sends no extra provider input, and the next real frame
        // still decodes normally and closes the turn.
        emit(
            &mut rig.runtime,
            json!({"method":"turn/completed", "params":{
            "threadId":"resumed-thread", "turn":{"id":"automatic-turn", "status":"completed"}}}),
        );
        assert!(!rig.runtime.requesting_turn_is_running());
        let messages = rig.runtime.core.messages.len();
        assert!(rig.runtime.accept_agent_picture(&png).is_err());
        assert_eq!(rig.runtime.core.messages.len(), messages);

        // Later automatic work gets its own epoch without submitting another
        // request. Its pictures have authority only while that new turn runs.
        emit(
            &mut rig.runtime,
            json!({"method":"turn/started", "params":{
            "threadId":"resumed-thread", "turn":{"id":"next-automatic-turn"}}}),
        );
        assert_eq!(
            rig.runtime.host.session.runner.as_ref().unwrap().turn_epoch,
            2
        );
        assert!(rig.runtime.requesting_turn_is_running());
        rig.runtime.accept_agent_picture(&png).unwrap();
        rig.runtime
            .host
            .session
            .runner
            .as_mut()
            .unwrap()
            .terminate(&mut rig.runtime.core);
        assert!(!rig.runtime.requesting_turn_is_running());
        assert!(rig.runtime.accept_agent_picture(&png).is_err());
    }
}
