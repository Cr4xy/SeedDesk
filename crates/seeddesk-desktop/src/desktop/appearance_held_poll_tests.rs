//! Tests for holding appearance `Poll` requests across completion, hold bound, caller disconnect,
//! and generation reload; time moves only on `HarnessClock`.

use super::*;
use seeddesk_core::clock::harness::HarnessClock;
use std::time::Duration;

fn clear_thread_state() {
    HELD_POLLS.with(|held| held.borrow_mut().clear());
    RELOADED_POLLS.with(|reloaded| reloaded.borrow_mut().clear());
    UNSETTLED_ANSWERS.with(|unsettled| unsettled.borrow_mut().clear());
    OWED_ANSWERS.with(|discarded| discarded.borrow_mut().clear());
    APPEARANCE_JOB.with(|held| *held.borrow_mut() = None);
    APPEARANCE_QUERY.with(|held| held.borrow_mut().clear());
    FINISHED_JOBS.with(|finished| finished.borrow_mut().clear());
}

/// Leaves no hold, reloaded hold or job behind for the next test.
struct Reset;

impl Drop for Reset {
    fn drop(&mut self) {
        clear_thread_state();
    }
}

/// Drops in reverse-local order: state, thread reset, then temp dir.
struct Fixture {
    state: DesktopState,
    _reset: Reset,
    clock: &'static HarnessClock,
    _directory: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let clock = HarnessClock::install(directory.path());
        Self {
            state: crate::desktop::tests::desk_state(),
            _reset: Reset,
            clock,
            _directory: directory,
        }
    }
}

fn saved() -> Reply {
    Reply::Saved {
        snapshot: visual::Snapshot::default(),
    }
}

/// A job of `owner`'s starts in place of the one that finished, as an Apply
/// or Import starting does.
fn replace_with(id: u64, owner: DesktopApplicationInstance) -> mpsc::SyncSender<Reply> {
    let (sender, result) = mpsc::sync_channel(1);
    APPEARANCE_JOB.with(|held| {
        let mut held = held.borrow_mut();
        assert!(appearance_job_free(&mut held));
        replace_appearance_job(
            &mut held,
            Job {
                id,
                owner,
                result,
                completed: None,
                taken: false,
            },
        );
    });
    sender
}

fn answer_held(state: &DesktopState) -> Vec<(u64, Reply)> {
    answers(answer_held_appearance_polls(state))
}

fn restored_pipe() -> crate::desktop::tests::PipeExchange {
    crate::desktop::tests::PipeExchange::restored(
        migrate_state(crate::desktop::tests::desk_state()),
    )
}

fn is_reloaded(reply: &Reply) -> bool {
    matches!(reply, Reply::Unavailable { reason } if reason == RELOADED)
}

fn answered_requests(hand_off: &AppearanceHandOff) -> Vec<u64> {
    hand_off
        .answered
        .iter()
        .map(|(request, _)| *request)
        .collect()
}

fn finished_in(hand_off: &AppearanceHandOff) -> Vec<(DesktopApplicationInstance, u64)> {
    hand_off
        .finished
        .iter()
        .map(|kept| (kept.owner, kept.job))
        .collect()
}

fn running_query(
    id: u64,
    owner: DesktopApplicationInstance,
) -> mpsc::SyncSender<std::result::Result<visual::Snapshot, String>> {
    let (sender, result) = mpsc::sync_channel(1);
    APPEARANCE_QUERY.with(|held| {
        held.borrow_mut().push(QueryJob {
            id,
            owner: Some(owner),
            superseded: Vec::new(),
            result,
            completed: None,
        });
    });
    sender
}

const OWNER: DesktopApplicationInstance = DesktopApplicationInstance::Launch { serial: 31 };
const OTHER: DesktopApplicationInstance = DesktopApplicationInstance::Launch { serial: 32 };

fn running_job(id: u64, owner: DesktopApplicationInstance) -> mpsc::SyncSender<Reply> {
    let (sender, result) = mpsc::sync_channel(1);
    APPEARANCE_JOB.with(|held| {
        *held.borrow_mut() = Some(Job {
            id,
            owner,
            result,
            completed: None,
            taken: false,
        });
    });
    sender
}

fn poll(
    state: &DesktopState,
    request: u64,
    owner: DesktopApplicationInstance,
    job: u64,
) -> DesktopAction {
    let body = serde_json::to_vec(&Request::new(Operation::Poll { job })).unwrap();
    handle_appearance_service(state, request, owner, &body, false)
}

