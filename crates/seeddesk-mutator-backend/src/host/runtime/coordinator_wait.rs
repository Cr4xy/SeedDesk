//! A child waits for instructions from its recorded parent, not its landing.
use super::*;
use anyhow::ensure;

impl ChatHostRuntime {
    pub(super) fn message_coordinator(&self) -> Result<String> {
        let store = &self.host.session.ownership.store;
        let setting = store
            .read_child_setting(&self.own_identity())?
            .context("This chat has no parent coordinator to wait for.")?;
        ensure!(
            !setting.is_taken_over(),
            "The person took over this chat; it no longer waits for its coordinator."
        );
        let parent = setting.parent;
        ensure!(
            parent != self.own_identity(),
            "A chat cannot be its own coordinator."
        );
        let facts = StoredChatFacts::read(store, &parent);
        ensure!(
            facts.present && !facts.archived,
            "The parent coordinator is no longer available."
        );
        ensure!(
            crate::coordination::coordinator_authority(store, &parent).is_some(),
            "The parent chat is no longer a coordinator."
        );
        Ok(parent)
    }

    pub(super) fn answer_coordinator_park(&mut self) -> Result<()> {
        // Resolve again at admission: a parent can disappear while the
        // transcript that preceded the call is still being saved.
        let parent = match self.message_coordinator() {
            Ok(parent) => parent,
            Err(error) => {
                let pending = self.suspension.take_pending_landing().unwrap();
                let mut reply = landing_wait::refused(format!("{error:#}"));
                reply.data["tool"] = json!(crate::coordinator_tools::COORDINATOR_WAIT_TOOL);
                let _ = pending.reply.try_send(reply);
                self.revision = self.revision.wrapping_add(1).max(1);
                return Ok(());
            }
        };
        if let Some(reply) = self.coordinator_message_already_arrived(&parent) {
            let pending = self.suspension.take_pending_landing().unwrap();
            let _ = pending.reply.try_send(reply);
            self.revision = self.revision.wrapping_add(1).max(1);
            return Ok(());
        }
        if self.has_undispatched_runner_message() {
            let pending = self.suspension.take_pending_landing().unwrap();
            let mut reply = landing_wait::refused(
                "A message to this chat is waiting to be delivered. Wait for it before parking.",
            );
            reply.data["tool"] = json!(crate::coordinator_tools::COORDINATOR_WAIT_TOOL);
            let _ = pending.reply.try_send(reply);
            self.revision = self.revision.wrapping_add(1).max(1);
            return Ok(());
        }
        if !self.conversation_is_saved()? {
            return Ok(());
        }
        let woke = self
            .has_unread_coordinator_update(&parent)
            .then_some(LandingWake::Mutator);
        let model = self
            .host
            .session
            .runner
            .as_ref()
            .context("no requesting provider")?
            .identity
            .model;
        let durable = DurableLandingWait {
            coordinator: true,
            children: false,
            child_change: None,
            child_changes: Vec::new(),
            id: uuid::Uuid::new_v4().simple().to_string(),
            model,
            wake_on: WakeOn::All,
            until: landing_wait::Until::Landed,
            chats: vec![WaitedChat::waiting(&parent)],
            woke,
            restarted: false,
        };
        self.commit_landing_admission(durable)
    }

