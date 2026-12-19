//! Hosted coordinator tests via the Codex double: switching into coordinator mode, press-free child
//! opening, and report delivery; see crate::coordination and frontend/children.rs.

use super::hosted::{
    await_message_taken, chat_with_an_open_worktree, codex_answer, codex_tool_record_path,
    open_the_worktree, picker_codex_model, projection, say_in_chat, select,
};
use super::*;
use crate::frontend::headless::hosted::streaming::{HostedTurnHold, StreamBoundary, StreamReceipt};
use crate::frontend::headless::HeadlessMutator;
use crate::{ChildGateMode, CoordinatorSetter, CoordinatorSetting};

/// How far the session's clock moves between two of the window's turns
/// while a test waits for a host.
const STEP: Duration = Duration::from_millis(500);

/// Max call length typed key-by-key by attempt; longer payloads are pasted because typing the
/// fleet's >80,000-char calls key-by-key cost more CPU than any other test while delivering the
/// same message.
const LONGEST_TYPED_CALL: usize = 4096;

/// Have the agent of `identity` call `tool` with `arguments`, as the person
/// asking it to, and answer what the Codex double recorded of the call once
/// the turn that made it is over.
fn attempt(
    headless: &mut HeadlessMutator,
    identity: &str,
    tool: &str,
    arguments: serde_json::Value,
) -> serde_json::Value {
    let path = codex_tool_record_path(headless, &format!("seeddesk-mutator-tool-{tool}"));
    let _ = fs::remove_file(&path);
    let index = headless.chat_index_of(identity);
    if headless.mutator.active_chat != Some(index) {
        select(headless, identity);
    }
    let text = format!("CallTool {tool} {arguments}");
    headless.focus();
    if text.len() <= LONGEST_TYPED_CALL {
        headless.type_text(&text);
    } else {
        headless.offer_selection(&[("text/plain;charset=utf-8", text.as_bytes())]);
        headless.ctrl_key(Keysym::v);
        headless.run_until("the pasted call to fill the message field", |headless| {
            headless.mutator.chats[index].chat.input.text() == text
        });
    }
    headless.press_key(Keysym::Return, None);
    await_message_taken(headless, identity, &text);
    let (watched, answer) = (identity.to_owned(), codex_answer(&text));
    headless.run_until_time_passes("the call's turn to be over", STEP, |headless| {
        fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
            .is_some()
            && projection(headless, &watched)
                .iter()
                .any(|(speaker, text)| *speaker == Speaker::Agent && *text == answer)
            && headless.mutator.chats.iter().any(|entry| {
                entry.identity() == watched
                    && (!entry.agent_is_running()
                    // A parked chat still has work, but its requesting turn is over.
                    || (tool == crate::coordinator_tools::CHILDREN_WAIT_TOOL
                        && entry.shared.landing_wait.as_ref().is_some_and(|wait| wait.parked)))
            })
    });
    serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap()
}

/// Open a hosted window with an idle merge manager and one Codex chat whose
/// worktree is open and switched into coordinator mode on the picker's first Codex model.
#[track_caller]
fn open_coordinator() -> (HeadlessMutator, String, AgentModel) {
    let mut headless = HeadlessMutator::open_hosted_with_providers();
    headless.report_idle_merge_manager();
    let (_, parent) = chat_with_an_open_worktree(&mut headless);
    let model = picker_codex_model();
    switch_coordinator_on(&mut headless, &parent, model);
    (headless, parent, model)
}

/// [`attempt`] a call the bridge passes on, and answer what it returned.
pub(super) fn call(
    headless: &mut HeadlessMutator,
    identity: &str,
    tool: &str,
    arguments: serde_json::Value,
) -> serde_json::Value {
    let document = attempt(headless, identity, tool, arguments);
    assert!(document.get("probe_error").is_none(), "{document}");
    document["tool_result"]["call"].clone()
}