fn answers(action: DesktopAction) -> Vec<(u64, Reply)> {
    let actions = match action {
        DesktopAction::None => Vec::new(),
        DesktopAction::Batch { actions } => actions,
        action => vec![action],
    };
    actions
        .into_iter()
        .map(|action| match action {
            DesktopAction::AnswerDesktopServiceRequest { request, body } => {
                (request, serde_json::from_slice(&body).unwrap())
            }
            action => panic!("not an appearance answer: {action:?}"),
        })
        .collect()
}

fn held() -> Vec<u64> {
    held_appearance_poll_requests()
}

#[test]
fn a_held_poll_is_answered_when_its_job_finishes_or_pending_at_its_bound() {
    seeddesk_test_seal::seal_test!();
    let f = Fixture::new();
    let finish = running_job(7, OWNER);

    assert_eq!(poll(&f.state, 1, OWNER, 7), DesktopAction::None);
    assert_eq!(held(), [1]);
    f.clock.advance(HELD_POLL_LIMIT - Duration::from_micros(1));
    assert!(answer_held(&f.state).is_empty());
    f.clock.advance(Duration::from_micros(1));
    let answered = answer_held(&f.state);
    assert!(
        matches!(answered.as_slice(), [(1, Reply::Pending { job: 7 })]),
        "{answered:?}"
    );
    assert!(held().is_empty());

    assert_eq!(poll(&f.state, 2, OWNER, 7), DesktopAction::None);
    assert!(answer_held(&f.state).is_empty());
    finish.send(saved()).unwrap();
    let answered = answer_held(&f.state);
    assert!(
        matches!(answered.as_slice(), [(2, Reply::Saved { .. })]),
        "{answered:?}"
    );
    assert!(held().is_empty());
    assert!(matches!(
        answers(poll(&f.state, 3, OWNER, 7)).as_slice(),
        [(3, Reply::Saved { .. })]
    ));
    assert!(held().is_empty());
}

/// Broker caps total waiting service requests across all apps, so only one `Poll` is held per job:
/// a newer `Poll` replaces the previous one and answers it `Pending`.
#[test]
fn one_poll_is_held_for_each_job_and_a_departed_caller_holds_none() {
    seeddesk_test_seal::seal_test!();
    let f = Fixture::new();
    let finish = running_job(9, OWNER);

    assert_eq!(poll(&f.state, 1, OWNER, 9), DesktopAction::None);
    for request in 2..=MAX_HELD_POLLS as u64 {
        let answered = answers(poll(&f.state, request, OWNER, 9));
        assert!(
            matches!(answered.as_slice(), [(older, Reply::Pending { job: 9 })] if *older == request - 1),
            "{answered:?}"
        );
    }
    let last = MAX_HELD_POLLS as u64;
    assert_eq!(held(), [last]);

    let read = running_query(20, OTHER);
    assert_eq!(poll(&f.state, 100, OTHER, 20), DesktopAction::None);
    assert_eq!(held(), [last, 100]);

    appearance_request_closed(last);
    assert_eq!(held(), [100]);
    finish.send(saved()).unwrap();
    assert!(answer_held(&f.state).is_empty());
    read.send(Ok(visual::Snapshot::default())).unwrap();
    assert!(matches!(
        answer_held(&f.state).as_slice(),
        [(100, Reply::Current { .. })]
    ));

    let _finish = running_job(10, OWNER);
    assert_eq!(poll(&f.state, 5, OWNER, 10), DesktopAction::None);
    appearance_owner_exited(OTHER);
    assert_eq!(held(), [5]);
    appearance_owner_exited(OWNER);
    assert!(held().is_empty());
    assert!(answer_held(&f.state).is_empty());
}

#[test]
fn a_poll_for_a_replaced_job_says_so_and_one_for_an_ended_generations_job_says_reloaded() {
    seeddesk_test_seal::seal_test!();
    let f = Fixture::new();
    let first = FIRST_APPEARANCE_JOB.with(|first| *first);
    let replaced = next_appearance_job().unwrap();
    let newer = next_appearance_job().unwrap();
    let _finish = running_job(newer, OWNER);

    for (request, job, reason) in [
        (1, replaced, REPLACED),
        (2, first, RELOADED),
        (3, newer + 1, RELOADED),
    ] {
        let answered = answers(poll(&f.state, request, OWNER, job));
        assert!(
            matches!(answered.as_slice(), [(answered, Reply::Unavailable { reason: said })] if *answered == request && said == reason),
            "{answered:?}"
        );
    }
}

