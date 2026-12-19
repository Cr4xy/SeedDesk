use super::finish::{
    self, EarlierFact, FinishFacts, FlakeFact, GateFact, OfferFact, ReportFact, StepState,
};
use super::tools::{
    parse_read, parse_response_view, parse_update, read_schema, update_schema, PlanView,
};
use super::*;
use crate::ChildGateMode;
use serde_json::{json, Value};

const CHILD: &str = "0123456789abcdef0123456789abcdef";
const STRANGER: &str = "fedcba9876543210fedcba9876543210";
const COMMIT: &str = "1111111111111111111111111111111111111111";
const ELSEWHERE: &str = "2222222222222222222222222222222222222222";

fn checked(now: u64) -> Checked<'static> {
    Checked {
        now_unix_ms: now,
        is_own_child: &|chat| chat == CHILD,
        is_on_branch: &|commit| commit == COMMIT,
    }
}

fn update(arguments: Value) -> PlanUpdate {
    parse_update(&arguments).unwrap()
}

fn apply(plan: &Plan, arguments: Value, now: u64) -> Result<(Plan, PlanChanges)> {
    plan.apply(&update(arguments), &checked(now))
}

#[track_caller]
fn apply_ok(plan: &Plan, arguments: Value, now: u64) -> (Plan, PlanChanges) {
    apply(plan, arguments, now).unwrap()
}

fn child_view(standing: ChildStanding) -> ChildView {
    ChildView {
        standing,
        taken_over: false,
        reported_unix_ms: None,
        plan: None,
    }
}

fn child_lookup(standing: ChildStanding) -> impl Fn(&str) -> Option<ChildView> {
    move |chat| (chat == CHILD).then(|| child_view(standing.clone()))
}

fn no_children(_: &str) -> Option<ChildView> {
    None
}

fn clock(at: u64) -> String {
    format!("t{at}")
}

fn context(child: &dyn Fn(&str) -> Option<ChildView>) -> render::Context<'_> {
    render::Context {
        child,
        clock: &clock,
    }
}

fn first_plan() -> Plan {
    apply(
        &Plan::new(1),
        json!({
            "title": "Plan tools for Mutator chats",
            "sections": [
                {"title": "Research", "items": [
                    {"title": "Read AGENTS.md completely", "status": "done"},
                    {"title": "Map the tool route", "detail": "From the bridge to the host."}
                ]},
                {"title": "Build", "kind": "wave", "after": "A", "items": [
                    {"title": "Write the store"},
                    {"title": "Draw the card", "depends_on": ["B1"]}
                ]}
            ]
        }),
        10,
    )
    .unwrap()
    .0
}

#[test]
fn the_host_names_sections_by_letter_and_items_by_section_and_number() {
    assert_eq!(section_name(0), "A");
    assert_eq!(section_name(25), "Z");
    assert_eq!(section_name(26), "AA");
    assert_eq!(section_name(27), "AB");
    assert_eq!(section_name(51), "AZ");
    let plan = first_plan();
    let names = plan
        .items()
        .map(|(section, item)| format!("{}:{}", section.id, item.id))
        .collect::<Vec<_>>();
    assert_eq!(names, ["A:A1", "A:A2", "B:B1", "B:B2"]);
    assert_eq!(plan.sections[1].kind, SectionKind::Wave);
    assert_eq!(plan.sections[1].after.as_deref(), Some("A"));
    assert_eq!(plan.item("b2").unwrap().depends_on, ["B1"]);
    assert_eq!(plan.title, "Plan tools for Mutator chats");
    plan.validate().unwrap();
}

#[test]
fn a_name_is_never_handed_out_twice_and_survives_a_move() {
    let plan = first_plan();
    let (plan, changed) = apply_ok(
        &plan,
        json!({
            "add": [{"section": "A", "title": "Read the coordinator docs", "after": "A1"}],
            "move": [{"id": "B2", "section": "A", "before": "A1"}]
        }),
        20,
    );
    assert_eq!(changed.messages, ["Added A3.", "Moved B2 into section A."]);
    let order = plan.sections[0]
        .items
        .iter()
        .map(|item| item.id.as_str())
        .collect::<Vec<_>>();
    assert_eq!(order, ["B2", "A1", "A3", "A2"]);
    // B's next item is B3, though B now holds only B1: B2 lives on in A.
    let (plan, _) = apply_ok(
        &plan,
        json!({"add": [{"section": "b", "title": "Wire the sidebar"}]}),
        30,
    );
    assert!(plan.item("B3").is_some());
    plan.validate().unwrap();
}