#[test]
fn a_coordinator_starts_a_child_without_a_press_and_is_handed_its_report() {
    seeddesk_test_seal::seal_test!();
    let mut headless = HeadlessMutator::open_hosted_with_providers();
    headless.report_idle_merge_manager();
    let (_, parent) = chat_with_an_open_worktree(&mut headless);
    let store = headless.mutator.chat_store.clone();
    let model = picker_codex_model();

    // Before the person's switch the tool is not this chat's: the bridge
    // refuses the call without asking the host.
    let refused = attempt(
        &mut headless,
        &parent,
        crate::coordinator_tools::SPAWN_CHILD_TOOL,
        serde_json::json!({"title": "Smoke test", "opening": "Smoke", "model": model.context_key()}),
    );
    assert!(refused.get("probe_error").is_some(), "{refused}");
    assert!(store.coordinator_children(&parent).unwrap().is_empty());

    // Switching coordinator mode on forces a host whose provider lacked coordinator tools to stop
    // it so the next message starts one with them.
    store
        .write_coordinator_setting(
            &parent,
            &CoordinatorSetting {
                enabled: true,
                inherit_subagent_limits: false,
                allowed: [PickerChoice::Single(model).key().to_owned()].into(),
                set_by: CoordinatorSetter::Person,
            },
        )
        .unwrap();
    assert_eq!(
        crate::coordination::tool_roles(&store, &parent),
        crate::ToolRoles {
            quarantine: None,
            coordinator: true,
            child: false,
            maintainer: false,
        }
    );
    let (watched, mut turns) = (parent.clone(), 0);
    headless.run_until_time_passes(
        "the host to stop the provider started without the tools",
        STEP,
        |headless| {
            turns += 1;
            turns > 8
                && !has_codex_provider(headless, &watched)
                && matches!(store.read_subagent_handoff(&watched), Ok(None))
        },
    );
    let spawned = call(
        &mut headless,
        &parent,
        crate::coordinator_tools::SPAWN_CHILD_TOOL,
        serde_json::json!({"title": "Smoke test", "opening": "Smoke", "model": model.context_key()}),
    );
    assert_eq!(spawned["is_error"], false, "{spawned}");
    let child = spawned["structured"]["chat"]
        .as_str()
        .expect("the child's identity")
        .to_owned();
    let setting = store.read_child_setting(&child).unwrap().unwrap();
    assert_eq!(setting.parent, parent);
    assert_eq!(setting.gate_mode, ChildGateMode::NoGates);

    let watched = child.clone();
    headless.run_until_time_passes(
        "the child's agent to answer its opening",
        STEP,
        |headless| {
            headless
                .mutator
                .chats
                .iter()
                .any(|entry| entry.identity() == watched && entry.chat.has_agent_input_ever)
                && projection(headless, &watched)
                    .iter()
                    .any(|(speaker, text)| *speaker == Speaker::Agent && text.contains("Smoke"))
        },
    );
    assert!(store
        .read_child_start(&child)
        .is_ok_and(|claimed| matches!(claimed, Some(crate::ChildStartClaim::Obligation(record)) if record.state == crate::ChildStartState::Settled)));
    // The chat list names the child by the title its coordinator gave it,
    // never by the introduction its opening starts with.
    assert_eq!(store.read_chat_name(&child).as_deref(), Some("Smoke test"));
    let watched = child.clone();
    headless.run_until_time_passes(
        "the window to list the child by its title",
        STEP,
        |headless| {
            headless
                .mutator
                .chats
                .iter()
                .any(|entry| entry.identity() == watched && entry.chat.title() == "Smoke test")
        },
    );

    let index = select(&mut headless, &child);
    open_the_worktree(&mut headless, index);
    let worktree = headless.mutator.chats[index].shared.worktree.clone();
    run_git(
        &worktree,
        &["commit", "-q", "--allow-empty", "-m", "The child's work."],
    );
    let work = test_git_stdout(&worktree, &["rev-parse", "HEAD"])
        .unwrap()
        .trim()
        .to_owned();
    let reported = call(
        &mut headless,
        &child,
        crate::coordinator_tools::REPORT_TOOL,
        serde_json::json!({"commit": work, "summary": "The smoke test is done."}),
    );
    assert_eq!(reported["is_error"], false, "{reported}");
    assert_eq!(reported["structured"]["accepted"], false, "{reported}");

    let (watched, commit) = (parent.clone(), work.clone());
    headless.run_until_time_passes(
        "the coordinator to be handed the report",
        STEP,
        |headless| {
            projection(headless, &watched)
                .iter()
                .any(|(speaker, text)| {
                    *speaker == Speaker::Instruction
                        && text.contains("The smoke test is done.")
                        && text.contains(&commit)
                })
        },
    );
}

/// The person switches `parent` into coordinator mode allowing `model`, and
/// the host stops the provider it started without the coordinator's tools.
fn switch_coordinator_on(headless: &mut HeadlessMutator, parent: &str, model: AgentModel) {
    let store = headless.mutator.chat_store.clone();
    store
        .write_coordinator_setting(
            parent,
            &CoordinatorSetting {
                enabled: true,
                inherit_subagent_limits: false,
                allowed: [PickerChoice::Single(model).key().to_owned()].into(),
                set_by: CoordinatorSetter::Person,
            },
        )
        .unwrap();
    let (watched, mut turns) = (parent.to_owned(), 0);
    headless.run_until_time_passes(
        "the host to stop the provider started without the tools",
        STEP,
        |headless| {
            turns += 1;
            turns > 8
                && !has_codex_provider(headless, &watched)
                && matches!(store.read_subagent_handoff(&watched), Ok(None))
        },
    );
}

