use crate::host::runtime::test_support::{test_agent_runner, HostTestRig};
use crate::tests_prelude::*;
use crate::*;

#[track_caller]
fn fixture() -> (TempDir, ChatHostRuntime) {
    let mut rig = HostTestRig::single_for_socket(1972, AgentModel::CodexSol, "i-1972-tools.sock");
    rig.runtime
        .host
        .session
        .provider_settings
        .set_provider_enabled(Backend::Codex, true)
        .unwrap();
    rig.runtime.core.status = ChatStatus::Ready;
    install_runner(&mut rig.runtime);
    launch_tools(&mut rig.runtime);
    (rig.temporary, rig.runtime)
}

#[track_caller]
fn install_runner(runtime: &mut ChatHostRuntime) {
    let identity = AgentIdentity::of_chat(runtime.core.agent, &runtime.own_identity())
        .unwrap()
        .unwrap();
    runtime.host.session.runner = Some(test_agent_runner(
        identity,
        AgentClient::Codex(CodexClient::resumed_test_client("tools-thread")),
    ));
}

#[track_caller]
fn relaunch(runtime: &mut ChatHostRuntime) {
    restart_provider_state(runtime);
    install_runner(runtime);
    launch_tools(runtime);
}

fn chat_store(runtime: &ChatHostRuntime) -> &ChatStore {
    &runtime.host.session.ownership.store
}

#[track_caller]
fn read_tools(runtime: &ChatHostRuntime) -> ProviderToolState {
    chat_store(runtime)
        .read_provider_tools(&runtime.own_identity())
        .unwrap()
        .unwrap()
}

#[track_caller]
fn write_tools(runtime: &ChatHostRuntime, state: &ProviderToolState) {
    chat_store(runtime)
        .write_provider_tools(&runtime.own_identity(), state)
        .unwrap();
}

#[track_caller]
fn queued(runtime: &ChatHostRuntime) -> Vec<QueuedMessageRecord> {
    chat_store(runtime)
        .read_chat_queued(&runtime.own_identity())
        .unwrap()
}

#[track_caller]
fn clear_queued(runtime: &ChatHostRuntime) {
    chat_store(runtime)
        .write_chat_queued(&runtime.own_identity(), &[])
        .unwrap();
}

#[track_caller]
fn clear_runner_pending(runtime: &mut ChatHostRuntime) {
    runtime
        .host
        .session
        .runner
        .as_mut()
        .unwrap()
        .pending
        .clear();
}

#[track_caller]
fn carry(runtime: &mut ChatHostRuntime, message: &PendingMessage) -> PendingMessage {
    runtime
        .host
        .session
        .carry_provider_tool_notices(&mut runtime.core, message)
        .unwrap()
        .unwrap()
}

#[track_caller]
fn queue_and_carry(runtime: &mut ChatHostRuntime, message: &PendingMessage) -> PendingMessage {
    runtime
        .host
        .session
        .queue_pending_message(message.clone())
        .unwrap();
    carry(runtime, message)
}

#[track_caller]
fn queue_handover(
    runtime: &mut ChatHostRuntime,
    item: &str,
    text: &str,
    fed: usize,
) -> PendingMessage {
    let message = PendingMessage::Handover {
        item: item.to_owned(),
        text: text.to_owned(),
        model: AgentModel::CodexSol,
        fed,
        dispatch_unknown: ProviderDispatchState::Ready,
    };
    runtime.host.session.roster = Some(MixedRoster::empty());
    runtime
        .host
        .session
        .queue_pending_message(message.clone())
        .unwrap();
    message
}

fn launch_tools(runtime: &mut ChatHostRuntime) {
    let session = &mut runtime.host.session;
    let roles =
        crate::coordination::tool_roles(&session.ownership.store, &session.workspace.identity);
    let models = crate::coordination::coordinator_models(
        &session.ownership.store,
        &session.workspace.identity,
        &session.provider_settings.load().unwrap().enabled_providers,
    );
    session
        .record_provider_tools_launch(roles, &models)
        .unwrap();
    session.tool_roles = roles;
    session.coordinator_models = models;
}

