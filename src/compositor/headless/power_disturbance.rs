//! A machine whose power services are slow, restart or go away while nobody
//! sleeps, end to end on a headless session.
//!
//! logind answers whether the host offers a sleep mode, and hands out
//! inhibitors, only after polkit decided, and polkit can take many seconds on
//! a machine short of memory. Such an answer missing says nothing about
//! whether logind would still announce a sleep, so nothing may lock for it
//! and the sleep delay stays held. Every other silence leaves that unknown:
//! the session is locked before the delay is let go, the delay is taken again
//! at once, and the person is told afterwards that nobody locked the screen.

use super::*;
use crate::clock::Watchdog;
use crate::compositor::hardware_power::{PRECAUTIONARY_LOCK_BODY, PRECAUTIONARY_LOCK_SUMMARY};

/// How long the broker waits for an answer of the machine's power services.
const ANSWER_LIMIT: Duration = Duration::from_secs(10);
const QUESTIONS: [&str; 3] = ["CanSuspend", "CanHibernate", "CanSuspendThenHibernate"];
const OPEN_QUESTIONS: [&str; 3] = ["can_suspend", "can_hibernate", "can_suspend_then_hibernate"];

/// A session whose power service also runs out of patience on the test's clock. Only a test about
/// that limit takes it: any other that moves the clock would have to wait for every answer first.
fn start_watched() -> HeadlessSession {
    let session = start();
    session
        .clock()
        .opt_in_watchdog(Watchdog::named("broker.power_service_call"));
    session
}

