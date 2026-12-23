//! Lists other work changes while the person uses them: what is under the
//! pointer stays there, a press acts on what it was aimed at, and everything
//! that waited shows once the pointer has left. Beside them, the work a window
//! does not do while nothing asks for it.

use super::*;
use crate::frontend::headless::{HeadlessMutator, Lane};
use crate::release_checks::{
    parse_checks, standing_with_details, CommitCounts, LoopStatus, ReleaseGateView, Run,
};
use crate::{ChatSearchAction, ReleaseGateAction};
use seeddesk_workflow::merge_manager_protocol::{
    ManagerEvent, ManagerEventKind, ManagerPhase, ProposalStatus,
};

fn identity(number: usize) -> String {
    format!("{number:032x}")
}

// The Merge Manager.

fn report(window: &mut HeadlessMutator, message: ManagerFeedMessage) {
    window
        .mutator
        .merge_manager
        .feed_sender
        .try_send(message)
        .expect("the merge manager feed has room");
    window.mutator.poll_workspaces_and_manager();
}

fn submitted(number: u64) -> ManagerFeedMessage {
    ManagerFeedMessage::Events(vec![ManagerEvent {
        event_id: number,
        timestamp_unix_ms: number * 1_000,
        kind: ManagerEventKind::ProposalSubmitted {
            proposal_id: format!("mutator/{number:032x}/chat-{number}"),
            commit_oid: "c".repeat(40),
        },
    }])
}

fn validating() -> ManagerFeedMessage {
    ManagerFeedMessage::Payload(ManagerResponse::Snapshot {
        snapshot: Box::new(test_manager_snapshot(ManagerPhase::Validating {
            oid: "a".repeat(40),
            attempt: 1,
            started_unix_ms: 0,
            output_path: PathBuf::from("/logs/validation.log"),
            failures_since_merge: 0,
        })),
    })
}

fn manager_window() -> HeadlessMutator {
    let mut window = HeadlessMutator::open();
    window.resize(INITIAL_WIDTH, 900);
    for number in 1..=4 {
        report(&mut window, submitted(number));
    }
    window.mutator.manager_open = true;
    window.draw();
    window
}

fn manager_point(window: &HeadlessMutator, row: usize) -> (f64, f64) {
    let layout = crate::manager_list_layout(
        window.mutator.sidebar_width,
        window.mutator.width as i32,
        window.mutator.content_page_height() as i32,
        window.mutator.content_top(),
        window.mutator.shown_manager_banner(),
    );
    (
        f64::from(layout.body.x + 20),
        f64::from(layout.row_top(row) + 10),
    )
}

fn manager_keys(window: &HeadlessMutator) -> Vec<u64> {
    (0..window.mutator.manager_row_count())
        .filter_map(|row| window.mutator.manager_row(row))
        .map(|entry| entry.key)
        .collect()
}

#[test]
fn merge_manager_rows_hold_still_under_the_pointer_while_the_feed_applies_at_once() {
    seeddesk_test_seal::seal_test!();
    let mut window = manager_window();
    let before = manager_keys(&window);
    assert_eq!(before.len(), 4);
    let at = manager_point(&window, 1);
    let banner = window.mutator.shown_manager_banner();

    window.point_at(at);
    report(&mut window, submitted(5));
    window.draw();
    assert_eq!(window.mutator.merge_manager_model.entries.len(), 5);
    assert_eq!(manager_keys(&window), before);
    assert_eq!(
        window.mutator.click_target(at),
        Some(ClickTarget::ManagerEvent(1))
    );

    // A press keeps its entry through what arrives before the release.
    window.press_and_hold(at);
    report(&mut window, submitted(6));
    report(&mut window, validating());
    window.draw();
    assert_eq!(window.mutator.shown_manager_banner(), banner);
    window.let_go(at);
    let opened = window
        .mutator
        .manager_detail
        .take()
        .expect("the entry opened");
    assert_eq!(opened.key, before[1]);

    // Back on the list the pointer holds what it shows now; leaving shows all.
    window.point_away();
    window.draw();
    let after = manager_keys(&window);
    assert!(after.len() >= 6 && after.ends_with(&before), "{after:?}");
    assert_ne!(
        window.mutator.shown_manager_banner(),
        banner,
        "the card for the running validation stands once the pointer has left"
    );
}