fn make_coordinator(runtime: &ChatHostRuntime) -> Vec<String> {
    let enabled = runtime
        .host
        .session
        .provider_settings
        .load()
        .unwrap()
        .enabled_providers;
    let models = PickerGrid::offering(&enabled).choices().collect::<Vec<_>>();
    chat_store(runtime)
        .write_coordinator_setting(
            &runtime.own_identity(),
            &CoordinatorSetting {
                enabled: true,
                inherit_subagent_limits: false,
                allowed: models
                    .iter()
                    .map(|choice| choice.key().to_owned())
                    .rev()
                    .collect(),
                set_by: CoordinatorSetter::Person,
            },
        )
        .unwrap();
    models
        .iter()
        .map(|choice| choice.diagnostic_name().to_owned())
        .collect()
}

/// Lose every provider-specific memory value and reopen the store independently,
/// as a new chat host does after a SeedDesk restart. The durable log remains the
/// authority for notice identities, rather than the retained core's tail.
fn restart_provider_state(runtime: &mut ChatHostRuntime) {
    runtime.host.session.runner = None;
    runtime.host.session.provider_tool_notices.clear();
    runtime.host.session.tool_roles = ToolRoles::default();
    runtime.host.session.coordinator_models.clear();
    runtime.host.session.ownership.store =
        independently_reopened_chat_store(&runtime.host.session.ownership.store);
}

#[track_caller]
fn first_input(runtime: &mut ChatHostRuntime) -> PendingMessage {
    let message = PendingMessage::with_prompt_and_item(
        "Continue the task".to_owned(),
        None,
        "user:tools-first".to_owned(),
    );
    queue_and_carry(runtime, &message)
}

#[track_caller]
fn saved_log(runtime: &ChatHostRuntime) -> LoadedChatLog {
    open_chat_log(&chat_store(runtime).log_path(&runtime.own_identity()))
        .unwrap()
        .unwrap()
}

#[track_caller]
fn notice_count(runtime: &ChatHostRuntime) -> usize {
    saved_log(runtime)
        .messages
        .iter()
        .filter(|message| {
            message
                .item_id
                .as_deref()
                .is_some_and(|item| item.starts_with("provider-tools:"))
        })
        .count()
}

#[test]
fn an_idle_chat_reports_role_and_model_changes_once_after_a_restart() {
    let (_temporary, mut runtime) = fixture();
    assert!(
        runtime.host.session.provider_tool_notices.is_empty(),
        "first launch establishes a baseline"
    );
    runtime.host.session.runner = None;
    let models = make_coordinator(&runtime);
    relaunch(&mut runtime);
    assert_eq!(runtime.host.session.coordinator_models, models);
    let first = first_input(&mut runtime);
    assert!(first
        .text()
        .contains("Coordinator mode is on (changed from off)"));
    assert!(first.text().contains("Tools added: archive_child"));
    let mut previous = 0;
    for model in &models {
        let at = first.text().find(&format!("({model})")).unwrap();
        assert!(at >= previous, "allowed models follow PickerGrid::offering");
        previous = at;
    }
    assert_eq!(notice_count(&runtime), 1);
    let saved = queued(&runtime);
    relaunch(&mut runtime);
    assert!(runtime.host.session.provider_tool_notices.is_empty());
    assert_eq!(
        saved[0].carried().len(),
        1,
        "the first input retains its undelivered notice"
    );
    assert_eq!(notice_count(&runtime), 1);
}