#[test]
fn ticks_record_their_moments_and_one_call_cannot_say_two_things() {
    let plan = first_plan();
    let (plan, changed) = apply(&plan, json!({"done": ["A2"], "start": ["b1"]}), 40).unwrap();
    assert_eq!(changed.messages, ["Started B1.", "Done: A2."]);
    let item = plan.item("B1").unwrap();
    assert_eq!(item.status, Status::Doing);
    assert_eq!(item.changed_unix_ms, 40);
    assert_eq!(
        item.history
            .iter()
            .map(|change| change.status)
            .collect::<Vec<_>>(),
        [Status::Todo, Status::Doing]
    );
    // Ticking again changes nothing a reader would see as new.
    let (again, _) = apply(&plan, json!({"done": ["A2"]}), 50).unwrap();
    assert_eq!(again.item("A2").unwrap().history.len(), 2);
    assert_eq!(again.item("A2").unwrap().changed_unix_ms, 40);
    let error = apply(&plan, json!({"done": ["B1"], "start": ["B1"]}), 60)
        .unwrap_err()
        .to_string();
    assert!(error.contains("more than one status change"), "{error}");
}

#[test]
fn a_refused_update_names_why_and_leaves_nothing_half_done() {
    let plan = first_plan();
    for (arguments, words) in [
        (json!({"done": ["B9"]}), "there is no item B9"),
        (
            json!({"add": [{"section": "C", "title": "x"}]}),
            "there is no section C",
        ),
        (
            json!({"block": [{"id": "B1", "reason": " "}]}),
            "say why B1 is blocked",
        ),
        (json!({"title": "two\nlines"}), "one line"),
        (
            json!({"add": [{"section": "A", "title": "x".repeat(MAX_TITLE_BYTES + 1)}]}),
            "at most",
        ),
        (
            json!({"add": [{"section": "A", "title": "x", "after": "B1"}]}),
            "no item B1 in section A",
        ),
        (
            json!({"edit": [{"id": "B1", "depends_on": ["B1"]}]}),
            "cannot depend on itself",
        ),
        (json!({}), "changed nothing"),
    ] {
        let error = format!("{:#}", apply(&plan, arguments.clone(), 70).unwrap_err());
        assert!(error.contains(words), "{arguments}: {error}");
    }
    assert!(apply(
        &plan,
        json!({"add": [{"section": "A", "title": "fine"}], "done": ["Z1"]}),
        80
    )
    .is_err());
    assert_eq!(plan, first_plan());
}

#[test]
fn only_a_commit_on_the_branch_counts_as_evidence() {
    let plan = first_plan();
    let error = apply(
        &plan,
        json!({"evidence": [{"id": "B1", "commit": ELSEWHERE}]}),
        90,
    )
    .unwrap_err()
    .to_string();
    assert!(error.contains("not on this chat's branch"), "{error}");
    let (plan, _) = apply(
        &plan,
        json!({"done": ["B1"], "evidence": [{"id": "B1", "evidence": "The store test passes.", "commit": COMMIT}]}),
        100,
    )
    .unwrap();
    let item = plan.item("B1").unwrap();
    assert_eq!(item.status, Status::Done);
    assert_eq!(item.commit.as_deref(), Some(COMMIT));
    assert_eq!(item.note, "The store test passes.");
    // Reopening takes the evidence away with the tick.
    let (plan, _) = apply(&plan, json!({"reopen": ["B1"]}), 110).unwrap();
    assert_eq!(plan.item("B1").unwrap().commit, None);
}

#[test]
fn an_item_bound_to_a_child_follows_that_child() {
    let plan = first_plan();
    let error = format!(
        "{:#}",
        apply(
            &plan,
            json!({"edit": [{"id": "B2", "child": STRANGER}]}),
            120
        )
        .unwrap_err()
    );
    assert!(error.contains("not a chat this chat started"), "{error}");
    let (plan, _) = apply_ok(&plan, json!({"edit": [{"id": "B2", "child": CHILD}]}), 130);
    let item = plan.item("B2").unwrap();
    assert_eq!(item.child.as_deref(), Some(CHILD));
    for (standing, status) in [
        (ChildStanding::Working, Status::Doing),
        (ChildStanding::Reported, Status::Doing),
        (ChildStanding::Merged, Status::Done),
        (ChildStanding::Landed, Status::Done),
        (ChildStanding::Reviewed, Status::Done),
        (ChildStanding::ArchivedUnmerged, Status::Blocked),
        (ChildStanding::Unknown, Status::Todo),
    ] {
        assert_eq!(effective_status(item, Some(&child_view(standing))), status);
    }
    // The agent's own block or drop stands over the child's record.
    let (dropped, _) = apply_ok(
        &plan,
        json!({"drop": [{"id": "B2", "reason": "Folded into B1."}]}),
        140,
    );
    assert_eq!(
        effective_status(
            dropped.item("B2").unwrap(),
            Some(&child_view(ChildStanding::Working))
        ),
        Status::Dropped
    );
    let (unbound, _) = apply_ok(&plan, json!({"edit": [{"id": "B2", "child": ""}]}), 150);
    assert_eq!(unbound.item("B2").unwrap().child, None);
}