#[test]
fn without_a_doorbell_the_desktop_looks_on_a_timer_only_while_a_poll_is_held() {
    seeddesk_test_seal::seal_test!();
    let mut f = Fixture::new();
    assert!(
        !doorbell_available(),
        "a unit test's desktop has no doorbell"
    );
    let _finish = running_job(11, OWNER);
    f.state.wake_after_micros = None;

    appearance_wake(&mut f.state);
    assert_eq!(
        f.state.wake_after_micros, None,
        "nothing held asks for no wake"
    );

    assert_eq!(poll(&f.state, 1, OWNER, 11), DesktopAction::None);
    appearance_wake(&mut f.state);
    assert_eq!(f.state.wake_after_micros, Some(HELD_POLL_WAKE_MICROS));

    f.state.wake_after_micros = None;
    f.clock.advance(HELD_POLL_LIMIT - Duration::from_millis(5));
    appearance_wake(&mut f.state);
    assert_eq!(f.state.wake_after_micros, Some(5_000));

    f.state.wake_after_micros = None;
    f.clock.advance(Duration::from_millis(5));
    assert_eq!(answer_held(&f.state).len(), 1);
    appearance_wake(&mut f.state);
    assert_eq!(f.state.wake_after_micros, None, "no wake once none is held");
}

fn exported_by_another(state: &mut DesktopState, requests: Vec<u64>) {
    update_generation_state(state, |generation| {
        generation.held_appearance_polls = requests;
        generation.held_appearance_polls_holder = Some("another generation".into());
    });
}

fn requests(answered: &[(u64, Reply)]) -> Vec<u64> {
    answered.iter().map(|(request, _)| *request).collect()
}

#[test]
fn polls_held_at_a_reload_are_answered_by_the_generation_restoring_them() {
    seeddesk_test_seal::seal_test!();
    let mut f = Fixture::new();
    let _finish = running_job(12, OWNER);
    let _read = running_query(13, OTHER);
    assert_eq!(poll(&f.state, 1, OWNER, 12), DesktopAction::None);
    assert_eq!(poll(&f.state, 2, OTHER, 13), DesktopAction::None);

    // The export carries the requests; the old generation's holds and jobs
    // end with its process.
    let exported = held();
    clear_thread_state();
    exported_by_another(&mut f.state, exported);

    f.state.wake_after_micros = None;
    adopt_reloaded_appearance_polls(&mut f.state);
    assert!(generation_state(&f.state).held_appearance_polls.is_empty());
    assert_eq!(
        generation_state(&f.state).held_appearance_polls_holder,
        None
    );
    // The restore composes the desktop after adopting, which asks for every
    // wake afresh: the one these answers wait for is among them.
    f.state.wake_after_micros = None;
    appearance_wake(&mut f.state);
    assert_eq!(
        f.state.wake_after_micros,
        Some(HELD_POLL_WAKE_MICROS),
        "the answers wait for the next turn, which is asked for"
    );
    let answered = answer_held(&f.state);
    assert_eq!(requests(&answered), [1, 2]);
    for (_, reply) in &answered {
        assert!(is_reloaded(reply), "{reply:?}");
    }
    assert!(answer_held(&f.state).is_empty());
    f.state.wake_after_micros = None;
    appearance_wake(&mut f.state);
    assert_eq!(f.state.wake_after_micros, None, "nothing is left to answer");

    exported_by_another(&mut f.state, vec![3, 4]);
    adopt_reloaded_appearance_polls(&mut f.state);
    appearance_request_closed(3);
    assert_eq!(held(), [4]);
    assert!(matches!(
        answer_held(&f.state).as_slice(),
        [(4, Reply::Unavailable { .. })]
    ));
}

/// Full reload restores a candidate twice (at warmup and at commit); the commit export replaces the
/// warmup one so requests answered in between are not answered twice.
#[test]
fn a_later_export_of_the_same_reload_replaces_the_earlier_one() {
    seeddesk_test_seal::seal_test!();
    let mut f = Fixture::new();

    exported_by_another(&mut f.state, vec![1, 2]);
    adopt_reloaded_appearance_polls(&mut f.state);
    exported_by_another(&mut f.state, vec![2, 3, 3]);
    adopt_reloaded_appearance_polls(&mut f.state);
    assert_eq!(held(), [2, 3]);
    assert_eq!(requests(&answer_held(&f.state)), [2, 3]);
}