#[test]
fn a_parked_chat_retains_role_changes_across_restart_until_its_first_input() {
    let (_temporary, mut runtime) = fixture();
    let durable = crate::landing_wait::DurableLandingWait {
        coordinator: false,
        children: true,
        child_change: None,
        child_changes: Vec::new(),
        id: "11111111111111111111111111111111".to_owned(),
        model: AgentModel::CodexSol,
        wake_on: Default::default(),
        until: crate::landing_wait::Until::Landed,
        chats: Vec::new(),
        woke: None,
        restarted: false,
    };
    chat_store(&runtime)
        .write_landing_wait(&runtime.own_identity(), &durable)
        .unwrap();
    runtime
        .suspension
        .set_landing(Some(
            crate::host::runtime::landing_wait::LandingWait::recovered(durable),
        ))
        .unwrap();
    runtime.host.session.runner = None;
    make_coordinator(&runtime);
    runtime.poll_subagent_limit();
    assert!(
        runtime.host.session.subagent_handoff.is_none(),
        "parked providers do not get a pause"
    );
    restart_provider_state(&mut runtime);
    let recovered = chat_store(&runtime)
        .read_landing_wait(&runtime.own_identity())
        .unwrap()
        .unwrap();
    runtime
        .suspension
        .set_landing(Some(
            crate::host::runtime::landing_wait::LandingWait::recovered(recovered),
        ))
        .unwrap();
    assert!(runtime.provider_parked());
    runtime.suspension.set_landing(None).unwrap();
    install_runner(&mut runtime);
    launch_tools(&mut runtime);
    assert_eq!(runtime.host.session.provider_tool_notices.len(), 1);
    relaunch(&mut runtime);
    assert_eq!(first_input(&mut runtime).carried().len(), 1);
    assert_eq!(notice_count(&runtime), 1);
}

#[test]
fn a_running_provider_keeps_its_pause_and_gets_one_detailed_notice_at_relaunch() {
    let (_temporary, mut runtime) = fixture();
    runtime.core.background_tasks = 1;
    make_coordinator(&runtime);
    runtime.poll_subagent_limit();
    let store = runtime.host.session.ownership.store.clone();
    let handoff = store
        .read_subagent_handoff(&runtime.own_identity())
        .unwrap()
        .unwrap();
    assert_eq!(handoff.reason, ProviderRestartReason::ToolRoles);
    assert_eq!(handoff.phase, SubagentLimitPhase::Waiting);
    assert!(handoff
        .instruction
        .contains("Finish your current safe step"));
    assert_eq!(
        notice_count(&runtime),
        0,
        "the detailed notice belongs to the replacement's first turn"
    );
    restart_provider_state(&mut runtime);
    assert!(chat_store(&runtime)
        .read_subagent_handoff(&runtime.own_identity())
        .unwrap()
        .is_some());
    // Existing restart handoff tests cover fencing and the saved resume. Here
    // the replacement launch reads the durable predecessor catalog.
    runtime.host.session.subagent_handoff = None;
    runtime.core.background_tasks = 0;
    clear_queued(&runtime);
    install_runner(&mut runtime);
    launch_tools(&mut runtime);
    launch_tools(&mut runtime);
    assert_eq!(first_input(&mut runtime).carried().len(), 1);
    assert_eq!(notice_count(&runtime), 1);
}

#[test]
fn a_catalog_upgrade_lists_added_and_removed_names_without_schemas() {
    let (_temporary, mut runtime) = fixture();
    let mut old = read_tools(&runtime);
    old.offered.tools.retain(|name| name != "message_chat");
    old.offered.tools.push("message_child".to_owned());
    old.offered.tools.sort();
    write_tools(&runtime, &old);
    relaunch(&mut runtime);
    let message = first_input(&mut runtime);
    assert!(message.text().contains("Tools added: message_chat."));
    assert!(message.text().contains("Tools removed: message_child."));
    assert!(!message.text().contains("inputSchema"));
    assert_eq!(notice_count(&runtime), 1);
}