/// Waits until `settled` holds of the queries still awaiting an answer.
fn wait_until_outstanding(
    session: &HeadlessSession,
    what: &str,
    settled: impl FnMut(&[&'static str]) -> bool,
) {
    // The service says what it awaits as it goes back to wait. The second whole turn begins only
    // after the first one said so, so what is read is not from before the test's last step.
    session.runtime.power.service_checkpoint().wait();
    session.runtime.power.service_checkpoint().wait();
    let guard = seeddesk_test_seal::hang_guard::deadline(HANG_GUARD);
    session.runtime.power.wait_until_outstanding(
        what,
        &|| seeddesk_test_seal::hang_guard::remaining(guard),
        settled,
    );
}

/// Moves the clock past the answer limit of `queries`, which the test holds back, once every
/// other query has been answered: those would run out of time with them.
fn let_expire(session: &mut HeadlessSession, queries: &[&str]) {
    let mut queries = queries.to_vec();
    queries.sort_unstable();
    wait_until_outstanding(session, "what the test holds back", |outstanding| {
        outstanding == queries
    });
    session.advance(ANSWER_LIMIT);
}

/// Lets the service's ordinary reading interval pass and the reading be answered.
fn read_again(session: &mut HeadlessSession) {
    session.advance(Duration::from_secs(5));
    wait_until_outstanding(session, "nothing", <[_]>::is_empty);
}

/// Has the desktop ask which sleep modes the host offers, as opening the Start menu does.
fn ask(session: &mut HeadlessSession) {
    session
        .runtime
        .handle_power_operation(PowerOperation::AskSleepModes);
}

fn lock_reasons(session: &HeadlessSession) -> Vec<String> {
    session
        .logged("session_locked")
        .iter()
        .map(|record| record["reason"].as_str().unwrap().to_owned())
        .collect()
}

/// The lasting record of the notice that SeedDesk, not a person, locked the screen.
fn told_of_precaution(session: &mut HeadlessSession) -> usize {
    session.settle();
    session.generation_state()["notifications"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|record| {
            record["notification"]["summary"] == PRECAUTIONARY_LOCK_SUMMARY
                && record["notification"]["body"] == PRECAUTIONARY_LOCK_BODY
        })
        .count()
}

/// Nobody is locked out because polkit took too long over a question: the modes are unavailable
/// until it answers, the delay that protects a real sleep stays held, and the late answer counts.
#[test]
fn an_unanswered_question_about_sleep_locks_nothing_and_keeps_the_sleep_delay() {
    seeddesk_test_seal::seal_test!();
    let mut session = start_watched();
    let (_program, _, id) = program(&mut session);
    let delay = held_delay(&session);
    session.services().hold_answers(&QUESTIONS);
    ask(&mut session);
    let_expire(&mut session, &OPEN_QUESTIONS);
    session.wait_for("the unanswered modes to count as unavailable", |session| {
        !session.power().suspend_available
    });

    let expired = session.logged("power_query_expired");
    assert_eq!(
        expired
            .iter()
            .map(|record| record["query"].as_str().unwrap())
            .collect::<Vec<_>>(),
        OPEN_QUESTIONS,
        "{expired:?}"
    );
    assert!(expired
        .iter()
        .all(|record| record["waited_ms"].as_u64().unwrap() >= 10_000));
    assert!(!locked(&session), "a slow answer locked the screen");
    assert!(session.power().connected);
    assert_eq!(session.power().display_power, DisplayPower::On);
    assert_eq!(session.runtime.wayland.focused_window, Some(id));
    assert_eq!(held_delay(&session), delay);
    assert!(boundaries(&session).is_empty());
    assert!(lock_reasons(&session).is_empty());

    session.services().release_answers();
    session.wait_for("the late answers", |session| {
        session.power().suspend_available && session.power().hibernate_available
    });
    assert_eq!(session.logged("power_query_slow").len(), 3);
    assert_eq!(held_delay(&session), delay);
    assert!(!locked(&session));
    assert_eq!(told_of_precaution(&mut session), 0);
}

/// The protection the questions must never cost: with one open, or already given up on, the
/// machine's announcement still has the session locked and dark before the delay is let go.
fn sleep_with_an_open_question_is_protected(expired: bool) {
    let mut session = start_watched();
    let (_program, _, id) = program(&mut session);
    let delay = held_delay(&session);
    session.services().hold_answers(&QUESTIONS);
    ask(&mut session);
    if expired {
        let_expire(&mut session, &OPEN_QUESTIONS);
        session.wait_for("the unanswered modes to count as unavailable", |session| {
            !session.power().suspend_available
        });
    } else {
        session.wait_for("the open questions", |session| {
            session.services().held_calls() == QUESTIONS.len()
        });
    }

    session.services().prepare_for_sleep(true);
    session.wait_for_the_power_thread("the sleep preparation", |power| power.preparing);
    assert!(
        delay_held(&session, delay),
        "the delay was let go before the broker protected the session"
    );
    let checkpoint = session.runtime.power.service_checkpoint();
    let watch = session.services().watch();
    let at_clear = Arc::new(Mutex::new(None));
    let observed = Arc::clone(&at_clear);
    session.harness().on_next_output_clear(move |state| {
        checkpoint.wait();
        *observed.lock().unwrap() = Some((
            watch.delay_held(delay),
            state.desktop_appearance.scene_plane,
            state.keyboard.current_focus().is_none(),
        ));
    });
    session.wait_for("the delay to be let go", |session| {
        !delay_held(session, delay)
    });
    assert_eq!(
        *at_clear.lock().unwrap(),
        Some((
            Some(true),
            crate::desktop_protocol::ScenePlane::Exclusive,
            true
        )),
        "the delay did not outlast the curtain"
    );
    assert_eq!(boundaries(&session), [(true, false, true)]);
    assert_eq!(lock_reasons(&session), ["sleep"]);
    assert!(locked(&session));
    assert_eq!(session.power().display_power, DisplayPower::Off);
    assert!(still_mapped(&session, id));

    session.services().prepare_for_sleep(false);
    session.services().release_answers();
    session.wait_for("the resume", |session| {
        session.power().resume_serial == 1 && session.power().sleep_delay
    });
    assert!(locked(&session));
    session.advance(WAKE_QUARANTINE);
    session.tap(keys::X);
    assert!(unlock(&mut session));
    assert_eq!(
        told_of_precaution(&mut session),
        0,
        "a sleep is not a disturbance"
    );
}

#[test]
fn a_sleep_while_a_question_about_sleep_is_open_is_protected_first() {
    seeddesk_test_seal::seal_test!();
    sleep_with_an_open_question_is_protected(false);
}

#[test]
fn a_sleep_after_a_question_about_sleep_ran_out_of_time_is_protected_first() {
    seeddesk_test_seal::seal_test!();
    sleep_with_an_open_question_is_protected(true);
}

/// Asserts what a disturbance leaves: the session locked before the delay went, for a reason the
/// journal names, and every program where it was.
fn assert_locked_by_disturbance(session: &HeadlessSession, window: u64) {
    assert!(locked(session), "the disturbance left the session open");
    assert_eq!(lock_reasons(session), ["disturbance"]);
    let boundaries = session.logged("power_sleep_boundary");
    assert_eq!(boundaries.len(), 1);
    assert_eq!(boundaries[0]["disturbed"], true);
    assert_eq!(boundaries[0]["preparing"], false);
    assert_eq!(boundaries[0]["secured"], true);
    assert_eq!(session.runtime.wayland.focused_window, None);
    assert!(still_mapped(session, window));
    assert_eq!(session.logged("power_sleep_delay_lost").len(), 1);
}

/// Whatever the broker waits in yields the moment protection is asked for, and it then looks for
/// the reason. Found missing, an interrupted desktop was restored before anything had locked it,
/// which is refused, and stayed broken.
#[test]
fn protection_is_never_asked_for_before_its_reason_can_be_read() {
    use crate::compositor::power_service::SESSION_PROTECTION;
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    session.settle();
    let asked = SESSION_PROTECTION.wake().unwrap();
    asked.clear().unwrap();
    let wait_until_asked = || {
        let guard = seeddesk_test_seal::hang_guard::deadline(HANG_GUARD);
        while !SESSION_PROTECTION.is_pending() {
            assert!(
                seeddesk_wait::ready(&*asked, seeddesk_wait::Interest::Readable, &|| {
                    seeddesk_test_seal::hang_guard::remaining(guard)
                })
                .unwrap(),
                "protection was never asked for"
            );
            asked.clear().unwrap();
        }
    };

    session.services().prepare_for_sleep(true);
    wait_until_asked();
    let state = session.runtime.power.service_state();
    assert!(state.preparing);
    assert_eq!(state.sleep_epoch, 1);
    session.wait_for("the protected sleep", |session| {
        session.power().display_power == DisplayPower::Off
    });
    assert!(!SESSION_PROTECTION.is_pending());
    session.services().prepare_for_sleep(false);
    session.wait_for("the resume", |session| {
        session.power().resume_serial == 1 && session.power().sleep_delay
    });

    session.services().restart_logind();
    wait_until_asked();
    let state = session.runtime.power.service_state();
    assert_eq!(state.sleep_epoch, 2);
    assert!(!state.preparing);
    session.wait_for("the new sleep delay", |session| {
        session.power().sleep_epoch == 2 && session.power().sleep_delay
    });
    assert!(
        !SESSION_PROTECTION.is_pending(),
        "a request outlived the protection it asked for"
    );
    assert!(session.logged("power_desktop_restore_failed").is_empty());
}

/// With logind's name gone it is unknown whether a sleep would still be announced. The clock
/// stands still throughout, so the new delay is asked for at once, not after a retry interval.
#[test]
fn a_restarted_logind_locks_and_the_sleep_delay_is_taken_again_at_once() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let (_program, _, id) = program(&mut session);
    let delay = held_delay(&session);
    session.services().restart_logind();
    session.wait_for("a new sleep delay", |session| {
        locked(session)
            && !delay_held(session, delay)
            && session.power().sleep_delay
            && session.power().suspend_available
    });
    assert_locked_by_disturbance(&session, id);
    assert_ne!(held_delay(&session), delay);
    let acquired = session.logged("power_sleep_delay_acquired");
    assert_eq!(acquired.len(), 2);
    assert!(acquired[0]["missing_ms"].is_null());
    assert_eq!(acquired[1]["missing_ms"], 0);

    assert_eq!(told_of_precaution(&mut session), 0, "not behind the lock");
    assert!(unlock(&mut session));
    session.wait_for("the notice", |session| told_of_precaution(session) == 1);
    session.chord(&[keys::LEFT_META], keys::L);
    session.wait_for("the person's own lock", |session| locked(session));
    // Passwords are taken only a moment apart.
    session.advance(Duration::from_secs(1));
    assert!(unlock(&mut session));
    assert_eq!(told_of_precaution(&mut session), 1, "told once");
    assert_eq!(lock_reasons(&session), ["disturbance"]);
}

/// Unlike a question about sleep, logind's list of inhibitors waits for nobody: without it logind
/// itself no longer answers.
#[test]
fn a_silent_logind_locks_and_the_journal_names_the_query() {
    seeddesk_test_seal::seal_test!();
    let mut session = start_watched();
    let (_program, _, id) = program(&mut session);
    let delay = held_delay(&session);
    session.services().hold_answers(&["ListInhibitors"]);
    session.advance(Duration::from_secs(5));
    let_expire(&mut session, &["list_inhibitors"]);
    session.wait_for("the lock", |session| {
        locked(session) && !delay_held(session, delay)
    });
    assert_locked_by_disturbance(&session, id);
    assert_eq!(
        session.logged("power_query_expired")[0]["query"],
        "list_inhibitors"
    );
    assert!(session.logged("power_service_unavailable")[0]["error"]
        .as_str()
        .unwrap()
        .contains("list_inhibitors"));
    session.services().release_answers();
    assert!(unlock(&mut session));
    session.wait_for("the notice", |session| told_of_precaution(session) == 1);
}

#[test]
fn a_lost_system_bus_locks() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let (_program, _, id) = program(&mut session);
    session
        .power_services
        .as_mut()
        .expect("the session was started with power services")
        .end_bus();
    session.wait_for("the lock", |session| {
        locked(session) && session.logged("power_sleep_delay_lost").len() == 1
    });
    assert_locked_by_disturbance(&session, id);
    assert!(!session.power().connected);
    assert!(unlock(&mut session));
    session.wait_for("the notice", |session| told_of_precaution(session) == 1);
}