#[test]
fn a_merge_manager_card_neither_arrives_nor_answers_under_the_pointer() {
    seeddesk_test_seal::seal_test!();
    let mut window = manager_window();
    let stop = |window: &HeadlessMutator| {
        middle(
            crate::manager_stop_layout(
                window.mutator.sidebar_width,
                window.mutator.width as i32,
                window.mutator.content_top(),
            )
            .stop,
        )
    };
    let at = stop(&window);
    window.point_at(at);
    report(&mut window, validating());
    window.draw();
    assert_ne!(
        window.mutator.click_target(at),
        Some(ClickTarget::StopManagerValidation)
    );
    window.point_away();
    window.draw();
    assert_eq!(
        window.mutator.click_target(stop(&window)),
        Some(ClickTarget::StopManagerValidation)
    );

    // Once the validation ends under the pointer its card answers nothing,
    // and the rows below keep their places.
    window.point_at(stop(&window));
    let row = manager_point(&window, 0);
    window.report_idle_merge_manager();
    window.draw();
    assert_eq!(manager_point(&window, 0), row);
    assert_ne!(
        window.mutator.click_target(stop(&window)),
        Some(ClickTarget::StopManagerValidation)
    );
}

// Chat Search.

fn record_saying(window: &mut HeadlessMutator, number: usize, text: &str) {
    let identity = identity(number);
    window.store_recorded_chat(
        &test_created_record(&identity, number as u64),
        &[
            // The title, which a search lists without its worker.
            test_user_record(Some("opening"), "An opening", Some(1_000)),
            test_final_record("said", text, Some(number as u64 * 86_400_000)),
        ],
    );
}

fn found(window: &HeadlessMutator) -> Vec<String> {
    let panel = window.mutator.chat_search.as_ref().expect("search is open");
    (0..panel.listed.len())
        .map(|listed| panel.result(listed).unwrap().1.identity.clone())
        .collect()
}

fn result_point(window: &HeadlessMutator, identity: &str) -> (f64, f64) {
    let listed = found(window).iter().position(|found| found == identity);
    let wanted = ClickTarget::ChatSearch(ChatSearchAction::Chat(listed.expect("a result")));
    let layout = window.mutator.chat_search_layout().unwrap();
    for y in layout.list.y..layout.list.y + layout.list.height {
        let at = (f64::from(layout.list.x + 40), f64::from(y) + 0.5);
        if window.mutator.click_target(at) == Some(wanted) {
            return at;
        }
    }
    panic!("no heading of {identity} is on screen");
}

#[test]
fn search_results_wait_for_a_held_press_and_not_for_a_resting_pointer() {
    seeddesk_test_seal::seal_test!();
    let mut window = HeadlessMutator::open();
    window.focus();
    window.resize(INITIAL_WIDTH, 900);
    for number in 1..=3 {
        record_saying(&mut window, number, "a needle in here");
    }
    window.ctrl_shift_key(Keysym::F, true);
    window.mutator.insert_chat_search_text("needle");
    window.mutator.finish_chat_search();
    window.draw();
    let before = found(&window);
    assert_eq!(before.len(), 3);
    let pressed = before[1].clone();
    let at = result_point(&window, &pressed);

    // A held press leaves what still arrives with the worker.
    record_saying(&mut window, 4, "another needle");
    window.press_and_hold(at);
    window.mutator.chat_search_query_changed();
    let now = seeddesk_core::clock::behaviour();
    assert!(!window.mutator.chat_search_poll_needed(now));
    window.mutator.poll_chat_search();
    assert_eq!(found(&window), before);

    // Once the button is up it shows, with the pointer still resting there.
    window.let_go((at.0, 2.0));
    assert!(window.mutator.chat_search.is_some(), "that was no click");
    window.point_at(at);
    window.mutator.finish_chat_search();
    window.draw();
    assert_eq!(found(&window).len(), 4);

    // A list that changed under a held press all the same opens the pressed
    // chat where it now stands, and nothing where another one took its place.
    let at = result_point(&window, &pressed);
    window.press_and_hold(at);
    window.mutator.act_on_chat_search(ChatSearchAction::Order);
    window.mutator.act_on_chat_search(ChatSearchAction::Order);
    window.draw();
    let other = found(&window)
        .into_iter()
        .find(|found| *found != pressed)
        .unwrap();
    let elsewhere = result_point(&window, &other);
    window.let_go(elsewhere);
    assert!(window.mutator.chat_search.is_some());
    let at = result_point(&window, &pressed);
    window.press_and_hold(at);
    window.mutator.act_on_chat_search(ChatSearchAction::Order);
    window.draw();
    let moved = result_point(&window, &pressed);
    window.let_go(moved);
    let active = window.mutator.active_chat.expect("the chat opened");
    assert_eq!(window.mutator.chats[active].identity(), pressed);
}