fn spawn_answered_child(headless: &mut HeadlessMutator, parent: &str, model: AgentModel) -> String {
    let spawned = call(
        headless,
        parent,
        crate::coordinator_tools::SPAWN_CHILD_TOOL,
        serde_json::json!({"title": "Smoke test", "opening": "Smoke", "model": model.context_key()}),
    );
    assert_eq!(spawned["is_error"], false, "{spawned}");
    let child = spawned["structured"]["chat"]
        .as_str()
        .expect("the child's identity")
        .to_owned();
    let watched = child.clone();
    headless.run_until_time_passes(
        "the child's agent to answer its opening",
        STEP,
        |headless| {
            projection(headless, &watched)
                .iter()
                .any(|(speaker, text)| *speaker == Speaker::Agent && text.contains("Smoke"))
        },
    );
    child
}

/// Coordinator messages leave a child in its coordinator's hands, but the person's first message
/// takes it over permanently: the coordinator is told once and its archive/gate-mode calls are
/// refused.
#[test]
fn the_person_writing_into_a_child_takes_it_from_its_coordinator() {
    seeddesk_test_seal::seal_test!();
    let (mut headless, parent, model) = open_coordinator();
    let store = headless.mutator.chat_store.clone();
    let child = spawn_answered_child(&mut headless, &parent, model);
    let record = |store: &crate::ChatStore| store.read_child_setting(&child).unwrap().unwrap();
    assert_eq!(
        record(&store).taken_over,
        None,
        "the opening is the coordinator's"
    );

    let messaged = call(
        &mut headless,
        &parent,
        crate::question_routing::MESSAGE_CHAT_TOOL,
        serde_json::json!({"chat": child, "text": "Use the newer grammar."}),
    );
    assert_eq!(messaged["is_error"], false, "{messaged}");
    let watched = child.clone();
    headless.run_until_time_passes(
        "the coordinator's message to reach the child",
        STEP,
        |headless| {
            projection(headless, &watched)
                .iter()
                .any(|(_, text)| text.contains("Use the newer grammar."))
        },
    );
    assert_eq!(
        record(&store).taken_over,
        None,
        "a message from the coordinator takes nothing over"
    );

    say_in_chat(&mut headless, &child, "I'll take the parser from here.");
    let watched = store.clone();
    headless.run_until_time_passes("the takeover to be recorded", STEP, |_| {
        record(&watched).taken_over.is_some()
    });

    let told = |headless: &HeadlessMutator| {
        projection(headless, &parent)
            .iter()
            .filter(|(speaker, text)| {
                *speaker == Speaker::Instruction
                    && text.contains("The person wrote into")
                    && text.contains(&child)
            })
            .count()
    };
    headless.run_until_time_passes("the coordinator to be told", STEP, |headless| {
        told(headless) == 1 && record(&store).takeover_told
    });

    for (tool, arguments) in [
        (
            crate::coordinator_tools::ARCHIVE_CHILD_TOOL,
            serde_json::json!({"chat": child}),
        ),
        (
            crate::coordinator_tools::SET_CHILD_GATE_MODE_TOOL,
            serde_json::json!({"chat": child, "gate_mode": "mandatory"}),
        ),
    ] {
        let refused = call(&mut headless, &parent, tool, arguments);
        assert_eq!(refused["is_error"], true, "{tool}: {refused}");
        assert!(
            refused
                .to_string()
                .contains("took it out of this chat's control"),
            "{tool}: {refused}"
        );
    }
    let setting = record(&store);
    assert!(!setting.archive_requested);
    assert_eq!(setting.gate_mode, ChildGateMode::NoGates);
    assert_eq!(told(&headless), 1, "the coordinator is told once");
}