/// Waits, on whichever thread calls it, until session protection is asked for.
fn wait_until_protection_asked() {
    use crate::compositor::power_service::SESSION_PROTECTION;
    let asked = SESSION_PROTECTION.wake().unwrap();
    let guard = seeddesk_test_seal::hang_guard::deadline(HANG_GUARD);
    while !SESSION_PROTECTION.is_pending() {
        assert!(
            seeddesk_wait::ready(&*asked, seeddesk_wait::Interest::Readable, &|| {
                seeddesk_test_seal::hang_guard::remaining(guard)
            })
            .unwrap(),
            "protection was never asked for"
        );
        asked.clear().unwrap();
    }
}

/// A poll that read the power services just before they went away can still be handing the
/// desktop their earlier news when protection is asked for, and that exchange yields. The desktop
/// is restored once the disturbance that asked for protection has locked the session. Restored at
/// once, it met the protection still pending, failed, and stayed broken.
#[test]
fn a_disturbance_while_power_news_is_handed_over_locks_before_the_desktop_is_restored() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let (_program, _, id) = program(&mut session);
    session.settle();
    let restart = session.services().logind_restarter();
    session.harness().on_next_power_changed(move || {
        restart();
        wait_until_protection_asked();
    });
    session.services().change_profile(PowerProfile::PowerSaver);
    session.wait_for("the lock", |session| {
        locked(session) && session.logged("power_sleep_delay_lost").len() == 1
    });

    let failures = session.logged("desktop_event_failed");
    assert_eq!(failures.len(), 1, "{failures:?}");
    assert_eq!(failures[0]["source"], "power_changed", "{failures:?}");
    assert!(
        failures[0]["error"]
            .as_str()
            .unwrap()
            .contains("yielded to session protection"),
        "{failures:?}"
    );
    assert_locked_by_disturbance(&session, id);
    assert!(session.logged("power_desktop_restore_failed").is_empty());
    assert_eq!(session.logged("power_desktop_restored").len(), 1);
    assert!(session.runtime.wayland.desktop_error.is_none());
    assert!(unlock(&mut session));
    session.wait_for("the notice", |session| told_of_precaution(session) == 1);
}