// The Release Gate.

fn gate_run(number: u64) -> Run {
    serde_json::from_value(serde_json::json!({
        "schema": 1, "run_id": format!("20261214T000000Z-probe-{number:06x}"),
        "check": "probe", "commit": "a".repeat(40), "state": "failed",
        "requested_unix_ms": number, "started_unix_ms": number,
        "finished_unix_ms": number, "supervisor_pid": null, "detail": null,
    }))
    .unwrap()
}

/// Two checks, the first with `runs` failed runs, newest first.
fn gate_view(runs: u64, home: &str) -> ReleaseGateView {
    const CHECKS: &str = r#"{"schema": 1, "checks": [
        {"id": "probe", "name": {"en": "Probe"}, "description": {"en": "Probes once."},
         "repeatable": false, "steps": [["true"]]},
        {"id": "other", "name": {"en": "Other"}, "description": {"en": "Probes again."},
         "repeatable": false, "steps": [["true"]]}
    ]}"#;
    let head = "a".repeat(40);
    let runs = (1..=runs).rev().map(gate_run).collect::<Vec<_>>();
    ReleaseGateView {
        checks: parse_checks(CHECKS.as_bytes())
            .unwrap()
            .iter()
            .map(|check| {
                let runs = if check.id == "probe" { &runs[..] } else { &[] };
                standing_with_details(
                    check,
                    runs,
                    Some(&head),
                    CommitCounts::default(),
                    LoopStatus::default(),
                )
            })
            .collect(),
        hardware: None,
        canonical: Some(head),
        home: PathBuf::from(home),
    }
}

fn gate_button(window: &HeadlessMutator, wanted: ReleaseGateAction) -> (f64, f64) {
    let layout = window.mutator.release_gate_layout().unwrap();
    layout
        .buttons
        .iter()
        .find(|(action, _, _)| *action == wanted)
        .map(|(_, area, _)| middle(*area))
        .unwrap_or_else(|| panic!("the page offers no {wanted:?}"))
}

#[test]
fn release_gate_controls_hold_still_under_the_pointer_and_a_press_keeps_its_run() {
    seeddesk_test_seal::seal_test!();
    let (temporary, repository) = crate::tests_prelude::test_repository_with_providers();
    let mut window = HeadlessMutator::open_in(temporary, repository);
    window.turn_on_maintainer_mode();
    window.resize(INITIAL_WIDTH, 1200);
    window.mutator.open_release_gate();
    window.mutator.release_gate.panel.open_runs = Some("probe".to_owned());
    window
        .mutator
        .show_release_gate_fixture(gate_view(2, "/first"));
    window.draw();
    let older = ReleaseGateAction::AskChat(1);
    let at = gate_button(&window, older);

    // A reading that moves nothing to press shows under the pointer.
    window.point_at(at);
    window
        .mutator
        .show_release_gate_fixture(gate_view(2, "/second"));
    let home = |window: &HeadlessMutator| {
        let view = window.mutator.release_gate.view.as_ref();
        view.unwrap().home.display().to_string()
    };
    assert_eq!(home(&window), "/second");

    // A further run would move both, so it waits, and the newest one wins.
    window
        .mutator
        .show_release_gate_fixture(gate_view(3, "/third"));
    window.press_and_hold(at);
    window
        .mutator
        .show_release_gate_fixture(gate_view(4, "/fourth"));
    window.draw();
    assert_eq!(home(&window), "/second");
    assert_eq!(gate_button(&window, older), at);
    window.let_go(at);
    let (_, opening) = window
        .mutator
        .release_gate
        .chat
        .clone()
        .expect("the press asks about a run");
    assert!(opening.contains(&gate_run(1).run_id), "{opening}");
    window.mutator.close_picker();

    window.point_away();
    window.draw();
    assert_eq!(home(&window), "/fourth");
    let layout = window.mutator.release_gate_layout().unwrap();
    assert_eq!(layout.run(0).unwrap().run_id, gate_run(4).run_id);
}