#[test]
fn changing_only_the_allowed_models_gets_a_notice_after_restart() {
    let (_temporary, mut runtime) = fixture();
    let store = runtime.host.session.ownership.store.clone();
    let identity = runtime.own_identity();
    let model = AgentModel::first_offered(Backend::Codex);
    store
        .write_coordinator_setting(
            &identity,
            &CoordinatorSetting {
                enabled: true,
                inherit_subagent_limits: false,
                allowed: [PickerChoice::Single(model).key().to_owned()].into(),
                set_by: CoordinatorSetter::Person,
            },
        )
        .unwrap();
    launch_tools(&mut runtime);
    first_input(&mut runtime);
    clear_queued(&runtime);
    store
        .change_coordinator_setting(
            &identity,
            &CoordinatorChange::Allow {
                key: "mixed".to_owned(),
            },
        )
        .unwrap();
    relaunch(&mut runtime);
    let changed = first_input(&mut runtime);
    assert!(changed
        .text()
        .contains("Coordinator mode is on (unchanged)"));
    assert!(changed.text().contains("The allowed models have changed."));
    assert!(changed.text().contains("Mixed (mixed)"));
    assert!(changed
        .text()
        .contains("Tools added: none. Tools removed: none."));
    assert_eq!(notice_count(&runtime), 2);
}

#[test]
fn model_changes_and_switching_off_state_the_childs_reporting_duty() {
    let (_temporary, mut runtime) = fixture();
    let store = runtime.host.session.ownership.store.clone();
    store
        .write_child_setting(
            &runtime.own_identity(),
            &ChildSetting::new(
                "22222222222222222222222222222222",
                ChildGateMode::Mandatory,
                false,
            ),
        )
        .unwrap();
    let parent = "22222222222222222222222222222222";
    store
        .write_coordinator_setting(
            parent,
            &CoordinatorSetting {
                enabled: true,
                inherit_subagent_limits: false,
                allowed: ["mixed".to_owned()].into(),
                set_by: CoordinatorSetter::Person,
            },
        )
        .unwrap();
    make_coordinator(&runtime);
    launch_tools(&mut runtime);
    let on = first_input(&mut runtime);
    assert!(on
        .text()
        .contains("Report finished work with report_to_coordinator"));
    clear_queued(&runtime);
    clear_runner_pending(&mut runtime);
    store
        .change_coordinator_setting(&runtime.own_identity(), &CoordinatorChange::SwitchOff)
        .unwrap();
    relaunch(&mut runtime);
    let off = first_input(&mut runtime);
    assert!(off
        .text()
        .contains("Coordinator mode is off (changed from on)"));
    assert!(off.text().contains("Allowed models, in picker order: none"));
    assert!(off.text().contains("Tools removed: archive_child"));
    assert!(off
        .text()
        .contains("Report finished work with report_to_coordinator"));
    assert_eq!(notice_count(&runtime), 2);
}

#[test]
fn a_retry_after_the_notice_entered_the_outbox_does_not_record_it_twice() {
    let (_temporary, mut runtime) = fixture();
    make_coordinator(&runtime);
    launch_tools(&mut runtime);
    let saved = read_tools(&runtime);
    let first = first_input(&mut runtime);
    // Simulate death after the transcript and carried outbox became durable,
    // before the old notice was retired from its launch sidecar.
    write_tools(&runtime, &saved);
    relaunch(&mut runtime);
    runtime
        .host
        .session
        .runner
        .as_mut()
        .unwrap()
        .pending
        .push_back(first.clone());
    let retry = carry(&mut runtime, &first);
    assert_eq!(retry, first);
    assert_eq!(retry.carried().len(), 1);
    assert_eq!(notice_count(&runtime), 1);
}

#[test]
fn mixed_handover_notices_survive_retries_without_changing_the_saved_command() {
    let (_temporary, mut runtime) = fixture();
    make_coordinator(&runtime);
    launch_tools(&mut runtime);
    let fed = runtime.core.transcript_messages_total;
    let message = queue_handover(&mut runtime, "handover:tools", "The durable handover", fed);
    let first = carry(&mut runtime, &message);
    assert!(first.text().contains("Coordinator mode is on"));
    assert_eq!(
        runtime.host.session.runner.as_ref().unwrap().pending[0],
        message
    );
    relaunch(&mut runtime);
    let retry = carry(&mut runtime, &message);
    assert_eq!(retry, first);
    assert_eq!(notice_count(&runtime), 1);
    let PendingMessage::Handover {
        model, fed, item, ..
    } = &message
    else {
        unreachable!()
    };
    runtime.host.session.note_fed(*model, *fed, item).unwrap();
    assert_eq!(
        runtime.host.session.roster.as_ref().unwrap().fed(*model),
        runtime.core.transcript_messages_total,
        "the model already received the notice in this first turn"
    );
    clear_queued(&runtime);
    launch_tools(&mut runtime);
    assert!(runtime.host.session.provider_tool_notices.is_empty());
}