#[test]
fn a_foreign_export_naming_a_poll_held_here_leaves_it_held() {
    seeddesk_test_seal::seal_test!();
    let mut f = Fixture::new();
    let finish = running_job(16, OWNER);
    assert_eq!(poll(&f.state, 1, OWNER, 16), DesktopAction::None);

    exported_by_another(&mut f.state, vec![1, 2]);
    adopt_reloaded_appearance_polls(&mut f.state);
    assert_eq!(held(), [2, 1]);
    assert_eq!(requests(&answer_held(&f.state)), [2]);
    finish.send(saved()).unwrap();
    assert!(matches!(
        answer_held(&f.state).as_slice(),
        [(1, Reply::Saved { .. })]
    ));
}

fn answered_in(response: &WireResponse) -> Vec<u64> {
    let WireResponse::Updated { action, .. } = response else {
        panic!("an event is answered with an update: {response:?}");
    };
    let mut answered = Vec::new();
    let mut actions = vec![action.clone()];
    while let Some(action) = actions.pop() {
        match action {
            DesktopAction::Batch { actions: batch } => actions.extend(batch.into_iter().rev()),
            DesktopAction::AnswerDesktopServiceRequest { request, .. } => answered.push(request),
            _ => {}
        }
    }
    answered
}

#[test]
fn answers_to_held_polls_the_broker_discarded_are_given_again() {
    seeddesk_test_seal::seal_test!();
    let f = Fixture::new();
    let mut exchange = restored_pipe();
    let finish = running_job(17, OWNER);
    assert_eq!(poll(&f.state, 1, OWNER, 17), DesktopAction::None);
    finish.send(saved()).unwrap();

    let before = (
        exchange.broker_view.clone(),
        exchange.broker_composed.clone(),
    );
    let round = |exchange: &mut crate::desktop::tests::PipeExchange| {
        answered_in(&crate::desktop::tests::pipe_round(
            exchange,
            DesktopChanges::default(),
            |_| {},
        ))
    };
    assert_eq!(round(&mut exchange), [1]);
    assert!(matches!(
        complete_request(&mut exchange.held, WireRequest::DiscardAnswer).unwrap(),
        Completed::Discarded
    ));
    (exchange.broker_view, exchange.broker_composed) = before;
    assert_eq!(held(), [1], "still owed at a reload");
    assert_eq!(round(&mut exchange), [1]);
    assert!(round(&mut exchange).is_empty());
}

/// Exports are deduplicated and capped at the broker's waiting limit; restores exceeding it
/// truncate rather than fail so they never abort the whole reload.
#[test]
fn the_requests_handed_on_are_distinct_and_bounded_and_more_refuse_no_restore() {
    seeddesk_test_seal::seal_test!();
    let f = Fixture::new();
    let many = (1..=MAX_HELD_POLLS as u64 + 4).collect::<Vec<_>>();

    let _finish = running_job(14, OWNER);
    assert_eq!(poll(&f.state, 1, OWNER, 14), DesktopAction::None);
    RELOADED_POLLS.with(|reloaded| {
        let mut reloaded = reloaded.borrow_mut();
        reloaded.extend(many.iter().rev());
        reloaded.extend(many.iter().rev());
    });
    let exported = appearance_hand_off(&f.state).requests;
    assert_eq!(exported.len(), MAX_HELD_POLLS);
    assert_eq!(
        exported,
        many.iter()
            .rev()
            .take(MAX_HELD_POLLS)
            .copied()
            .collect::<Vec<_>>()
    );
    clear_thread_state();

    let mut handed = migrate_state(crate::desktop::tests::desk_state());
    exported_by_another(&mut handed, many.clone());
    let restored = crate::desktop::tests::PipeExchange::restored(handed);
    assert_eq!(held(), many[..MAX_HELD_POLLS].to_vec());
    assert!(restored.held.is_some());
}