    /// Whether a message from `parent` is already waiting to be handed to this
    /// chat or was delivered mid-turn into the currently running turn. A
    /// message that opened this turn leaves no mid-turn entry and still allows
    /// parking normally.
    fn coordinator_message_already_arrived(&mut self, parent: &str) -> Option<VmPortalReply> {
        let store = &self.host.session.ownership.store;
        let identity = self.own_identity();
        let pending_from_parent: Vec<(String, bool)> = self
            .pending_parent_messages
            .iter()
            .filter(|message| {
                message.from == parent
                    && !self.question_routing.received.contains(&message.id)
                    && crate::chat_links::message_sender_link(store, &identity, &message.from)
                        .is_some()
            })
            .map(|message| {
                (
                    message.id.clone(),
                    message.options.delivery
                        == crate::question_routing::MessageDelivery::Informational,
                )
            })
            .collect();
        if !pending_from_parent.is_empty() {
            for (id, informational) in pending_from_parent {
                if informational {
                    self.suspension.promote_coordinator_message(&id);
                }
            }
            let summary = if self.core.agent.is_mixed() {
                format!(
                    "Nothing was parked: a message from [your coordinator](chat:{parent}) has \
                     already arrived and is waiting for your next turn. End your turn to receive \
                     it; call park_until_coordinator again only when waiting for another \
                     coordinator message."
                )
            } else {
                format!(
                    "Nothing was parked: a message from [your coordinator](chat:{parent}) has \
                     already arrived and is being delivered to this chat. Read and act on it; \
                     call park_until_coordinator again only when waiting for another coordinator \
                     message."
                )
            };
            return Some(VmPortalReply::new(
                VmPortalOutcome::Ok,
                summary,
                json!({
                    "tool": crate::coordinator_tools::COORDINATOR_WAIT_TOOL,
                    "parked": false,
                    "coordinator": parent,
                }),
            ));
        }
        let turn = self.live_turn_key()?;
        let item = self
            .suspension
            .mid_turn_chat_message_item(turn, parent)?
            .to_owned();
        let in_flight = self.runner_has_pending_item(&item);
        if !in_flight {
            self.suspension.clear_mid_turn_chat_message(parent);
        }
        let summary = if in_flight {
            format!(
                "Nothing was parked: a message from [your coordinator](chat:{parent}) arrived \
                 during this turn and is being delivered to this chat. Read and act on it; call \
                 park_until_coordinator again only when waiting for another coordinator message."
            )
        } else {
            format!(
                "Nothing was parked: a message from [your coordinator](chat:{parent}) already \
                 arrived during this turn. Read and act on it; call park_until_coordinator again \
                 only if you have already read it and are waiting for another coordinator message."
            )
        };
        Some(VmPortalReply::new(
            VmPortalOutcome::Ok,
            summary,
            json!({
                "tool": crate::coordinator_tools::COORDINATOR_WAIT_TOOL,
                "parked": false,
                "coordinator": parent,
            }),
        ))
    }

    /// Whether an informational message from `parent` was already shelved in
    /// `provider_tool_notices` without being attached to any turn yet.
    fn has_unread_coordinator_update(&self, parent: &str) -> bool {
        self.host
            .session
            .provider_tool_notices
            .iter()
            .any(|notice| {
                notice.handover.is_none()
                    && notice
                        .update
                        .as_ref()
                        .is_some_and(|update| update.from == parent)
            })
    }

    pub(super) fn follow_coordinator_wait(&mut self) -> Result<()> {
        let parent = &self.suspension.landing().unwrap().durable.chats[0].chat;
        let reason = match self.message_coordinator() {
            Err(error) => Some(landing_wait::reason_text(&format!("{error:#}"))),
            Ok(current) if current != *parent => {
                Some("This chat's parent coordinator changed.".to_owned())
            }
            Ok(_) => self
                .suspension
                .reports()
                .records
                .get(parent)
                .and_then(|record| record.stopped.as_ref())
                .filter(|reason| reason.starts_with(crate::wait_graph::RING_REASON))
                .cloned(),
        };
        if let Some(reason) = reason {
            let wait = self.suspension.landing_mut().unwrap();
            wait.durable.chats[0].stopped = Some(reason);
            wait.durable.woke = Some(LandingWake::Stopped);
            let durable = wait.durable.clone();
            self.persist_landing_wait(&durable)?;
        }
        Ok(())
    }