#[test]
fn a_tool_notice_does_not_advance_a_mixed_model_past_context_it_was_not_given() {
    let (_temporary, mut runtime) = fixture();
    make_coordinator(&runtime);
    launch_tools(&mut runtime);
    let fed = runtime.core.transcript_messages_total;
    assert!(runtime
        .core
        .push_user_message("A message outside the built handover"));
    let message = queue_handover(
        &mut runtime,
        "handover:missing-context",
        "Original handover",
        fed,
    );
    runtime
        .host
        .session
        .carry_provider_tool_notices(&mut runtime.core, &message)
        .unwrap();
    runtime
        .host
        .session
        .note_fed(AgentModel::CodexSol, fed, "handover:missing-context")
        .unwrap();
    assert_eq!(
        runtime
            .host
            .session
            .roster
            .as_ref()
            .unwrap()
            .fed(AgentModel::CodexSol),
        fed
    );
}

fn update(id: u32, from: u32, key: Option<&str>) -> crate::question_routing::ParentMessage {
    crate::question_routing::ParentMessage {
        id: format!("{id:032x}"),
        from: format!("{from:032x}"),
        text: format!("Update {id}"),
        options: crate::question_routing::MessageOptions {
            delivery: crate::question_routing::MessageDelivery::Informational,
            progress_key: key.map(str::to_owned),
        },
    }
}

fn remember_source(runtime: &ChatHostRuntime, update: &crate::question_routing::ParentMessage) {
    let store = &runtime.host.session.ownership.store;
    let mut source = store
        .read_question_routing(&update.from)
        .unwrap()
        .unwrap_or_default();
    if !source
        .outgoing
        .iter()
        .any(|message| message.id == update.id)
    {
        source.outgoing.push(crate::question_routing::ChildMessage {
            id: update.id.clone(),
            chat: runtime.own_identity(),
            text: update.text.clone(),
            options: update.options.clone(),
        });
        store.write_question_routing(&update.from, &source).unwrap();
    }
}

fn queue_update(runtime: &mut ChatHostRuntime, update: &crate::question_routing::ParentMessage) {
    remember_source(runtime, update);

    let text = crate::question_routing::chat_message_text(
        update,
        &crate::chat_links::ChatLink::Parent,
        None,
    );
    runtime
        .host
        .session
        .queue_chat_update(&mut runtime.core, update, &text, None)
        .unwrap();
}

#[test]
fn informational_updates_batch_on_one_useful_input_and_survive_host_recovery() {
    let (_temporary, mut runtime) = fixture();
    for id in 1..=3 {
        queue_update(&mut runtime, &update(id, 100, None));
    }
    assert!(runtime
        .host
        .session
        .runner
        .as_ref()
        .unwrap()
        .pending
        .is_empty());
    assert_eq!(runtime.host.session.provider_tool_notices.len(), 3);
    assert!(!runtime.provider_queue_recovery_needed);
    relaunch(&mut runtime);
    let message = first_input(&mut runtime);
    assert_eq!(message.carried().len(), 3);
    let prompt = message.text();
    assert!(prompt.find("Continue the task").unwrap() < prompt.find("Update 1").unwrap());
    assert!(prompt.find("Update 1").unwrap() < prompt.find("Update 2").unwrap());
    assert!(prompt.find("Update 2").unwrap() < prompt.find("Update 3").unwrap());
    let saved = queued(&runtime);
    assert_eq!(
        saved.len(),
        1,
        "three updates take one useful turn, with no new outbox turn"
    );
    assert_eq!(saved[0].carried(), message.carried());
    assert!(runtime.host.session.provider_tool_notices.is_empty());
    // A crash after outbox transfer but before dispatch keeps each identity
    // on the input; relaunching cannot manufacture another notice or turn.
    relaunch(&mut runtime);
    assert!(runtime.host.session.provider_tool_notices.is_empty());
    assert_eq!(queued(&runtime), saved);
}