/// The broker feeds a generation its own export back during app-catalog overlay and rollback; those
/// in-flight Polls must stay held for their live jobs instead of reporting a reload.
#[test]
fn a_generation_handed_its_own_export_keeps_holding_its_polls() {
    seeddesk_test_seal::seal_test!();
    let f = Fixture::new();
    let mut standing = restored_pipe();
    let finish = running_job(15, OWNER);
    assert_eq!(poll(&f.state, 1, OWNER, 15), DesktopAction::None);

    for _ in 0..2 {
        let Completed::Exported(private) =
            complete_request(&mut standing.held, WireRequest::Export).unwrap()
        else {
            panic!("the standing generation exports its private state");
        };
        assert_eq!(private["held_appearance_polls"], serde_json::json!([1]));
        let mut before = standing.broker_view.clone();
        before.generation_state = private;
        standing = crate::desktop::tests::PipeExchange::restored(before.into());
        assert_eq!(held(), [1]);
        assert!(answer_held(&f.state).is_empty());
    }

    finish.send(saved()).unwrap();
    assert!(matches!(
        answer_held(&f.state).as_slice(),
        [(1, Reply::Saved { .. })]
    ));
}

/// Adopted reloaded Polls must schedule their wake turn via the restore answer after all other
/// composed wake requests.
#[test]
fn the_restore_answer_asks_for_the_turn_reloaded_polls_are_answered_on() {
    seeddesk_test_seal::seal_test!();
    let _f = Fixture::new();

    let quiet = restored_pipe();
    assert_eq!(
        quiet.restored_wake, None,
        "a quiet restore asks for no wake"
    );

    let mut handed = migrate_state(crate::desktop::tests::desk_state());
    exported_by_another(&mut handed, vec![7]);
    let restored = crate::desktop::tests::PipeExchange::restored(handed);
    assert_eq!(restored.restored_wake, Some(HELD_POLL_WAKE_MICROS));
    assert_eq!(held(), [7]);
}

#[test]
fn a_finished_job_replaced_before_its_poll_still_answers_what_it_finished_with() {
    seeddesk_test_seal::seal_test!();
    let mut f = Fixture::new();
    let finished = next_appearance_job().unwrap();
    let finish = running_job(finished, OWNER);
    assert_eq!(poll(&f.state, 1, OWNER, finished), DesktopAction::None);
    finish.send(saved()).unwrap();

    // The other owner's change arrives in the same turn, before the held
    // Poll is answered, and starts in the finished one's place.
    let newer = next_appearance_job().unwrap();
    let _finish_newer = replace_with(newer, OTHER);
    assert!(matches!(
        answer_held(&f.state).as_slice(),
        [(1, Reply::Saved { .. })]
    ));
    assert!(matches!(
        answers(poll(&f.state, 2, OWNER, finished)).as_slice(),
        [(2, Reply::Unavailable { reason })] if reason == REPLACED
    ));

    let again = next_appearance_job().unwrap();
    let finish_again = running_job(again, OWNER);
    finish_again.send(saved()).unwrap();
    let _finish_latest = replace_with(again + 1, OTHER);
    let read = running_query(40, OTHER);
    assert_eq!(poll(&f.state, 3, OTHER, 40), DesktopAction::None);
    read.send(Ok(visual::Snapshot::default())).unwrap();
    let hand_off = appearance_hand_off(&f.state);
    // Listed for a generation that reads only the requests, too.
    assert_eq!(hand_off.requests, [3]);
    assert_eq!(answered_requests(&hand_off), [3]);
    assert_eq!(finished_in(&hand_off), [(OWNER, again)]);

    clear_thread_state();
    update_generation_state(&mut f.state, |generation| {
        generation.held_appearance_polls = hand_off.requests;
        generation.answered_appearance_polls = hand_off.answered;
        generation.finished_appearance_jobs = hand_off.finished;
        generation.held_appearance_polls_holder = Some("another generation".into());
    });
    adopt_reloaded_appearance_polls(&mut f.state);
    assert!(matches!(
        answer_held(&f.state).as_slice(),
        [(3, Reply::Current { .. })]
    ));
    assert!(matches!(
        answers(poll(&f.state, 4, OWNER, again)).as_slice(),
        [(4, Reply::Saved { .. })]
    ));
    appearance_owner_exited(OWNER);
    assert!(FINISHED_JOBS.with(|finished| finished.borrow().is_empty()));
}