    pub(super) fn coordinator_continuation(&self, durable: &DurableLandingWait) -> String {
        let parent = &durable.chats[0];
        let ending = match durable.woke {
            Some(LandingWake::Person) => {
                "The person wrote to this chat, ending the wait.".to_owned()
            }
            Some(LandingWake::Stopped) => format!(
                "The wait ended: {}. Settle who can act next before waiting again.",
                parent
                    .stopped
                    .as_deref()
                    .unwrap_or("the coordinator is unavailable")
            ),
            _ => "A message to this chat ended the wait.".to_owned(),
        };
        format!("Mutator resumed this conversation from its wait for a message from [its coordinator](chat:{}).\n{}{ending}\nThe wait ended. Read the message and continue the task; call park_until_coordinator again only when waiting for another coordinator message.", parent.chat,
            if durable.restarted { "SeedDesk restarted while the chat waited.\n" } else { "" })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command_guard::PARK_ARM_FILE;
    use crate::host::runtime::test_support::*;
    use crate::host::runtime::{PendingDelivery, PendingMessage, QueuedMessageRecord};
    use crate::question_routing::{
        chat_message_item, MessageDelivery, MessageOptions, ParentMessage, QuestionRoutingHold,
    };
    use crate::tests_prelude::*;
    use crate::*;
    use std::path::PathBuf;

    const PARENT: &str = "2222222222222222222222222222222b";

    #[track_caller]
    fn child_fixture(chat_id: u64, socket: &str, mixed: bool) -> (HostTestRig, PathBuf) {
        let mut rig = if mixed {
            HostTestRig::mixed_socket(chat_id, socket)
        } else {
            HostTestRig::single_socket(chat_id, socket)
        };
        assert!(rig
            .runtime
            .core
            .push_user_message("Work on the assigned change."));
        rig.runtime.core.status = ChatStatus::Ready;
        let store = rig.store.clone();
        drop(
            store
                .create_recorder(&test_created_record(PARENT, 1))
                .unwrap(),
        );
        store
            .write_coordinator_setting(
                PARENT,
                &CoordinatorSetting {
                    enabled: true,
                    inherit_subagent_limits: false,
                    allowed: ["mixed".to_owned()].into(),
                    set_by: CoordinatorSetter::Person,
                },
            )
            .unwrap();
        store
            .write_child_setting(
                &rig.identity,
                &ChildSetting::new(PARENT, ChildGateMode::Mandatory, true),
            )
            .unwrap();
        store.write_chat_spawned_by(&rig.identity, PARENT).unwrap();
        let arm_dir = rig.temporary.path().join("claude-state");
        std::fs::create_dir_all(&arm_dir).unwrap();
        (rig, arm_dir)
    }

    #[track_caller]
    fn install_steerable_claude(
        runtime: &mut ChatHostRuntime,
        arm_dir: &std::path::Path,
        turn_epoch: u64,
        active: bool,
    ) {
        let identity = if runtime.core.agent.is_mixed() {
            AgentIdentity::of_mixed_member(AgentModel::ClaudeOpus, &runtime.own_identity()).unwrap()
        } else {
            AgentIdentity::of_chat(runtime.core.agent, &runtime.own_identity())
                .unwrap()
                .unwrap()
        };
        let mut process = crate::agents::AgentProcess::start(
            std::process::Command::new("/bin/cat"),
            Backend::Claude,
        )
        .unwrap();
        process.provider_state = Some(crate::agents::ProviderState::for_test_root(
            arm_dir.to_path_buf(),
        ));
        let mut runner = test_claude_runner_with(identity, process, turn_epoch);
        if let AgentClient::Claude(client) = &mut runner.client {
            client.lifecycle_correlated = true;
            client.turn_active = active;
        }
        runtime.host.session.runner = Some(runner);
        runtime.core.status = if active {
            ChatStatus::Streaming
        } else {
            ChatStatus::Ready
        };
        if runtime.core.agent.is_mixed() {
            let mut roster = runtime
                .host
                .session
                .roster
                .clone()
                .unwrap_or_else(MixedRoster::empty);
            let session = runtime
                .host
                .session
                .runner
                .as_ref()
                .unwrap()
                .client
                .session()
                .unwrap();
            let member = roster.entry(AgentModel::ClaudeOpus);
            member.session = Some(session.id);
            member.fed = runtime.core.transcript_messages_total;
            runtime
                .host
                .session
                .ownership
                .store
                .write_mixed_roster(&runtime.own_identity(), &roster)
                .unwrap();
            runtime.host.session.roster = Some(roster);
        } else {
            write_runner_session(runtime);
        }
    }

    fn coordinator_message(id: &str, text: &str, delivery: MessageDelivery) -> ParentMessage {
        ParentMessage {
            id: id.to_owned(),
            from: PARENT.to_owned(),
            text: text.to_owned(),
            options: MessageOptions {
                delivery,
                progress_key: None,
            },
        }
    }

    #[track_caller]
    fn send_message_to_parent(runtime: &mut ChatHostRuntime, text: &str) {
        let reply = runtime
            .message_chat_with_options(
                PARENT,
                text,
                &MessageOptions {
                    delivery: MessageDelivery::Interrupt,
                    progress_key: None,
                },
            )
            .unwrap();
        assert_eq!(reply.outcome, VmPortalOutcome::Ok, "{}", reply.summary);
    }

    #[track_caller]
    fn start_coordinator_park(
        runtime: &mut ChatHostRuntime,
    ) -> crate::events::mpsc::Receiver<VmPortalReply> {
        let (reply, answer) = crate::events::mpsc::sync_channel(1);
        let request = LandingParkRequest {
            coordinator: true,
            children: false,
            wake_on: WakeOn::All,
            until: landing_wait::Until::Landed,
            chats: Vec::new(),
            reply: reply.clone(),
        };
        runtime.admit_landing_park(&request).unwrap();
        runtime
            .suspension
            .set_pending_landing(Some(PendingLandingPark::for_test(
                true,
                vec![PARENT.to_owned()],
                reply,
            )));
        runtime.poll_landing_wait();
        answer
    }

    #[track_caller]
    fn commit_front_delivery(runtime: &mut ChatHostRuntime) {
        let runner = runtime.host.session.runner.as_mut().unwrap();
        runner.pending.pop_front();
        runner.delivery_in_flight = None;
        runtime.host.session.store_pending_messages().unwrap();
    }

    #[test]
    fn coordinator_reply_while_park_is_in_flight_does_not_steer_or_deadlock() {
        seeddesk_test_seal::seal_test!();
        for delivery in [MessageDelivery::Interrupt, MessageDelivery::Informational] {
            let (mut rig, arm_dir) = child_fixture(2701, "i-2701-coord-inflight.sock", false);
            install_steerable_claude(&mut rig.runtime, &arm_dir, 1, true);
            send_message_to_parent(&mut rig.runtime, "Ready for review before gating.");

            // Hold `conversation_is_saved()` false with an in-flight turn
            // delivery so `park_until_coordinator` stays in `pending_landing`.
            let opening_item = "gate-wait-resume:opening";
            {
                let runner = rig.runtime.host.session.runner.as_mut().unwrap();
                runner.pending.push_back(PendingMessage::Instruction {
                    item: opening_item.to_owned(),
                    text: "Focused command finished.".to_owned(),
                    recorded: true,
                    prompt: None,
                    dispatch_unknown: ProviderDispatchState::Unknown,
                    carried: Vec::new(),
                });
                runner.delivery_in_flight = Some(PendingDelivery {
                    id: 1,
                    outbox_id: opening_item.to_owned(),
                    disposition: MessageDisposition::Submit,
                    writer_written: true,
                    provider_evidence: false,
                    problem_reported: false,
                });
            }
            rig.runtime.host.session.store_pending_messages().unwrap();

            let answer = start_coordinator_park(&mut rig.runtime);
            assert!(
                answer.try_recv().is_err(),
                "park must remain in flight while conversation_is_saved is false"
            );
            assert!(rig.runtime.suspension.pending_landing().is_some());
            assert!(rig.runtime.provider_parked());
            assert!(!arm_dir.join(PARK_ARM_FILE).exists());

            // Coordinator replies while `park_until_coordinator` is in flight.
            let reply_id = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
            let approval = coordinator_message(reply_id, "approved: gate it.", delivery);
            rig.runtime.receive_question_routing(&QuestionRoutingHold {
                parent_messages: vec![approval.clone()],
                ..Default::default()
            });
            rig.runtime.advance_question_routing();
            assert_eq!(
                rig.runtime.question_routing_problem.as_deref(),
                Some("The provider is still parking; the message remains pending.")
            );
            assert!(
                !rig.runtime.question_routing.received.contains(&approval.id),
                "in-flight landing park must fence routing instead of marking the reply received"
            );
            assert!(
                rig.runtime.host.session.provider_tool_notices.is_empty(),
                "informational coordinator replies must not be shelved while parking on coordinator"
            );
            assert_eq!(
                rig.runtime.pending_parent_messages,
                std::slice::from_ref(&approval)
            );

            // Next tick: `poll_landing_wait` sees the pending coordinator
            // reply, declines to park without arming the hook, and the same
            // tick's `advance_question_routing` delivers the reply.
            rig.runtime.poll_landing_wait();
            let reply = answer.try_recv().expect("park answers immediately");
            assert_eq!(reply.outcome, VmPortalOutcome::Ok, "{}", reply.summary);
            assert_eq!(
                reply.data["tool"],
                crate::coordinator_tools::COORDINATOR_WAIT_TOOL
            );
            assert_eq!(reply.data["parked"], false);
            assert_eq!(reply.data["coordinator"], PARENT);
            assert!(rig.runtime.suspension.pending_landing().is_none());
            assert!(rig.runtime.suspension.landing().is_none());
            assert!(!rig.runtime.provider_parked());
            assert!(rig
                .store
                .read_landing_wait(&rig.identity)
                .unwrap()
                .is_none());
            assert!(!arm_dir.join(PARK_ARM_FILE).exists());

            rig.runtime.advance_question_routing();
            assert!(rig.runtime.question_routing.received.contains(&approval.id));
            assert!(rig.runtime.pending_parent_messages.is_empty());
            assert!(
                rig.runtime.host.session.provider_tool_notices.is_empty(),
                "promoted informational reply must be delivered rather than shelved"
            );
            assert!(rig
                .runtime
                .core
                .messages
                .iter()
                .any(|message| message.text.contains("approved: gate it.")));
        }
    }

    #[test]
    fn coordinator_reply_steered_mid_turn_prevents_parking_and_allows_later_round_trip() {
        seeddesk_test_seal::seal_test!();
        let (mut rig, arm_dir) = child_fixture(2702, "i-2702-coord-steered.sock", false);
        install_steerable_claude(&mut rig.runtime, &arm_dir, 1, true);
        send_message_to_parent(&mut rig.runtime, "Ready for review before gating.");

        // Coordinator reply arrives and steers into the live turn before
        // `park_until_coordinator` is called.
        let reply_id = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        let approval =
            coordinator_message(reply_id, "approved: gate it.", MessageDelivery::Interrupt);
        rig.runtime.receive_question_routing(&QuestionRoutingHold {
            parent_messages: vec![approval.clone()],
            ..Default::default()
        });
        rig.runtime.advance_question_routing();
        assert!(rig.runtime.question_routing.received.contains(&approval.id));
        assert!(rig.runtime.pending_parent_messages.is_empty());
        assert!(
            rig.runtime
                .host
                .session
                .runner
                .as_ref()
                .unwrap()
                .delivery_in_flight
                .is_some(),
            "steered coordinator reply is in flight"
        );
        assert!(rig
            .runtime
            .runner_has_pending_item(&chat_message_item(reply_id)));

        // Calling `park_until_coordinator` while the steered reply is still in
        // flight immediately returns `parked: false` without arming the hook.
        for _ in 0..2 {
            let reply = start_coordinator_park(&mut rig.runtime)
                .try_recv()
                .expect("declined without waiting on delivery_in_flight");
            assert_eq!(reply.outcome, VmPortalOutcome::Ok, "{}", reply.summary);
            assert_eq!(reply.data["parked"], false);
            assert!(rig.runtime.suspension.landing().is_none());
            assert!(rig.runtime.suspension.pending_landing().is_none());
            assert!(!arm_dir.join(PARK_ARM_FILE).exists());
        }

        // Even after `delivery_in_flight` clears (and even if Gemini incremented
        // `completed_turns` on a superseded steer while keeping `turn_epoch`),
        // the first `park_until_coordinator` still refuses to deadlock.
        commit_front_delivery(&mut rig.runtime);
        rig.runtime.core.completed_turns += 1;
        let reply = start_coordinator_park(&mut rig.runtime)
            .try_recv()
            .expect("declined after mid-turn steer completed");
        assert_eq!(reply.outcome, VmPortalOutcome::Ok, "{}", reply.summary);
        assert_eq!(reply.data["parked"], false);
        assert!(rig.runtime.suspension.landing().is_none());
        assert!(!arm_dir.join(PARK_ARM_FILE).exists());

        // After reading that reply, sending another `message_chat` (or calling
        // `park_until_coordinator` again) parks normally for the next reply.
        send_message_to_parent(&mut rig.runtime, "Follow-up ready for review.");
        let reply = start_coordinator_park(&mut rig.runtime)
            .try_recv()
            .expect("parks for a later coordinator reply");
        assert_eq!(reply.outcome, VmPortalOutcome::Ok, "{}", reply.summary);
        assert_eq!(reply.data["parked"], true);
        assert!(rig.runtime.suspension.landing().is_some());
        assert!(arm_dir.join(PARK_ARM_FILE).is_file());

        reap_portal_requester(&mut rig.runtime);
        rig.runtime.clear_parked_turn();
    }

    #[test]
    fn turn_opened_by_coordinator_message_still_parks_normally() {
        seeddesk_test_seal::seal_test!();
        // 1. Single-agent chat: turn opened by coordinator message.
        let (mut rig, arm_dir) = child_fixture(2703, "i-2703-coord-open-single.sock", false);
        install_steerable_claude(&mut rig.runtime, &arm_dir, 1, false);
        let opening = coordinator_message(
            "cccccccccccccccccccccccccccccccc",
            "Hold for wave 2 and call park_until_coordinator.",
            MessageDelivery::Interrupt,
        );
        rig.runtime.receive_question_routing(&QuestionRoutingHold {
            parent_messages: vec![opening.clone()],
            ..Default::default()
        });
        rig.runtime.advance_question_routing();
        assert!(rig.runtime.question_routing.received.contains(&opening.id));
        assert_eq!(
            rig.runtime.provider_turn_epoch(),
            2,
            "opening message started a fresh turn epoch"
        );
        commit_front_delivery(&mut rig.runtime);
        rig.runtime.core.status = ChatStatus::Streaming;

        let reply = start_coordinator_park(&mut rig.runtime)
            .try_recv()
            .expect("turn opened by coordinator parks immediately");
        assert_eq!(reply.outcome, VmPortalOutcome::Ok, "{}", reply.summary);
        assert_eq!(reply.data["parked"], true);
        assert!(rig.runtime.suspension.landing().is_some());
        assert!(rig
            .store
            .read_landing_wait(&rig.identity)
            .unwrap()
            .is_some());
        reap_portal_requester(&mut rig.runtime);
        rig.runtime.clear_parked_turn();

        // 2. Mixed chat: turn opened by coordinator message handover.
        let (mut mixed_rig, mixed_arm_dir) =
            child_fixture(2704, "i-2704-coord-open-mixed.sock", true);
        mixed_rig
            .runtime
            .host
            .session
            .note_fed(
                AgentModel::ClaudeOpus,
                mixed_rig.runtime.core.transcript_messages_total,
                "initial-turn",
            )
            .unwrap();
        mixed_rig
            .runtime
            .receive_question_routing(&QuestionRoutingHold {
                parent_messages: vec![opening.clone()],
                ..Default::default()
            });
        mixed_rig.runtime.advance_question_routing();
        assert!(mixed_rig
            .runtime
            .question_routing
            .received
            .contains(&opening.id));
        assert_eq!(mixed_rig.queued().len(), 1);
        mixed_rig
            .store
            .write_chat_queued(&mixed_rig.identity, &[])
            .unwrap();
        mixed_rig.runtime.provider_queue_recovery_needed = false;
        install_steerable_claude(&mut mixed_rig.runtime, &mixed_arm_dir, 1, true);

        let reply = start_coordinator_park(&mut mixed_rig.runtime)
            .try_recv()
            .expect("mixed turn opened by coordinator parks immediately");
        assert_eq!(reply.outcome, VmPortalOutcome::Ok, "{}", reply.summary);
        assert_eq!(reply.data["parked"], true);
        assert!(mixed_rig.runtime.suspension.landing().is_some());
        reap_portal_requester(&mut mixed_rig.runtime);
        mixed_rig.runtime.clear_parked_turn();
    }

    #[test]
    fn mixed_chat_pending_reply_and_shelved_informational_update_never_deadlock() {
        seeddesk_test_seal::seal_test!();
        // Part A: Mixed chat running a turn when coordinator sends a reply
        // (both Interrupt and Informational).
        for delivery in [MessageDelivery::Interrupt, MessageDelivery::Informational] {
            let (mut rig, arm_dir) = child_fixture(2705, "i-2705-coord-mixed.sock", true);
            install_steerable_claude(&mut rig.runtime, &arm_dir, 1, true);
            let msg = coordinator_message(
                "dddddddddddddddddddddddddddddddd",
                "approved: gate it.",
                delivery,
            );
            rig.runtime.receive_question_routing(&QuestionRoutingHold {
                parent_messages: vec![msg.clone()],
                ..Default::default()
            });
            // Even before `advance_question_routing` runs (e.g. Snapshot arrived
            // at end of previous tick, or deferred by TurnRunning), parking is
            // declined without arming the hook.
            let reply = start_coordinator_park(&mut rig.runtime)
                .try_recv()
                .expect("declined while coordinator message is pending");
            assert_eq!(reply.outcome, VmPortalOutcome::Ok, "{}", reply.summary);
            assert_eq!(reply.data["parked"], false);
            assert!(rig.runtime.suspension.landing().is_none());
            assert!(!arm_dir.join(PARK_ARM_FILE).exists());

            // While the mixed turn still runs, routing keeps it pending (never
            // shelving promoted informational messages).
            rig.runtime.advance_question_routing();
            assert_eq!(
                rig.runtime.pending_parent_messages,
                std::slice::from_ref(&msg)
            );
            assert!(rig.runtime.host.session.provider_tool_notices.is_empty());

            // Ending the turn immediately hands the message over as a handover.
            claude_client_mut(&mut rig.runtime).turn_active = false;
            rig.runtime.core.status = ChatStatus::Ready;
            rig.runtime.advance_question_routing();
            assert!(rig.runtime.pending_parent_messages.is_empty());
            assert!(rig.runtime.question_routing.received.contains(&msg.id));
            assert!(matches!(
                rig.queued().as_slice(),
                [QueuedMessageRecord::Handover { text, .. }] if text.contains("approved: gate it.")
            ));
        }

        // Part B: Informational coordinator message already shelved in
        // `provider_tool_notices` earlier in the turn wakes immediately at
        // turn end so `carry_provider_tool_notices` delivers it on resume.
        let (mut rig, arm_dir) = child_fixture(2706, "i-2706-coord-shelved.sock", false);
        install_steerable_claude(&mut rig.runtime, &arm_dir, 1, true);
        let shelved = coordinator_message(
            "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee",
            "Use the shared helper for wave 2.",
            MessageDelivery::Informational,
        );
        let mut parent_routing = rig
            .store
            .read_question_routing(PARENT)
            .unwrap()
            .unwrap_or_default();
        parent_routing
            .outgoing
            .push(crate::question_routing::ChildMessage {
                id: shelved.id.clone(),
                chat: rig.identity.clone(),
                text: shelved.text.clone(),
                options: shelved.options.clone(),
            });
        rig.store
            .write_question_routing(PARENT, &parent_routing)
            .unwrap();
        rig.runtime.receive_question_routing(&QuestionRoutingHold {
            parent_messages: vec![shelved.clone()],
            ..Default::default()
        });
        rig.runtime.advance_question_routing();
        assert_eq!(rig.runtime.host.session.provider_tool_notices.len(), 1);
        assert!(rig.runtime.pending_parent_messages.is_empty());

        let reply = start_coordinator_park(&mut rig.runtime)
            .try_recv()
            .expect("parks with immediate wake for shelved coordinator update");
        assert_eq!(reply.outcome, VmPortalOutcome::Ok, "{}", reply.summary);
        assert_eq!(reply.data["parked"], true);
        let durable = rig.store.read_landing_wait(&rig.identity).unwrap().unwrap();
        assert_eq!(durable.woke, Some(LandingWake::Mutator));

        // Once the turn finishes and reaps, `follow_landing_wait` finishes the
        // wait immediately and its queued continuation carries the shelved update.
        claude_client_mut(&mut rig.runtime).turn_active = false;
        rig.runtime.core.status = ChatStatus::Ready;
        reap_portal_requester(&mut rig.runtime);
        rig.runtime.poll_landing_wait();
        assert!(rig.runtime.suspension.landing().is_none());
        assert!(!arm_dir.join(PARK_ARM_FILE).exists());
        assert!(rig.runtime.provider_queue_recovery_needed);
        let queued = rig.queued();
        let [QueuedMessageRecord::Instruction {
            item,
            text,
            recorded,
            prompt,
            dispatch_unknown,
            carried,
        }] = queued.as_slice()
        else {
            panic!("expected single resume instruction: {queued:?}");
        };
        install_steerable_claude(&mut rig.runtime, &arm_dir, 0, false);
        let input = PendingMessage::Instruction {
            item: item.clone(),
            text: text.clone(),
            recorded: *recorded,
            prompt: prompt.clone(),
            dispatch_unknown: *dispatch_unknown,
            carried: carried.clone(),
        };
        rig.runtime
            .host
            .session
            .runner
            .as_mut()
            .unwrap()
            .pending
            .push_back(input.clone());
        let carried_input = rig
            .runtime
            .host
            .session
            .carry_provider_tool_notices(&mut rig.runtime.core, &input)
            .unwrap()
            .unwrap();
        assert!(
            carried_input
                .carried()
                .iter()
                .any(|notice| notice.text.contains("Use the shared helper for wave 2.")),
            "{:?}",
            carried_input.carried()
        );
        assert!(rig.runtime.host.session.provider_tool_notices.is_empty());
        rig.runtime.advance_question_routing();
        assert!(rig.runtime.question_routing.received.contains(&shelved.id));
        assert!(rig.runtime.question_routing.queued_updates.is_empty());
        reap_portal_requester(&mut rig.runtime);
    }

    #[test]
    fn coordinator_reply_after_park_commit_before_reap_wakes_immediately_at_turn_end() {
        seeddesk_test_seal::seal_test!();
        let (mut rig, arm_dir) = child_fixture(2707, "i-2707-coord-after-commit.sock", false);
        install_steerable_claude(&mut rig.runtime, &arm_dir, 1, true);
        let reply = start_coordinator_park(&mut rig.runtime)
            .try_recv()
            .expect("parks cleanly");
        assert_eq!(reply.outcome, VmPortalOutcome::Ok, "{}", reply.summary);
        assert_eq!(reply.data["parked"], true);
        assert!(rig
            .runtime
            .suspension
            .landing()
            .is_some_and(|wait| !wait.reaped));
        assert!(arm_dir.join(PARK_ARM_FILE).is_file());

        // Coordinator reply arrives while the turn is writing its closing answer.
        let approval = coordinator_message(
            "ffffffffffffffffffffffffffffffff",
            "approved: gate it.",
            MessageDelivery::Interrupt,
        );
        rig.runtime.receive_question_routing(&QuestionRoutingHold {
            parent_messages: vec![approval.clone()],
            ..Default::default()
        });
        rig.runtime.advance_question_routing();
        assert_eq!(
            rig.runtime.question_routing_problem.as_deref(),
            Some("The provider is still parking; the message remains pending.")
        );
        assert!(!rig.runtime.question_routing.received.contains(&approval.id));
        assert_eq!(
            rig.runtime.pending_parent_messages,
            std::slice::from_ref(&approval)
        );

        // Turn finishes and provider is reaped.
        claude_client_mut(&mut rig.runtime).turn_active = false;
        rig.runtime.core.status = ChatStatus::Ready;
        reap_portal_requester(&mut rig.runtime);
        rig.runtime.poll_landing_wait();
        assert!(rig
            .runtime
            .suspension
            .landing()
            .is_some_and(|wait| wait.reaped));
        assert!(!arm_dir.join(PARK_ARM_FILE).exists());

        // Same tick's question routing wakes the wait and queues the reply.
        rig.runtime.advance_question_routing();
        assert!(rig.runtime.suspension.landing().is_none());
        assert!(rig.runtime.pending_parent_messages.is_empty());
        assert!(rig.runtime.question_routing.received.contains(&approval.id));
        let queued = serde_json::to_string(&rig.queued()).unwrap();
        assert!(queued.contains("approved: gate it."), "{queued}");
    }
}