/// The delay waits behind polkit too. Giving up on the request and asking again would only put it
/// at the end of the line, so the first late answer is the one that is held.
#[test]
fn a_sleep_delay_polkit_is_slow_to_grant_is_held_as_soon_as_it_is_granted() {
    seeddesk_test_seal::seal_test!();
    let mut session = start_watched();
    let before = held_delay(&session);
    session.services().hold_answers(&["Inhibit"]);
    session.services().restart_logind();
    session.wait_for("the lock", |session| {
        locked(session) && !delay_held(session, before)
    });
    assert!(unlock(&mut session));
    session.wait_for("the request for a new delay", |session| {
        session.services().held_calls() > 0
    });
    // Whether the lid is asked for as well depends on whether the desktop, which claims it only
    // while sleep is protected, withdrew its claim before the new connection stood.
    wait_until_outstanding(&session, "inhibitors", |outstanding| {
        outstanding.contains(&"take_sleep_delay")
            && outstanding.contains(&"take_power_key")
            && outstanding.iter().all(|query| query.starts_with("take_"))
    });
    let waiting = session.services().held_calls();
    session.advance(ANSWER_LIMIT);
    session.wait_for("the request to run out of time", |session| {
        session
            .logged("power_query_expired")
            .iter()
            .any(|record| record["query"] == "take_sleep_delay")
    });
    assert!(!locked(&session), "a slow grant locked the screen again");
    assert_eq!(session.services().held_calls(), waiting);
    session.services().release_answers();
    session.wait_for("the granted delay", |session| session.power().sleep_delay);
    held_delay(&session);
    let acquired = session.logged("power_sleep_delay_acquired");
    assert_eq!(acquired.last().unwrap()["missing_ms"], 10_000);
    assert_eq!(lock_reasons(&session), ["disturbance"]);
}