#[test]
fn the_summary_counts_what_is_not_dropped_and_names_the_current_item() {
    let plan = first_plan();
    let summary = plan.summary(&no_children);
    assert_eq!((summary.done, summary.total, summary.blocked), (1, 4, 0));
    assert_eq!(summary.line(), "1/4 · next A2 Map the tool route");
    let (plan, _) = apply(
        &plan,
        json!({"start": ["B1"], "drop": [{"id": "A2", "reason": "Already known."}],
               "block": [{"id": "B2", "reason": "Waiting on the person."}]}),
        160,
    )
    .unwrap();
    let summary = plan.summary(&no_children);
    assert_eq!(summary.line(), "1/3 · now B1 Write the store · 1 blocked");
    let (plan, _) = apply(&plan, json!({"done": ["B1", "B2"]}), 170).unwrap();
    assert_eq!(plan.summary(&no_children).line(), "3/3 · all done");
}

#[test]
fn the_record_round_trips_and_refuses_another_format() {
    let plan = first_plan();
    let bytes = serde_json::to_vec(&plan).unwrap();
    let read: Plan = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(read, plan);
    let mut other = plan;
    other.schema = PLAN_SCHEMA + 1;
    assert!(other.validate().is_err());
    assert!(serde_json::from_value::<Plan>(json!({"schema": 1, "surprise": true})).is_err());
}

#[test]
fn arguments_are_read_strictly_with_the_shortcuts_agents_reach_for() {
    let update = update(json!({
        "done": ["A1", "A2"],
        "evidence": [{"id": "a2", "evidence": "Ran it.", "commit": COMMIT}],
        "edit": [{"id": "B", "after": ""}]
    }));
    // A2 named twice is one tick, with its evidence.
    assert_eq!(update.done.len(), 2);
    assert_eq!(update.done[1].note, "Ran it.");
    assert_eq!(update.edit[0].after, Some(None));
    assert_eq!(
        update.evidence_commits().into_iter().collect::<Vec<_>>(),
        [COMMIT]
    );
    for (arguments, words) in [
        (json!({"finish": ["A1"]}), "not finish"),
        (json!({"done": "A1"}), "must be a list"),
        (json!({"done": [1]}), "name such as B2"),
        (json!({"block": [{"id": "A1"}]}), "needs reason"),
        (json!({"add": [{"title": "x"}]}), "needs section"),
        (
            json!({"add": [{"section": "A", "title": "x", "after": "A1", "before": "A2"}]}),
            "not both",
        ),
        (
            json!({"sections": [{"title": "x", "kind": "sprint"}]}),
            "phase or wave",
        ),
        (
            json!({"sections": [{"title": "x", "items": [{"title": "y", "status": "blocked"}]}]}),
            "todo, doing or done",
        ),
    ] {
        let error = format!("{:#}", parse_update(&arguments).unwrap_err());
        assert!(error.contains(words), "{arguments}: {error}");
    }
    assert_eq!(parse_read(&json!({})).unwrap().view, PlanView::Full);
    assert!(parse_read(&json!({"view": "item"})).is_err());
    assert!(parse_read(&json!({"item": "B2"})).is_err());
    assert!(parse_read(&json!({"chat": "nobody"})).is_err());
    let read = parse_read(&json!({"view": "item", "item": "B2", "chat": CHILD})).unwrap();
    assert_eq!(
        (read.view, read.item.as_deref()),
        (PlanView::Item, Some("B2"))
    );
}

#[test]
fn the_schemas_are_closed_objects_without_unions() {
    fn closed(schema: &Value, path: &str) {
        for union in ["oneOf", "anyOf", "allOf"] {
            assert!(schema.get(union).is_none(), "{path} uses {union}");
        }
        if schema["type"] == "object" {
            assert_eq!(schema["additionalProperties"], json!(false), "{path}");
        }
        if let Some(properties) = schema["properties"].as_object() {
            for (name, property) in properties {
                closed(property, &format!("{path}.{name}"));
            }
        }
        if let Some(items) = schema.get("items") {
            closed(items, &format!("{path}[]"));
        }
    }
    closed(&update_schema(), "plan_update");
    assert_eq!(
        update_schema()["properties"]["response_view"]["enum"],
        json!(["receipt", "remaining", "summary", "full"])
    );
    assert_eq!(
        update_schema()["properties"]["response_view"]["default"],
        "receipt"
    );
    closed(&read_schema(), "plan_read");
}