#[test]
fn an_older_polls_pending_answer_the_broker_discarded_is_given_again() {
    seeddesk_test_seal::seal_test!();
    let f = Fixture::new();
    let _finish = running_job(18, OWNER);
    settle_appearance_answers();
    assert_eq!(poll(&f.state, 1, OWNER, 18), DesktopAction::None);
    assert!(matches!(
        answers(poll(&f.state, 2, OWNER, 18)).as_slice(),
        [(1, Reply::Pending { job: 18 })]
    ));
    discard_appearance_answers();
    assert!(matches!(
        answer_held(&f.state).as_slice(),
        [(1, Reply::Pending { job: 18 })]
    ));
    assert_eq!(held(), [2]);
}

/// Exporting implies the broker accepted the preceding desktop answer, so answers to held Polls in
/// it must not be re-sent later.
#[test]
fn an_export_settles_the_answers_to_held_polls_before_it() {
    seeddesk_test_seal::seal_test!();
    let f = Fixture::new();
    let mut exchange = restored_pipe();
    let finish = running_job(19, OWNER);
    assert_eq!(poll(&f.state, 1, OWNER, 19), DesktopAction::None);
    finish.send(saved()).unwrap();
    assert_eq!(
        answered_in(&crate::desktop::tests::pipe_round(
            &mut exchange,
            DesktopChanges::default(),
            |_| {},
        )),
        [1]
    );
    assert!(matches!(
        complete_request(&mut exchange.held, WireRequest::Export).unwrap(),
        Completed::Exported(_)
    ));
    assert!(UNSETTLED_ANSWERS.with(|unsettled| unsettled.borrow().is_empty()));
    discard_appearance_answers();
    assert!(answer_held(&f.state).is_empty());
}

/// Backward-compat with older generations that only read `requests` (before
/// `answered_appearance_polls`): every owed request must receive a reloaded answer rather than
/// hanging.
#[test]
fn a_generation_reading_only_the_requests_still_answers_every_one() {
    seeddesk_test_seal::seal_test!();
    let mut f = Fixture::new();
    let finish = running_job(23, OWNER);
    assert_eq!(poll(&f.state, 1, OWNER, 23), DesktopAction::None);
    let _read = running_query(24, OTHER);
    assert_eq!(poll(&f.state, 2, OTHER, 24), DesktopAction::None);
    finish.send(saved()).unwrap();
    let hand_off = appearance_hand_off(&f.state);
    assert_eq!(hand_off.answered.len(), 1);
    let mut owed = hand_off.requests.clone();
    owed.sort_unstable();
    assert_eq!(owed, [1, 2]);

    clear_thread_state();
    exported_by_another(&mut f.state, hand_off.requests);
    adopt_reloaded_appearance_polls(&mut f.state);
    let mut answered = answer_held(&f.state);
    answered.sort_by_key(|(request, _)| *request);
    assert_eq!(requests(&answered), [1, 2]);
    assert!(answered.iter().all(|(_, reply)| is_reloaded(reply)));
}

/// An answer a Poll already took is not kept once a newer job replaces its
/// own: it could only push out an answer of the same owner's not given yet.
#[test]
fn an_answer_a_poll_took_is_not_kept_and_pushes_out_none() {
    seeddesk_test_seal::seal_test!();
    let f = Fixture::new();
    keep_finished(OWNER, 30, saved());
    let given = next_appearance_job().unwrap();
    let finish = running_job(given, OWNER);
    finish.send(saved()).unwrap();
    assert!(matches!(
        answers(poll(&f.state, 1, OWNER, given)).as_slice(),
        [(1, Reply::Saved { .. })]
    ));
    let _finish_newer = replace_with(given + 1, OTHER);
    assert_eq!(
        FINISHED_JOBS.with(|finished| finished
            .borrow()
            .iter()
            .map(|kept| (kept.owner, kept.job))
            .collect::<Vec<_>>()),
        [(OWNER, 30)]
    );
}

/// An owner that exits takes its finished job's answer with it, the one
/// still standing as the current job included.
#[test]
fn an_exited_owner_leaves_no_finished_answer_behind() {
    seeddesk_test_seal::seal_test!();
    let f = Fixture::new();
    let finish = running_job(31, OWNER);
    finish.send(saved()).unwrap();
    // Nothing has noticed that it finished.
    appearance_owner_exited(OTHER);
    assert!(APPEARANCE_JOB.with(|held| held.borrow().is_some()));
    appearance_owner_exited(OWNER);
    assert!(APPEARANCE_JOB.with(|held| held.borrow().is_none()));

    // One still running goes on, and its answer is kept for nobody.
    let finish = running_job(33, OWNER);
    appearance_owner_exited(OWNER);
    finish.send(saved()).unwrap();
    assert!(appearance_hand_off(&f.state).finished.is_empty());
    let _running = replace_with(34, OTHER);
    assert!(FINISHED_JOBS.with(|finished| finished.borrow().is_empty()));
}