/// Each question makes the host's polkit grow, so no clock asks them: only the Start menu, a
/// resume, the sleep itself, and a blocker that withheld the modes and went.
#[test]
fn the_host_is_asked_about_sleep_only_when_the_answer_is_needed() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let asked =
        |session: &HeadlessSession| QUESTIONS.map(|question| session.services().calls(question));
    assert_eq!(asked(&session), [1, 1, 1]);
    let polls = session.services().calls("ListInhibitors");
    for _ in 0..12 {
        read_again(&mut session);
    }
    assert!(
        session.services().calls("ListInhibitors") >= polls + 12,
        "the ordinary readings stopped"
    );
    assert_eq!(asked(&session), [1, 1, 1], "a clock asked");
    session.services().end_other_login();
    read_again(&mut session);
    assert_eq!(asked(&session), [1, 1, 1], "nothing was withheld");

    session.tap(keys::LEFT_META);
    session.wait_for("the Start menu's questions", |session| {
        asked(session) == [2, 2, 2]
    });
    session.tap(keys::LEFT_META);
    session.settle();

    session.services().prepare_for_sleep(true);
    session.wait_for("the protected sleep", |session| {
        session.power().display_power == DisplayPower::Off
    });
    session.services().prepare_for_sleep(false);
    session.wait_for("the questions after the resume", |session| {
        asked(session) == [3, 3, 3]
    });

    session.services().block_sleep(true);
    read_again(&mut session);
    ask(&mut session);
    session.wait_for("the withheld modes", |session| {
        !session.power().suspend_available
    });
    assert_eq!(asked(&session), [4, 4, 4]);
    session.services().block_sleep(false);
    read_again(&mut session);
    session.wait_for("the modes the blocker withheld", |session| {
        session.power().suspend_available
    });
    assert_eq!(asked(&session), [5, 5, 5]);
}