#[test]
fn the_full_view_ticks_every_item_and_the_remaining_view_hands_on_only_what_is_left() {
    let (plan, _) = apply_ok(
        &first_plan(),
        json!({"start": ["B1"], "edit": [{"id": "B2", "child": CHILD}],
               "evidence": [{"id": "A2", "commit": COMMIT}]}),
        200,
    );
    let working = child_lookup(ChildStanding::Reported);
    let full = render::full(&plan, &context(&working));
    assert!(
        full.starts_with("Plan: Plan tools for Mutator chats — 2/4 · now B1 Write the store"),
        "{full}"
    );
    assert!(
        full.contains("B Build (wave, after A) — 0/2 done"),
        "{full}"
    );
    assert!(
        full.contains("[x] A2 Map the tool route ✓ 111111111111"),
        "{full}"
    );
    assert!(
        full.contains("[>] B1 Write the store  (since t200)"),
        "{full}"
    );
    assert!(
        full.contains(&format!(
            "[>] B2 Draw the card  (needs B1) → chat {CHILD} (reported, waiting to be merged)"
        )),
        "{full}"
    );
    let remaining = render::remaining(&plan, &context(&working));
    assert!(
        !remaining.contains("A1") && !remaining.contains("A2"),
        "{remaining}"
    );
    assert!(
        remaining.contains("- B1 Write the store [in progress]"),
        "{remaining}"
    );
    assert!(
        remaining.contains(&format!(
            "- B2 Draw the card [in progress] (needs B1) (chat {CHILD})"
        )),
        "{remaining}"
    );
    let (finished, _) = apply(&plan, json!({"done": ["B1", "B2"]}), 210).unwrap();
    assert!(render::remaining(&finished, &context(&no_children)).contains("Nothing is left"));
    let item = render::item(&plan, "a2", &context(&no_children)).unwrap();
    assert!(
        item.contains("Detail:\n  From the bridge to the host."),
        "{item}"
    );
    assert!(item.contains(&format!("Commit: {COMMIT}")), "{item}");
    assert!(item.contains("History:\n  t10 todo\n  t200 done"), "{item}");
    assert!(render::item(&plan, "Q1", &context(&no_children)).is_err());
    let summary = render::summary(&plan, &context(&working));
    assert!(
        summary.contains("A Research 2/2 · B Build 0/2"),
        "{summary}"
    );
    assert!(render::full(&Plan::new(0), &context(&no_children)).contains("no plan yet"));
}

#[test]
fn structured_plan_views_preserve_content_and_follow_child_status() {
    let detail = "Keep the latest detail.\nHand this instruction on in full.";
    let evidence = "Checked both replies.\nKept the complete evidence.";
    let (plan, _) = apply_ok(
        &first_plan(),
        json!({
            "edit": [{"id": "B1", "detail": detail}, {"id": "B2", "child": CHILD}],
            "evidence": [{"id": "A2", "evidence": evidence, "commit": COMMIT}],
            "block": [{"id": "B1", "reason": "The prerequisite is unavailable."}]
        }),
        200,
    );
    let merged = child_lookup(ChildStanding::Merged);
    let context = context(&merged);
    let full = render::content(&plan, PlanView::Full, None, &context).unwrap();
    assert_eq!(full["done"], 3);
    assert_eq!(full["sections"][1]["kind"], "wave");
    assert_eq!(full["sections"][1]["after"], "A");
    assert_eq!(full["sections"][1]["items"][1]["status"], "done");
    assert_eq!(full["sections"][1]["items"][1]["child"], CHILD);
    assert_eq!(full["sections"][0]["items"][1]["evidence"], evidence);
    assert_eq!(full["sections"][0]["items"][1]["commit"], COMMIT);
    let remaining = render::content(&plan, PlanView::Remaining, None, &context).unwrap();
    assert_eq!(remaining["sections"].as_array().unwrap().len(), 1);
    let open = remaining["sections"][0]["items"].as_array().unwrap();
    assert_eq!(open.len(), 1);
    assert_eq!(open[0]["id"], "B1");
    assert_eq!(open[0]["detail"], detail);
    assert_eq!(open[0]["status"], "blocked");
    assert_eq!(open[0]["reason"], "The prerequisite is unavailable.");
    let item = render::content(&plan, PlanView::Item, Some("a2"), &context).unwrap();
    assert_eq!(item["section"]["id"], "A");
    assert_eq!(item["item"]["history"][1]["note"], evidence);
    assert!(render::item(&plan, "A2", &context)
        .unwrap()
        .contains(&format!("t200 done: {evidence}")));
    assert!(render::full(&plan, &context).contains("Hand this instruction on in full."));
    assert!(render::full(&plan, &context).contains(evidence));
    let summary = render::content(&plan, PlanView::Summary, None, &context).unwrap();
    assert_eq!(summary["sections"][1]["done"], 1);
    assert_eq!(summary["sections"][1]["total"], 2);
    assert!(summary["sections"][1].get("items").is_none());
    assert!(render::content(&plan, PlanView::Item, Some("Z1"), &context).is_err());
    assert!(render::content(&plan, PlanView::Item, None, &context).is_err());
    let (done, _) = apply(&plan, json!({"done": ["B1"]}), 210).unwrap();
    assert_eq!(
        render::content(&done, PlanView::Remaining, None, &context).unwrap()["sections"],
        json!([])
    );
}