/// Finished answers are kept for at most as many owners as the broker
/// keeps requests waiting; the oldest goes first.
#[test]
fn finished_answers_are_kept_for_a_bounded_number_of_owners() {
    seeddesk_test_seal::seal_test!();
    let _reset = Reset;
    for serial in 0..=MAX_HELD_POLLS as u64 {
        keep_finished(
            DesktopApplicationInstance::Launch { serial },
            serial,
            saved(),
        );
    }
    let kept = FINISHED_JOBS.with(|finished| {
        finished
            .borrow()
            .iter()
            .map(|kept| kept.job)
            .collect::<Vec<_>>()
    });
    assert_eq!(kept, (1..=MAX_HELD_POLLS as u64).collect::<Vec<_>>());
}

#[test]
fn a_handed_on_answer_that_does_not_read_says_the_desktop_was_reloaded() {
    seeddesk_test_seal::seal_test!();
    let mut f = Fixture::new();
    update_generation_state(&mut f.state, |generation| {
        generation.held_appearance_polls = vec![1];
        generation.answered_appearance_polls = vec![(1, serde_json::json!({"status": "unknown"}))];
        generation.finished_appearance_jobs = vec![FinishedAppearanceJob {
            owner: OWNER,
            job: 32,
            reply: serde_json::json!("not a reply"),
        }];
        generation.held_appearance_polls_holder = Some("another generation".into());
    });
    adopt_reloaded_appearance_polls(&mut f.state);
    let answered = answer_held(&f.state);
    assert!(
        matches!(answered.as_slice(), [(1, reply)] if is_reloaded(reply)),
        "{answered:?}"
    );
    let answered = answers(poll(&f.state, 2, OWNER, 32));
    assert!(
        matches!(answered.as_slice(), [(2, reply)] if is_reloaded(reply)),
        "{answered:?}"
    );
}

#[test]
fn a_job_that_finished_with_no_held_poll_is_handed_on() {
    seeddesk_test_seal::seal_test!();
    let _reset = Reset;
    let state = crate::desktop::tests::desk_state();
    let finish = running_job(41, OWNER);
    assert!(finished_in(&appearance_hand_off(&state)).is_empty());
    finish.send(saved()).unwrap();
    assert_eq!(finished_in(&appearance_hand_off(&state)), [(OWNER, 41)]);
}

/// An answer handed on with its held Poll's request is not handed on as its
/// job's too, whether the job is the current one or one replaced.
#[test]
fn an_answer_is_handed_on_in_one_place() {
    seeddesk_test_seal::seal_test!();
    let f = Fixture::new();
    let finish = running_job(42, OWNER);
    assert_eq!(poll(&f.state, 1, OWNER, 42), DesktopAction::None);
    finish.send(saved()).unwrap();
    for replaced in [false, true] {
        let _running = replaced.then(|| replace_with(43, OTHER));
        let hand_off = appearance_hand_off(&f.state);
        assert_eq!(answered_requests(&hand_off), [1]);
        assert!(finished_in(&hand_off).is_empty(), "replaced: {replaced}");
    }
}

#[test]
fn an_owners_older_untaken_answer_is_handed_on_beside_its_newer_one() {
    seeddesk_test_seal::seal_test!();
    let _reset = Reset;
    let mut state = crate::desktop::tests::desk_state();
    keep_finished(OWNER, 44, saved());
    let finish = running_job(45, OWNER);
    finish.send(saved()).unwrap();
    let hand_off = appearance_hand_off(&state);
    assert_eq!(finished_in(&hand_off), [(OWNER, 44), (OWNER, 45)]);

    clear_thread_state();
    update_generation_state(&mut state, |generation| {
        generation.finished_appearance_jobs = hand_off.finished;
        generation.held_appearance_polls_holder = Some("another generation".into());
    });
    adopt_reloaded_appearance_polls(&mut state);
    for (request, job) in [(1, 44), (2, 45)] {
        let answered = answers(poll(&state, request, OWNER, job));
        assert!(
            matches!(answered.as_slice(), [(_, Reply::Saved { .. })]),
            "{job}: {answered:?}"
        );
    }
}