/// The terminal that prepared a chat keeps no outbox to withdraw an update
/// from, so its update is never retired as no longer pending: it joins the
/// next useful input like any other.
#[test]
fn a_terminal_preparers_update_joins_the_next_useful_input() {
    let (_temporary, mut runtime) = fixture();
    let store = runtime.host.session.ownership.store.clone();
    let preparer = crate::question_routing::TerminalPreparer::new(
        crate::question_routing::TerminalCli::Codex,
        "terminal-thread",
    );
    store
        .write_chat_terminal_preparer(&runtime.own_identity(), &preparer)
        .unwrap();
    let mut message = update(1, 0, None);
    message.from = preparer.sender.clone();
    let text = crate::question_routing::terminal_message_text(&message);
    runtime
        .host
        .session
        .queue_chat_update(&mut runtime.core, &message, &text, None)
        .unwrap();
    let input = first_input(&mut runtime);
    assert_eq!(input.carried().len(), 1, "{input:?}");
    assert!(input.text().contains("Update 1"));
    assert!(input
        .text()
        .contains("The terminal agent that prepared this chat writes to you"));
    assert!(runtime.host.session.provider_tool_notices.is_empty());
}

#[test]
fn progress_replacement_requires_the_same_sender_and_explicit_subject() {
    let (_temporary, mut runtime) = fixture();
    for message in [
        update(1, 100, Some("build")),
        update(2, 100, None), // a report never replaced by progress
        update(3, 101, Some("build")),
        update(4, 100, Some("review")),
        update(5, 100, Some("build")),
    ] {
        queue_update(&mut runtime, &message);
    }
    queue_update(&mut runtime, &update(5, 100, Some("build")));
    let notices = &runtime.host.session.provider_tool_notices;
    assert_eq!(
        notices
            .iter()
            .map(|notice| notice.update.as_ref().unwrap().text.as_str())
            .collect::<Vec<_>>(),
        ["Update 2", "Update 3", "Update 4", "Update 5"]
    );
    let saved = saved_log(&runtime);
    assert!(saved.messages.iter().any(|message| message.text.contains("Update 1") && message.text.contains("superseded")),
        "the replaced text and its source remain in durable history");
    let input = first_input(&mut runtime);
    assert!(!input.text().contains("Update 1"));
    assert_eq!(input.carried().len(), 4);
}

#[test]
fn bound_progress_cannot_be_replaced_and_later_arrivals_wait_for_the_next_input() {
    let (_temporary, mut runtime) = fixture();
    queue_update(&mut runtime, &update(1, 100, Some("build")));

    let fed = runtime.core.transcript_messages_total;
    let message = queue_handover(&mut runtime, "handover:useful", "Requested result", fed);
    let first = carry(&mut runtime, &message);
    queue_update(&mut runtime, &update(2, 100, Some("build")));
    let retry = carry(&mut runtime, &message);
    assert_eq!(
        first.text(),
        retry.text(),
        "a retry preserves its frozen batch"
    );
    assert!(!retry.text().contains("Update 2"));
}

#[test]
fn progress_replacement_keeps_the_nonreplaceable_link_introduction() {
    let (_temporary, mut runtime) = fixture();
    let first = update(1, 100, Some("build"));
    remember_source(&runtime, &first);
    runtime
        .host
        .session
        .queue_chat_update(
            &mut runtime.core,
            &first,
            "First progress",
            Some("The person linked these chats to coordinate this build."),
        )
        .unwrap();
    queue_update(&mut runtime, &update(2, 100, Some("build")));
    let input = first_input(&mut runtime);
    assert_eq!(input.carried().len(), 2);
    assert!(input.text().contains("person linked these chats"));
    assert!(input.text().contains("Update 2"));
    assert!(!input.text().contains("First progress"));
}