#[test]
fn mutation_receipts_stay_bounded_while_readers_retain_completed_details() {
    let detail = "Retained completed instruction. "
        .repeat(64)
        .trim()
        .to_owned();
    let note = "Retained evidence. ".repeat(24).trim().to_owned();
    let mut plan = Plan::new(1);
    for section in 0..3 {
        let items = (0..100)
            .map(|_| {
                json!({
                    "title": "Review the retained completed instruction", "detail": detail,
                    "status": "done"
                })
            })
            .collect::<Vec<_>>();
        plan = apply(
            &plan,
            json!({"sections": [{"title": "Review completed work", "items": items}]}),
            2,
        )
        .unwrap()
        .0;
        let evidence = (1..=100)
            .map(|i| {
                json!({
                    "id": format!("{}{i}", section_name(section)), "evidence": note,
                    "commit": COMMIT
                })
            })
            .collect::<Vec<_>>();
        plan = apply(&plan, json!({"evidence": evidence}), 2).unwrap().0;
    }
    plan = apply(&plan, json!({"reopen": ["C100"]}), 2).unwrap().0;
    let revision = plan.revision;
    let (edited, changes) = apply(
        &plan,
        json!({"edit": [{"id": "C100", "detail": "Finish the live work."}]}),
        2,
    )
    .unwrap();
    assert_eq!(edited.revision, revision + 1); // Same timestamp, distinct revision.
    let context = context(&no_children);
    let (text, receipt) = render::mutation(Some(&edited), Ok(&changes), None, &context).unwrap();
    assert_eq!(
        receipt["changed_ids"],
        json!({"sections": ["C"], "items": ["C100"], "title": false})
    );
    assert_eq!(receipt["done"], 299);
    assert_eq!(receipt["total"], 300);
    assert_eq!(receipt["current"]["id"], "C100");
    assert!(receipt.get("sections").is_none());
    assert!(receipt["refusal"].is_null());
    let wire =
        crate::vm_bridge::VmPortalReply::new(crate::vm_bridge::VmPortalOutcome::Ok, text, receipt)
            .tool_result();
    assert!(serde_json::to_vec(&wire).unwrap().len() < 4096);
    assert!(!wire.to_string().contains("Retained completed instruction"));

    let error = apply(&edited, json!({"done": ["C100"], "evidence": [{"id": "A1", "evidence": "x".repeat(MAX_NOTE_BYTES + 1)}]}), 2).unwrap_err();
    let (_, refused) =
        render::mutation(Some(&edited), Err(&format!("{error:#}")), None, &context).unwrap();
    assert_eq!(refused["applied"], false);
    assert_eq!(refused["revision"], revision + 1);
    assert_eq!(refused["changed"], json!([]));
    assert_eq!(refused["change_count"], 0);
    assert!(refused["refusal"]["reason"]
        .as_str()
        .unwrap()
        .contains("512 bytes"));
    assert!(refused.to_string().len() < 2048);
    let refused_wire = crate::vm_bridge::VmPortalReply::new(
        crate::vm_bridge::VmPortalOutcome::Refused,
        refused["text"].as_str().unwrap(),
        refused.clone(),
    )
    .tool_result();
    assert_eq!(refused_wire["isError"], true);
    assert_eq!(refused_wire["structuredContent"]["outcome"], "refused");
    assert!(serde_json::to_vec(&refused_wire).unwrap().len() < 4096);
    assert_eq!(edited.item("C100").unwrap().status, Status::Todo);

    for view in [PlanView::Remaining, PlanView::Summary, PlanView::Full] {
        let (text, response) =
            render::mutation(Some(&edited), Ok(&changes), Some(view), &context).unwrap();
        assert_eq!(response["view"], view.key());
        assert_eq!(response["revision"], revision + 1);
        assert!(text.len() < 512); // No second prose rendering of the requested view.
        let items = response["sections"][0].get("items");
        match view {
            PlanView::Remaining => assert_eq!(items.unwrap()[0]["detail"], "Finish the live work."),
            PlanView::Summary => assert!(items.is_none()),
            PlanView::Full => {
                assert_eq!(items.unwrap()[0]["detail"], detail);
                assert_eq!(items.unwrap()[0]["history"][1]["note"], note);
            }
            PlanView::Item => unreachable!(),
        }
    }
    let full = render::content(&edited, PlanView::Full, None, &context).unwrap();
    assert_eq!(full["sections"][2]["items"][98]["detail"], detail);
    assert_eq!(full["sections"][0]["items"][0]["evidence"], note);
    assert_eq!(full["sections"][0]["items"][0]["commit"], COMMIT);
    assert!(render::full(&edited, &context).contains(&detail));
    assert!(render::item(&edited, "A1", &context)
        .unwrap()
        .contains(&note));
}