// The sidebar.

fn observe_store(window: &mut HeadlessMutator) {
    window.mutator.readiness.catalog = true;
    window.mutator.request_chat_store_observation();
    window.finish(Lane::StoreObservation);
}

fn sidebar_window() -> HeadlessMutator {
    let mut window = HeadlessMutator::open();
    for number in 1..=4 {
        window.store_recorded_chat(&test_created_record(&identity(number), number as u64), &[]);
    }
    window.mutator.arrange_arrived_chats();
    window.settle_filesystem();
    window.resize(INITIAL_WIDTH, 900);
    for _ in 0..8 {
        observe_store(&mut window);
        if window.mutator.chat_catalog_pass.finished_once() {
            break;
        }
    }
    assert!(window.mutator.chat_catalog_pass.finished_once());
    window.draw();
    window
}

fn chat_point(window: &HeadlessMutator, identity: &str) -> (f64, f64) {
    let index = window.chat_index_of(identity);
    let top = window.mutator.chat_row_top(index).expect("a row on screen");
    (60.0, f64::from(top + 10))
}

/// Another window creates a chat and turns the order of the others round.
fn another_window_rearranges(window: &mut HeadlessMutator, arriving: usize) {
    let store = window.mutator.chat_store.clone();
    drop(
        store
            .create_recorder(&test_created_record(&identity(arriving), arriving as u64))
            .unwrap(),
    );
    for number in 1..=4 {
        store
            .write_chat_order(&identity(number), 4 - number as u32)
            .unwrap();
        window.mutator.readiness.sidecars.insert(identity(number));
    }
    observe_store(window);
}

#[test]
fn sidebar_rows_hold_still_under_the_pointer_while_the_chats_arrive() {
    seeddesk_test_seal::seal_test!();
    let mut window = sidebar_window();
    let before = window.visible_chat_identities();
    assert_eq!(before.len(), 4);
    let pressed = before[1].clone();
    let at = chat_point(&window, &pressed);

    window.point_at(at);
    another_window_rearranges(&mut window, 5);
    window.draw();
    window.chat_index_of(&identity(5));
    assert_eq!(window.visible_chat_identities(), before);
    window.click(at);
    let active = window.mutator.active_chat.expect("the chat opened");
    assert_eq!(window.mutator.chats[active].identity(), pressed);
    assert_eq!(window.visible_chat_identities(), before);

    window.point_away();
    window.draw();
    let after = window.visible_chat_identities();
    assert!(after.contains(&identity(5)), "{after:?}");
    assert_ne!(
        after
            .iter()
            .filter(|chat| before.contains(chat))
            .cloned()
            .collect::<Vec<_>>(),
        before,
        "the other window's order shows"
    );

    // With the pointer elsewhere nothing waits.
    another_window_rearranges(&mut window, 6);
    assert!(window.visible_chat_identities().contains(&identity(6)));
}

#[test]
fn a_deleted_chat_keeps_an_inactive_row_until_the_pointer_leaves() {
    seeddesk_test_seal::seal_test!();
    let mut window = sidebar_window();
    let before = window.visible_chat_identities();
    let gone = before[1].clone();
    let at = chat_point(&window, &gone);
    window.mutator.transition_active_chat(None);

    window.point_at(at);
    fs::remove_file(window.mutator.chat_store.log_path(&gone)).unwrap();
    for _ in 0..2 {
        window.mutator.readiness.sidecars.insert(gone.clone());
        observe_store(&mut window);
    }
    window.draw();
    assert_eq!(window.visible_chat_identities(), before);
    window.click(at);
    assert_eq!(window.mutator.active_chat, None);

    window.point_away();
    let after = window.visible_chat_identities();
    assert_eq!(after.len(), 3);
    assert!(!after.contains(&gone));
}

#[test]
fn the_person_s_own_change_shows_at_once_with_what_waited() {
    seeddesk_test_seal::seal_test!();
    let mut window = sidebar_window();
    let before = window.visible_chat_identities();
    window.point_at(chat_point(&window, &before[1]));
    another_window_rearranges(&mut window, 5);
    assert_eq!(window.visible_chat_identities(), before);

    let archived = window.chat_index_of(&before[1]);
    window.mutator.set_chat_archived(archived, true);
    let after = window.visible_chat_identities();
    assert!(!after.contains(&before[1]), "{after:?}");
    assert!(after.contains(&identity(5)), "{after:?}");
}