/// Hold the child's follow-up turn open at the provider so a wait can observe its news; its rest
/// after its opening is never news to a wait regardless of session clock advances.
fn keep_child_working_after_its_report(
    headless: &mut HeadlessMutator,
    parent: &str,
    model: AgentModel,
) -> (String, HostedTurnHold, StreamReceipt) {
    let child = spawn_answered_child(headless, parent, model);
    let store = headless.mutator.chat_store.clone();
    let parent_index = headless.chat_index_of(parent);
    let commit = test_git_stdout(
        &headless.mutator.chats[parent_index].shared.worktree,
        &["rev-parse", "HEAD"],
    )
    .unwrap()
    .trim()
    .to_owned();
    store
        .change_child_setting(&child, |setting| {
            setting.keep_after_integration = true;
            setting.acknowledged = Some(1);
        })
        .unwrap();
    store
        .write_child_report(
            &child,
            &crate::ChildReport {
                evidence_manifest: None,
                mode: crate::ChildReportMode::Implementation,
                interim: false,
                reviewed_revision: None,
                repositories: Vec::new(),
                commit: Some(commit),
                summary: "Earlier work.".to_owned(),
                verified: String::new(),
                open_risks: String::new(),
                accepted: false,
                reported_unix_ms: 1,
            },
        )
        .unwrap();
    // The coordinator was handed that final report.
    store
        .change_child_setting(&child, |setting| {
            setting.acknowledged = Some(1);
            setting.rest_told = true;
        })
        .unwrap();

    // The child's opening was its first turn; its coordinator's follow-up
    // starts its second, which the provider holds once it accepted it.
    let mut hold = headless.hosted().hold_codex_turn(&child, 2);
    let messaged = call(
        headless,
        parent,
        crate::question_routing::MESSAGE_CHAT_TOOL,
        serde_json::json!({"chat": child, "text": "Carry on with the next part."}),
    );
    assert_eq!(messaged["is_error"], false, "{messaged}");
    let accepted = hold.wait_at(headless, StreamBoundary::TurnAccepted);
    let child_index = headless.chat_index_of(&child);
    headless.run_until("the window to see the child's held turn", |headless| {
        headless.mutator.chats[child_index].agent_is_running()
    });
    assert!(
        !store.read_child_setting(&child).unwrap().unwrap().rest_told,
        "the follow-up lets the child bring news again"
    );
    (child, hold, accepted)
}

fn finish_held_turn(
    headless: &mut HeadlessMutator,
    mut hold: HostedTurnHold,
    accepted: StreamReceipt,
) {
    hold.release(headless, &accepted).unwrap();
    let chunk = hold.wait_at(headless, StreamBoundary::FirstChunk);
    hold.release(headless, &chunk).unwrap();
    let completed = hold.wait_at(headless, StreamBoundary::CompletionPending);
    hold.release(headless, &completed).unwrap();
}

#[test]
fn a_hosted_coordinator_wait_hands_the_report_in_one_wake() {
    seeddesk_test_seal::seal_test!();
    let (mut headless, parent, model) = open_coordinator();
    let (child, hold, accepted) =
        keep_child_working_after_its_report(&mut headless, &parent, model);
    let parked = call(
        &mut headless,
        &parent,
        crate::coordinator_tools::CHILDREN_WAIT_TOOL,
        serde_json::json!({}),
    );
    assert_eq!(parked["structured"]["parked"], true, "{parked}");
    let store = headless.mutator.chat_store.clone();
    let mut report = store.read_child_report(&child).unwrap().unwrap();
    report.summary = "New report carried by the wait.".to_owned();
    report.verified = "Checked the report path.".to_owned();
    report.open_risks = "Parent acceptance remains.".to_owned();
    report.reported_unix_ms = 2;
    // The child reports while it still works on its follow-up, as its agent
    // calls the report tool during a turn.
    store.write_child_report(&child, &report).unwrap();
    let watched = parent.clone();
    headless.run_until_time_passes(
        "one report wake to reach the coordinator",
        STEP,
        |headless| {
            projection(headless, &watched)
                .iter()
                .any(|(speaker, text)| {
                    *speaker == Speaker::Instruction
                        && text.contains("New report carried by the wait.")
                })
                && store
                    .read_child_setting(&child)
                    .unwrap()
                    .unwrap()
                    .acknowledged
                    == Some(2)
        },
    );
    let messages = projection(&headless, &parent);
    let reports: Vec<_> = messages
        .iter()
        .filter(|(speaker, text)| {
            *speaker == Speaker::Instruction && text.contains("New report carried by the wait.")
        })
        .collect();
    assert_eq!(reports.len(), 1, "{messages:?}");
    assert!(
        reports[0].1.contains("Children:")
            && reports[0].1.contains("Checked the report path.")
            && reports[0].1.contains("Parent acceptance remains."),
        "{}",
        reports[0].1
    );
    assert!(!reports[0].1.contains("Earlier work."));
    finish_held_turn(&mut headless, hold, accepted);
}