#[test]
fn receipt_options_and_revisions_are_strict_and_backwards_compatible() {
    assert_eq!(parse_response_view(&json!({})).unwrap(), None);
    assert_eq!(
        parse_response_view(&json!({"response_view": "receipt"})).unwrap(),
        None
    );
    for view in [PlanView::Remaining, PlanView::Summary, PlanView::Full] {
        assert_eq!(
            parse_response_view(&json!({"response_view": view.key()})).unwrap(),
            Some(view)
        );
        assert!(parse_update(&json!({"start": ["A2"], "response_view": view.key()})).is_ok());
    }
    for view in [json!("item"), json!("unknown"), json!(42), Value::Null] {
        assert!(parse_update(&json!({"done": ["A2"], "response_view": view})).is_err());
    }
    let mut old = serde_json::to_value(first_plan()).unwrap();
    old.as_object_mut().unwrap().remove("revision");
    let old: Plan = serde_json::from_value(old).unwrap();
    assert_eq!(old.revision, 0);
    let (updated, changes) = apply(&old, json!({"move": [{"id": "b2", "section": "A"}], "edit": [{"id": "b", "title": "Build the feature"}]}), 1).unwrap();
    assert_eq!(updated.revision, 1);
    assert_eq!(changes.sections.into_iter().collect::<Vec<_>>(), ["A", "B"]);
    assert_eq!(changes.items.into_iter().collect::<Vec<_>>(), ["B2"]);
    let mut exhausted = updated.clone();
    exhausted.revision = u64::MAX;
    assert!(apply(&exhausted, json!({"done": ["A2"]}), 1).is_err());
    assert_eq!(exhausted.revision, u64::MAX);

    let context = context(&no_children);
    let (_, absent) =
        render::mutation(None, Err("Invalid first mutation"), None, &context).unwrap();
    assert_eq!(absent["plan"], false);
    assert!(absent["revision"].is_null());
    assert_eq!(absent["total"], 0);
    let oversized = format!("{}🦀", "x".repeat(1023));
    let (_, refusal) = render::mutation(Some(&updated), Err(&oversized), None, &context).unwrap();
    assert_eq!(refusal["refusal"]["truncated"], true);
    assert_eq!(refusal["refusal"]["reason"].as_str().unwrap().len(), 1023);
}

#[test]
fn a_bound_childs_own_plan_shows_in_its_coordinators_item() {
    let words = render::child_words(&ChildView {
        standing: ChildStanding::Working,
        taken_over: true,
        reported_unix_ms: None,
        plan: Some(first_plan().summary(&no_children)),
    });
    assert_eq!(
        words,
        "working, taken over by the person; its plan 1/4 · next A2 Map the tool route"
    );
}