// Work nothing asks for.

fn quiet_probes(window: &mut HeadlessMutator) {
    let far = seeddesk_core::clock::behaviour() + Duration::from_secs(86_400);
    let mutator = &mut window.mutator;
    mutator.workers.restart_probe.next_check = far;
    mutator.workers.active_generation.next_check = far;
    mutator.workers.workspace_space.stop();
    mutator.next_usage_claim = far;
    mutator.next_test_jobs_refresh = far;
    mutator.next_gate_progress_refresh = far;
    mutator.next_shared_poll = None;
    mutator.usage_polling = crate::usage::UsagePolling::Stopped;
    let readiness = &mut mutator.readiness;
    readiness.catalog = false;
    readiness.resync = None;
    readiness.store_requests = false;
    readiness.models = false;
    readiness.manager = false;
    readiness.retries = false;
    readiness.hunt = false;
    readiness.storage_dirty = false;
    readiness.storage_next = None;
    readiness.drafts = false;
    readiness.usage = false;
    readiness.settings = false;
    readiness.templates = false;
    readiness.tails = Default::default();
    readiness.sidecars = Default::default();
    readiness.notices = Default::default();
}

#[test]
fn the_base_is_counted_when_something_moved_and_never_by_the_clock() {
    seeddesk_test_seal::seal_test!();
    let mut window = HeadlessMutator::open();
    let repository = window.mutator.project_root.clone();
    let chat = identity(1);
    let branch = format!("mutator/{chat}/chat-1");
    run_git(&repository, &["branch", &branch]);
    let index = window.store_chat(&chat);
    {
        let shared = &mut window.mutator.chats[index].shared;
        shared.workspace_present = true;
        shared.worktree_open = true;
        shared.branch = branch.clone();
        shared.base_branch = "main".to_owned();
        shared.liveness = SharedLiveness::Unknown;
    }
    window.mutator.transition_active_chat(Some(index));
    window.report_idle_merge_manager();
    quiet_probes(&mut window);

    fn second(window: &mut HeadlessMutator) {
        window.advance(Duration::from_secs(1));
        window.dispatch_notifications();
        window.mutator.poll_workspaces_and_manager();
        window.finish(Lane::WorkspaceObservation);
    }
    let counted = |window: &HeadlessMutator| window.mutator.readiness.workspace.observations;
    let advance = |window: &HeadlessMutator| {
        window
            .mutator
            .chats
            .by_identity(&identity(1))
            .unwrap()
            .shared
            .base_advance
    };
    second(&mut window);
    second(&mut window);
    assert_eq!(advance(&window), BaseAdvance::Commits(0));

    let settled = counted(&window);
    for _ in 0..1_000 {
        second(&mut window);
        assert_eq!(window.mutator.workspace_observation_due(), None);
    }
    assert_eq!(counted(&window), settled, "an idle window counts nothing");

    // The base moves, then the chat's own branch takes it in.
    commit_file(&repository, "landed", "one\n", "land something");
    second(&mut window);
    assert_eq!(counted(&window), settled + 1);
    assert_eq!(advance(&window), BaseAdvance::Commits(1));
    run_git(&repository, &["branch", "-f", &branch, "main"]);
    second(&mut window);
    assert_eq!(counted(&window), settled + 2);
    assert_eq!(advance(&window), BaseAdvance::Commits(0));

    // Packing the refs replaces the files that held them.
    run_git(&repository, &["pack-refs", "--all"]);
    commit_file(&repository, "landed", "two\n", "land more");
    second(&mut window);
    assert_eq!(advance(&window), BaseAdvance::Commits(1));

    // A landing the manager reports, and a change in what the host says.
    second(&mut window);
    let settled = counted(&window);
    report(
        &mut window,
        ManagerFeedMessage::Events(vec![ManagerEvent {
            event_id: 1,
            timestamp_unix_ms: 1_000,
            kind: ManagerEventKind::ProposalStatusChanged {
                proposal_id: branch.clone(),
                status: ProposalStatus::Landed {
                    canonical_oid: "d".repeat(40),
                },
            },
        }]),
    );
    second(&mut window);
    assert_eq!(counted(&window), settled + 1);
    window.mutator.chats[index].shared.liveness = SharedLiveness::Dormant;
    second(&mut window);
    assert_eq!(counted(&window), settled + 2);

    // A count that cannot be made is tried again ever more rarely.
    window.mutator.chats[index].shared.base_branch = "gone".to_owned();
    second(&mut window);
    assert_eq!(advance(&window), BaseAdvance::Unknown);
    let failed = counted(&window);
    for _ in 0..600 {
        second(&mut window);
    }
    let retries = counted(&window) - failed;
    assert!((6..=16).contains(&retries), "{retries} retries in 600 s");
    run_git(&repository, &["branch", "gone", "main"]);
    second(&mut window);
    assert_eq!(advance(&window), BaseAdvance::Commits(1));
}