/// Directly before sleeping the mode is asked about once more: an answer from when the menu last
/// opened may have changed, and one that never comes must not leave the request hanging.
#[test]
fn a_sleep_action_rests_on_a_fresh_answer() {
    seeddesk_test_seal::seal_test!();
    let mut session = start_watched();
    session.chord(&[keys::LEFT_META], keys::L);
    session.wait_for("the lock curtain", |session| locked(session));
    let sleep = |session: &mut HeadlessSession, request| {
        session
            .runtime
            .handle_power_operation(PowerOperation::Suspend { request });
    };
    let answered = |session: &mut HeadlessSession, request| {
        session.wait_for("the sleep action's result", |session| {
            session
                .power()
                .last_result
                .is_some_and(|result| result.request == request)
        });
        session.power().last_result.unwrap().outcome
    };

    sleep(&mut session, 701);
    assert_eq!(answered(&mut session, 701), PowerOutcome::Accepted);
    assert_eq!(session.services().calls("CanSuspend"), 2);
    assert_eq!(session.services().calls("CanHibernate"), 1);
    assert_eq!(session.services().suspends(), [1]);

    session.services().block_sleep(true);
    sleep(&mut session, 702);
    assert_eq!(answered(&mut session, 702), PowerOutcome::Unavailable);
    session.services().block_sleep(false);
    ask(&mut session);
    session.wait_for("the offered mode", |session| {
        session.power().suspend_available
    });

    session.services().hold_answers(&["CanSuspend"]);
    sleep(&mut session, 703);
    let_expire(&mut session, &["can_suspend"]);
    assert_eq!(answered(&mut session, 703), PowerOutcome::Failed);
    assert_eq!(
        session.services().suspends(),
        [1],
        "an unanswered mode slept"
    );
    assert!(locked(&session));
    held_delay(&session);
    session.services().release_answers();
}

/// A machine that slept for another reason while a sleep action waited for its answer stays awake
/// once somebody woke it: the action is over, not owed.
#[test]
fn a_sleep_action_overtaken_by_another_sleep_is_not_carried_out_after_the_resume() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    session.chord(&[keys::LEFT_META], keys::L);
    session.wait_for("the lock curtain", |session| locked(session));
    session.services().hold_answers(&["CanSuspend"]);
    session
        .runtime
        .handle_power_operation(PowerOperation::Suspend { request: 704 });
    session.wait_for("the question before the sleep", |session| {
        session.services().held_calls() == 1
    });
    session.services().prepare_for_sleep(true);
    session.wait_for("the overtaken action's result", |session| {
        session
            .power()
            .last_result
            .is_some_and(|result| result.request == 704)
            && session.power().display_power == DisplayPower::Off
    });
    assert_eq!(
        session.power().last_result.unwrap().outcome,
        PowerOutcome::Busy
    );
    session.services().prepare_for_sleep(false);
    session.services().release_answers();
    session.wait_for("the resume and its answers", |session| {
        session.power().resume_serial == 1
            && session.power().sleep_delay
            && session.services().held_calls() == 0
            && session.services().calls("CanHibernate") == 2
    });
    wait_until_outstanding(&session, "nothing", <[_]>::is_empty);
    assert!(session.services().suspends().is_empty());
}