#[test]
fn finish_steps_follow_the_records_never_the_plan() {
    let root = |flake_gate, gate, offer| FinishFacts::Root {
        flake_gate,
        gate,
        offer,
        earlier: None,
    };
    let states = |facts: &FinishFacts| {
        finish::steps(facts)
            .into_iter()
            .map(|step| (step.label, step.state))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        states(&root(
            Some(FlakeFact::Owed { remaining: 2 }),
            GateFact::NotYet,
            OfferFact::Nothing
        )),
        [
            ("Flake Gate", StepState::Waiting),
            ("Gate", StepState::Waiting),
            ("Your press", StepState::Waiting),
            ("Landed", StepState::Waiting)
        ]
    );
    // An offer is only ever made for a commit its gate accepted.
    let offered = finish::steps(&root(
        None,
        GateFact::NotYet,
        OfferFact::Offered {
            press: "Try this version".to_owned(),
        },
    ));
    assert_eq!(offered[0].state, StepState::Done);
    assert_eq!(offered[1].state, StepState::Attention);
    assert_eq!(
        offered[1].note,
        "waiting for your press on Try this version"
    );
    let running = finish::steps(&root(
        Some(FlakeFact::Satisfied),
        GateFact::Running {
            finished: Some((3, 9)),
        },
        OfferFact::Nothing,
    ));
    assert_eq!(
        (running[1].state, running[1].note.as_str()),
        (StepState::Running, "3 of 9 jobs")
    );
    let landed = finish::steps(&root(
        None,
        GateFact::Accepted,
        OfferFact::Landed {
            commit: COMMIT.to_owned(),
        },
    ));
    assert_eq!(landed[2].note, "as 111111111111");
    let child = |gate_mode, report| FinishFacts::Child {
        gate_mode,
        flake_gate: None,
        gate: GateFact::NotYet,
        report,
    };
    assert_eq!(
        states(&child(ChildGateMode::NoGates, ReportFact::Nothing)),
        [
            ("Reported", StepState::Waiting),
            ("Merged by coordinator", StepState::Waiting)
        ]
    );
    assert_eq!(
        states(&child(
            ChildGateMode::Mandatory,
            ReportFact::Merged {
                commit: COMMIT.to_owned()
            }
        )),
        [
            ("Gate", StepState::Waiting),
            ("Reported", StepState::Done),
            ("Merged by coordinator", StepState::Done)
        ]
    );
    let stale = finish::steps(&child(
        ChildGateMode::ChildDecides,
        ReportFact::Reported {
            commit: COMMIT.to_owned(),
            current: false,
        },
    ));
    assert_eq!(stale[0].note, "the chat decides whether it gates");
    assert_eq!(stale[1].state, StepState::Waiting);
    assert!(stale[1].note.contains("committed more since"));
}

#[test]
fn an_earlier_version_never_stands_for_the_current_commits_gate() {
    let root = |gate, offer, earlier| {
        finish::steps(&FinishFacts::Root {
            flake_gate: None,
            gate,
            offer,
            earlier,
        })
        .into_iter()
        .map(|step| (step.label, step.state, step.note))
        .collect::<Vec<_>>()
    };
    let step = |label, state, note: &str| (label, state, note.to_owned());
    assert_eq!(
        root(
            GateFact::Running {
                finished: Some((2, 7))
            },
            OfferFact::Nothing,
            Some(EarlierFact::WithManager)
        ),
        [
            step("Gate", StepState::Running, "2 of 7 jobs"),
            step("Your press", StepState::Waiting, ""),
            step(
                "Landed",
                StepState::Waiting,
                "an earlier version is with the merge manager"
            ),
        ]
    );
    assert_eq!(
        root(
            GateFact::NotYet,
            OfferFact::Nothing,
            Some(EarlierFact::Landed {
                commit: COMMIT.to_owned()
            })
        ),
        [
            step("Gate", StepState::Waiting, ""),
            step("Your press", StepState::Waiting, ""),
            step(
                "Landed",
                StepState::Waiting,
                "an earlier version landed as 111111111111"
            ),
        ]
    );
    // A gate running again on a commit the manager already holds is still
    // shown running: only a gate nobody reports is taken from the offer.
    assert_eq!(
        root(
            GateFact::Running { finished: None },
            OfferFact::WithManager,
            None
        )[0],
        step("Gate", StepState::Running, "running")
    );
    assert_eq!(
        root(GateFact::NotYet, OfferFact::WithManager, None)[0],
        step("Gate", StepState::Done, "accepted this commit")
    );
}

#[test]
fn a_completed_review_has_no_gate_or_merge_finish_step() {
    use finish::{FinishFacts, GateFact, ReportFact, StepState};
    for gate_mode in ChildGateMode::ALL {
        let steps = finish::steps(&FinishFacts::Child {
            gate_mode,
            flake_gate: None,
            gate: GateFact::NotYet,
            report: ReportFact::Reviewed,
        });
        assert_eq!(steps.len(), 1);
        assert_eq!(steps[0].label, "Review completed");
        assert_eq!(steps[0].state, StepState::Done);
        assert_eq!(steps[0].note, "nothing to merge");
    }
}

fn child_report(commit: Option<&str>, at: u64) -> crate::ChildReport {
    crate::ChildReport {
        evidence_manifest: None,
        mode: if commit.is_some() {
            crate::ChildReportMode::Implementation
        } else {
            crate::ChildReportMode::FindingsOnly
        },
        interim: false,
        reviewed_revision: commit.is_none().then(|| ELSEWHERE.to_owned()),
        commit: commit.map(str::to_owned),
        repositories: Vec::new(),
        summary: "The work.".to_owned(),
        verified: String::new(),
        open_risks: String::new(),
        accepted: commit.is_some(),
        reported_unix_ms: at,
    }
}