#[test]
fn an_animation_wakes_no_window_that_can_show_none_of_it() {
    seeddesk_test_seal::seal_test!();
    let mut window = HeadlessMutator::open();
    let index = window.store_started_chat(&identity(1), "Work on it");
    window.attach_host(index);
    window.mutator.transition_active_chat(Some(index));
    window.report_idle_merge_manager();
    window.mutator.chats[index].chat.status = ChatStatus::Streaming;
    window.draw();
    quiet_probes(&mut window);
    window.mutator.animate_thinking();
    window.mutator.settle_attention_if_changed(true);
    let now = seeddesk_core::clock::behaviour();
    let settle = |window: &mut HeadlessMutator| {
        quiet_probes(window);
        window.mutator.frames.presented(now);
        window.mutator.frames.clear();
    };
    settle(&mut window);
    let animation = window
        .mutator
        .next_animation_frame(now)
        .expect("the chat's agent works");
    let wakes = |window: &HeadlessMutator| {
        let timeout = window.mutator.next_dispatch_timeout();
        timeout.is_some_and(|timeout| now + timeout <= animation)
    };
    assert!(wakes(&window));

    window.mutator.frames.submitted(now);
    assert!(!wakes(&window), "the frame callback wakes it");
    settle(&mut window);
    assert!(wakes(&window));

    window.suspend(true);
    settle(&mut window);
    assert!(!wakes(&window), "nobody sees it");
    window.suspend(false);
    assert!(window.mutator.frames.is_dirty(), "it draws as it is shown");
    settle(&mut window);
    assert!(wakes(&window));
}

#[test]
fn a_finished_thumbnail_lays_out_only_the_message_that_shows_it() {
    seeddesk_test_seal::seal_test!();
    let mut window = HeadlessMutator::open();
    window.resize(INITIAL_WIDTH, 900);
    let chat = identity(1);
    let attachments = window
        .mutator
        .chat_store
        .attachment_directory(&chat)
        .unwrap();
    let picture = attachments.join("agent-picture.png");
    fs::create_dir_all(&attachments).unwrap();
    seeddesk_atomic_file::write(
        &picture,
        seeddesk_core::png::encode_rgba(40, 20, &[200; 40 * 20 * 4]).unwrap(),
    )
    .unwrap();
    let says = |item: &str, text: String| test_final_record(item, &text, Some(1_000));
    let index = window.store_recorded_chat(
        &test_created_record(&chat, 1),
        &[
            says("before", "Words before the picture".to_owned()),
            says("picture", picture.display().to_string()),
            says("after", "Words after the picture".to_owned()),
        ],
    );
    window.mutator.transition_active_chat(Some(index));
    window.draw();
    window.mutator.poll_video_thumbnails();
    window.run(Lane::Thumbnails);
    window.deliver(Lane::Thumbnails);

    let rows = window.mutator.sidebar_rows();
    let examined = window.mutator.chats.membership_examinations();
    let misses = |window: &HeadlessMutator| {
        let chat = &window.mutator.chats[index].chat;
        let misses = chat.markdown_cache.borrow().layout_misses;
        misses
    };
    let laid_out = misses(&window);
    window.mutator.poll_video_thumbnails();
    assert_eq!(window.mutator.chats.membership_examinations(), examined);
    assert!(Arc::ptr_eq(&rows, &window.mutator.sidebar_rows()));
    assert!(window.mutator.chats[index]
        .chat
        .picture_cache
        .borrow()
        .drawn(&picture)
        .is_some());
    window.mutator.frames.invalidate();
    window
        .mutator
        .frames
        .presented(seeddesk_core::clock::behaviour());
    window.draw();
    assert_eq!(misses(&window), laid_out + 1);
}