#[test]
fn informational_batches_are_bounded_and_the_remainder_waits_for_useful_input() {
    let (_temporary, mut runtime) = fixture();
    for id in 1..=7 {
        let mut message = update(id, 100, None);
        message.text.push_str(&"x".repeat(6000));
        queue_update(&mut runtime, &message);
    }
    let first = first_input(&mut runtime);
    assert_eq!(first.carried().len(), 5);
    assert_eq!(runtime.host.session.provider_tool_notices.len(), 2);
    assert!(
        !runtime.provider_queue_recovery_needed,
        "leftover updates do not request a model turn"
    );
    runtime
        .host
        .session
        .record_following_notices(&mut runtime.core, first.carried())
        .unwrap();
    clear_runner_pending(&mut runtime);
    clear_queued(&runtime);
    let next = PendingMessage::with_prompt_and_item(
        "Next requested input".into(),
        None,
        "user:next-useful".into(),
    );
    let second = queue_and_carry(&mut runtime, &next);
    assert_eq!(second.carried().len(), 2);
    assert!(second.text().find("Update 6").unwrap() < second.text().find("Update 7").unwrap());
    assert!(runtime.host.session.provider_tool_notices.is_empty());
}

#[test]
fn recovery_after_outbox_transfer_before_notice_retirement_does_not_repeat_updates() {
    let (_temporary, mut runtime) = fixture();
    queue_update(&mut runtime, &update(1, 100, None));
    let before = read_tools(&runtime);
    let carried = first_input(&mut runtime);
    // The outbox replacement committed, but the subsequent sidecar retirement
    // did not. Reconstruct exactly that crash state, then retry the input.
    write_tools(&runtime, &before);
    runtime.host.session.provider_tool_notices = before.notices;
    let replay = carry(&mut runtime, &carried);
    assert_eq!(replay, carried);
    assert_eq!(replay.carried().len(), 1);
    assert!(runtime.host.session.provider_tool_notices.is_empty());
}

#[test]
fn a_refusal_while_archived_cannot_deliver_the_old_update_after_restore() {
    let (_temporary, mut runtime) = fixture();
    let message = update(1, 100, None);
    queue_update(&mut runtime, &message);
    let store = runtime.host.session.ownership.store.clone();
    store
        .write_chat_archived(&runtime.own_identity(), true)
        .unwrap();
    // Routing refused the sender's still-pending copy after observing archive.
    let mut sender = store.read_question_routing(&message.from).unwrap().unwrap();
    sender.outgoing.clear();
    store
        .write_question_routing(&message.from, &sender)
        .unwrap();
    store
        .write_chat_archived(&runtime.own_identity(), false)
        .unwrap();
    let input = first_input(&mut runtime);
    assert!(input.carried().is_empty());
    assert!(!input.text().contains("Update 1"));
    assert!(runtime.host.session.provider_tool_notices.is_empty());
    let history = saved_log(&runtime);
    assert!(history
        .messages
        .iter()
        .any(|message| message.text.contains("Update 1") && message.text.contains("not sent")));
}

/// Switching Maintainer Mode never restarts a provider or notifies about lost tools, including when
/// pre-mode records listed those tools.
#[test]
fn switching_maintainer_mode_restarts_no_provider_and_names_no_tool() {
    let (_temporary, mut runtime) = fixture();
    let store = chat_store(&runtime).clone();
    let mut earlier = read_tools(&runtime);
    earlier
        .offered
        .tools
        .extend(crate::coordinator_tools::MAINTAINER_TOOL_NAMES.map(str::to_owned));
    earlier.offered.tools.sort();
    write_tools(&runtime, &earlier);
    launch_tools(&mut runtime);
    assert!(runtime.host.session.provider_tool_notices.is_empty());
    for on in [true, false] {
        runtime
            .host
            .session
            .provider_settings
            .set_maintainer_mode(on)
            .unwrap();
        assert_eq!(crate::maintainer_mode(&store.shared_state_directory), on);
        runtime.poll_subagent_limit();
        assert!(runtime.host.session.subagent_handoff.is_none());
        launch_tools(&mut runtime);
        assert!(runtime.host.session.provider_tool_notices.is_empty());
    }
}