#[test]
fn a_bound_childs_standing_follows_its_records_through_its_whole_life() {
    let plan = Plan::new(100);
    let (plan, _) = apply(
        &plan,
        json!({"sections": [{"title": "Wave 1", "kind": "wave", "items": [
            {"title": "Build it", "child": CHILD}
        ]}]}),
        110,
    )
    .unwrap();
    let item = plan.item("A1").unwrap();
    assert_eq!(item.status, Status::Todo, "nobody ticks a wave's item");
    let mut setting = crate::ChildSetting::new(CHILD, ChildGateMode::Mandatory, false);
    let implementation = child_report(Some(COMMIT), 500);
    let mut interim_report = child_report(Some(COMMIT), 550);
    interim_report.interim = true;
    let review = child_report(None, 600);
    let read = |setting: Option<&crate::ChildSetting>,
                report: Option<&crate::ChildReport>,
                archived: bool,
                landed: bool| {
        let view = ChildView::of(setting, report, archived, landed, None);
        (
            view.standing.clone(),
            effective_status(item, Some(&view)),
            view.reported_unix_ms,
        )
    };
    // Working, then reported, then merged, then archived: archiving a merged
    // child takes nothing from its item.
    assert_eq!(
        read(Some(&setting), None, false, false),
        (ChildStanding::Working, Status::Doing, None)
    );
    assert_eq!(
        read(Some(&setting), Some(&implementation), false, false),
        (ChildStanding::Reported, Status::Doing, Some(500))
    );
    // A regular child (not self-landing) never becomes Landed without integration.
    assert_eq!(
        read(Some(&setting), Some(&implementation), false, true),
        (ChildStanding::Reported, Status::Doing, Some(500))
    );
    setting.integrated = Some(COMMIT.to_owned());
    for archived in [false, true] {
        assert_eq!(
            read(Some(&setting), Some(&implementation), archived, false),
            (ChildStanding::Merged, Status::Done, Some(500)),
            "archived: {archived}"
        );
    }
    // A self-landing child transitions to Landed only on a final landed report,
    // never on an interim checkpoint or an unlanded report, and keeps Landed
    // once archived.
    let mut self_landing = crate::ChildSetting::new(CHILD, ChildGateMode::Mandatory, false);
    self_landing.lands_itself = true;
    assert_eq!(
        read(Some(&self_landing), None, false, false),
        (ChildStanding::Working, Status::Doing, None)
    );
    assert_eq!(
        read(Some(&self_landing), Some(&implementation), false, false),
        (ChildStanding::Reported, Status::Doing, Some(500))
    );
    assert_eq!(
        read(Some(&self_landing), Some(&interim_report), false, true),
        (ChildStanding::Reported, Status::Doing, Some(550))
    );
    for archived in [false, true] {
        assert_eq!(
            read(Some(&self_landing), Some(&implementation), archived, true),
            (ChildStanding::Landed, Status::Done, Some(500)),
            "archived: {archived}"
        );
    }
    assert_eq!(
        render::child_words(&child_view(ChildStanding::Landed)),
        "landed on canonical"
    );
    let landed_lookup = child_lookup(ChildStanding::Landed);
    let full = render::full(&plan, &context(&landed_lookup));
    assert!(
        full.contains(&format!(
            "[x] A1 Build it → chat {CHILD} (landed on canonical)"
        )),
        "{full}"
    );
    assert!(render::remaining(&plan, &context(&landed_lookup)).contains("Nothing is left"));
    let structured =
        render::content(&plan, PlanView::Full, None, &context(&landed_lookup)).unwrap();
    assert_eq!(structured["done"], 1);
    assert_eq!(structured["sections"][0]["items"][0]["status"], "done");
    // A findings-only review is finished whether or not it is archived.
    let reviewer = crate::ChildSetting::new(CHILD, ChildGateMode::Mandatory, false);
    for archived in [false, true] {
        assert_eq!(
            read(Some(&reviewer), Some(&review), archived, false),
            (ChildStanding::Reviewed, Status::Done, Some(600)),
            "archived: {archived}"
        );
    }
    assert_eq!(
        read(Some(&reviewer), None, true, false),
        (ChildStanding::ArchivedUnmerged, Status::Blocked, None)
    );
    assert_eq!(
        read(None, Some(&implementation), true, true),
        (ChildStanding::Unknown, Status::Todo, None),
        "a report without its coordinator's record is no standing"
    );
}
