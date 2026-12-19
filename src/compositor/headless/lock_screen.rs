//! A passphrase typed at the lock screen while programs come and go behind
//! it, end to end on a headless session.
//!
//! This is what the desktop VM layer's `pam-unlock` case asserted with a
//! pointer-locking Wayland probe mapped and removed between the passphrase's
//! characters: a window mapping behind the curtain, and the same window going
//! away, are ordinary changes to the live client state the broker hands the
//! generation, and neither may end the credential check that is asking, lose a
//! character already typed into its question, hand the program the keyboard,
//! or replace the generation holding the characters. Here the broker's own
//! prompt-and-respond exchange runs against the harness's passphrase
//! (`credentials.rs`); what a real PAM stack and helper do stays with the VM
//! case.
//!
//! So does a reload refused while the lock screen holds half a passphrase,
//! which the VM case asserted from the journal around a corrupted canonical
//! reference: here the reference is the session's own, and the broker's log
//! and every generation's standard error are captured to be searched for the
//! half-typed secret.

use super::probe::*;
use super::*;
use crate::widget_inspection::{
    WidgetAuthentication, WidgetAuthenticationPhase, WidgetAuthenticationResult,
};

fn lock_screen_up(session: &HeadlessSession) -> bool {
    session.runtime.wayland.desktop_appearance.scene_plane == ScenePlane::Exclusive
}

fn authentication(session: &mut HeadlessSession) -> WidgetAuthentication {
    session
        .ui_inventory()
        .sources
        .into_iter()
        .find(|source| source.window.is_none())
        .and_then(|source| source.authentication)
        .expect("the desktop publishes its lock screen's credential conversation")
}

/// The credential check the broker is holding open, as `(attempt, token,
/// cancelled)`: a check that finished, or one started in its place, is
/// another answer.
fn open_check(session: &HeadlessSession) -> Option<(u64, u64, bool)> {
    session
        .runtime
        .authentication
        .password()
        .active
        .as_ref()
        .map(|active| (active.attempt, active.token, active.cancelled))
}

fn heard_the_keyboard(probe: &Probe) -> bool {
    probe.state.events.iter().any(|event| {
        matches!(
            event,
            ProbeEvent::KeyboardEnter { .. } | ProbeEvent::Key { .. }
        )
    })
}

/// Guards that a pointer-locking app mapping/unmapping behind the lock screen neither steals
/// keyboard focus nor resets the open credential check across a split passphrase.
#[test]
fn a_passphrase_typed_while_a_program_comes_and_goes_behind_the_lock_is_one_answer() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start(&[VirtualDisplay::new("Virtual-1", 1280, 800)]);
    let generation = session.generation_process_id();

    session.chord(&[keys::LEFT_META], keys::L);
    assert!(lock_screen_up(&session), "Super+L did not lock the desktop");
    // Enter at a screen asking nothing opens one attempt, and the check asks
    // its masked question.
    session.tap(keys::ENTER);
    session.wait_for("the credential check to ask its question", |session| {
        authentication(session).phase == WidgetAuthenticationPhase::Prompt
    });
    let asked = authentication(&mut session);
    assert_eq!(
        asked.prompt.map(|prompt| prompt.masked),
        Some(true),
        "the lock screen's question is not a masked one"
    );
    assert!(asked.input_ready, "the lock screen's field takes no input");
    let check = open_check(&session).expect("the broker holds no credential check open");
    assert!(!check.2, "the check that asked was already cancelled");
    let unchanged = |session: &mut HeadlessSession, when: &str| {
        assert_eq!(
            open_check(session),
            Some(check),
            "{when}, the credential check that asked was ended or replaced"
        );
        assert_eq!(
            authentication(session),
            asked,
            "{when}, the lock screen's conversation changed"
        );
        assert_eq!(
            session.generation_process_id(),
            generation,
            "{when}, the desktop generation holding the typed characters was replaced"
        );
        assert!(lock_screen_up(session), "{when}, the lock screen went down");
    };

    let (first, rest) = HEADLESS_PASSPHRASE.split_at(2);
    let (second, last) = rest.split_at(2);
    session.type_text(first);

    let mut program = session.connect();
    let behind = program.create_window(&mut session, "Behind the lock", (640, 480), None);
    program.lock_pointer(&mut session, behind);
    let window = session.window_id("Behind the lock");
    assert!(
        session
            .runtime
            .wayland
            .windows
            .iter()
            .any(|record| record.id == window && record.mapped),
        "the program's window never mapped behind the lock screen"
    );
    assert_ne!(
        session.runtime.wayland.focused_window,
        Some(window),
        "the window mapped behind the lock screen took the focus"
    );
    unchanged(&mut session, "once a window mapped behind the lock screen");

    session.type_text(second);
    session.roundtrip(&mut program);
    assert!(
        !heard_the_keyboard(&program),
        "the program behind the lock screen was given the keyboard"
    );
    program.disconnect(&mut session);
    assert!(
        !session
            .runtime
            .wayland
            .windows
            .iter()
            .any(|record| record.id == window && record.shell.alive()),
        "the window of the program that went away is still on the desktop"
    );
    unchanged(
        &mut session,
        "once the program behind the lock screen went away",
    );

    session.type_text(last);
    unchanged(&mut session, "once the whole passphrase was typed");
    session.tap(keys::ENTER);
    session.wait_for("the lock screen to accept its passphrase", |session| {
        !lock_screen_up(session)
    });
    assert_eq!(
        open_check(&session),
        None,
        "the credential check stayed open after it unlocked the desktop"
    );
}

fn lock_and_ask(session: &mut HeadlessSession) -> WidgetAuthentication {
    session.chord(&[keys::LEFT_META], keys::L);
    assert!(lock_screen_up(session), "Super+L did not lock the desktop");
    session.tap(keys::ENTER);
    session.wait_for("the credential check to ask its question", |session| {
        authentication(session).phase == WidgetAuthenticationPhase::Prompt
    });
    let asked = authentication(session);
    assert_eq!(asked.prompt.map(|prompt| prompt.masked), Some(true));
    asked
}

/// Security boundary test: a refused reload while typing a passphrase cancels the open check on
/// candidate prep without leaking typed secrets to store, state, or logs, and unlocks after the
/// cooldown floor.
#[test]
fn a_reload_refused_while_the_lock_screen_holds_half_a_passphrase_ends_the_check_unexposed() {
    seeddesk_test_seal::seal_test!();
    const SECRET: &str = "SeedDeskPamReloadPartial734";
    let mut session = HeadlessSession::start_with(
        HeadlessStart::new(&[VirtualDisplay::new("Virtual-1", 1280, 800)]).capture_logs(),
    );
    let generation = session.generation_process_id();
    let broker = session.session_id().to_owned();
    let asked = lock_and_ask(&mut session);
    session.type_text(SECRET);
    let check = open_check(&session).expect("the broker holds no credential check open");
    assert!(!check.2);
    // Keep the real check waiting after the broker withdraws its sender, so
    // reload refusal cannot accidentally stand in for worker completion.
    let mut held_controls = Some(
        session
            .runtime
            .authentication
            .password()
            .active
            .as_ref()
            .and_then(|active| active.controls.as_ref())
            .expect("the original credential check's control sender")
            .clone(),
    );

    let refusals = session.logged("desktop_reload_failed").len();
    let finished = session
        .logged("session_authentication_helper_finished")
        .len();
    session.write_canonical_reference("invalid-pam-reload\n");
    session.press_reload();

    assert_eq!(
        session.logged("desktop_reload_failed").len(),
        refusals + 1,
        "the reload was not refused"
    );
    assert_eq!(open_check(&session), Some((check.0, check.1, true)));
    assert_eq!(
        session
            .logged("session_authentication_helper_finished")
            .len(),
        finished,
        "the retained credential worker completed before its sender was released"
    );
    session.wait_for(
        "the original cancelled credential worker to finish",
        |session| {
            if let Some(pending) = open_check(session) {
                assert_eq!(
                    pending,
                    (check.0, check.1, true),
                    "the cancelled credential check was replaced while retiring"
                );
                // Release only after the wait has observed the actual pending
                // worker. A later turn must consume its tokened Finished update.
                drop(held_controls.take());
                false
            } else {
                assert!(
                    held_controls.is_none(),
                    "retirement never observed the held worker"
                );
                true
            }
        },
    );
    let ended = session.logged("session_authentication_helper_finished");
    assert_eq!(
        ended.len(),
        finished + 1,
        "the credential check never ended"
    );
    assert_eq!(
        ended.last().map(|line| line["cancelled"].clone()),
        Some(serde_json::Value::Bool(true)),
        "the credential check ended as something other than cancelled"
    );
    assert_eq!(
        open_check(&session),
        None,
        "a credential check is still open"
    );
    let conversation = authentication(&mut session);
    assert_ne!(
        conversation.phase,
        WidgetAuthenticationPhase::Prompt,
        "the lock screen still asks the withdrawn question"
    );
    assert_eq!(
        conversation
            .completion
            .map(|completion| (completion.attempt, completion.result)),
        Some((
            asked.attempt.expect("the attempt that asked"),
            WidgetAuthenticationResult::Cancelled
        )),
        "the lock screen does not say the attempt was cancelled"
    );
    assert!(
        lock_screen_up(&session),
        "the refused reload unlocked the desktop"
    );
    assert_eq!(session.generation_process_id(), generation);
    assert_eq!(session.session_id(), broker);
    assert!(session.broker_running());

    let store = fs::read(session.directory().join("desktop.json")).unwrap_or_default();
    for (place, text) in [
        (
            "the durable store",
            String::from_utf8_lossy(&store).into_owned(),
        ),
        (
            "the desktop state the broker holds",
            format!(
                "{}{}",
                session.generation_state(),
                session.runtime.wayland.desktop_persistent_state
            ),
        ),
        (
            "what the broker and the generation logged",
            session.captured_logs(),
        ),
        (
            "the desktop's inventory",
            serde_json::to_string(&session.ui_inventory()).expect("an inventory"),
        ),
    ] {
        assert!(
            !text.contains(SECRET),
            "the half-typed passphrase reached {place}"
        );
    }

    let ready = session
        .runtime
        .authentication
        .password()
        .ready_at
        .expect("the ended check set the floor for the next");
    let floor = ready.saturating_duration_since(crate::clock::behaviour());
    assert!(
        !floor.is_zero(),
        "no floor stands after the cancelled check"
    );
    session.tap(keys::ESCAPE);
    session.tap(keys::ENTER);
    assert_eq!(
        open_check(&session),
        None,
        "a credential check started before the floor had passed"
    );
    // The lock screen counts the broker's floor down on its own wake-ups,
    // and takes Enter only once its count has run out too.
    session.advance_in_steps(floor + Duration::from_secs(1), Duration::from_millis(50));
    session.tap(keys::ESCAPE);
    session.tap(keys::ENTER);
    session.wait_for("a fresh question after the floor", |session| {
        authentication(session).phase == WidgetAuthenticationPhase::Prompt
    });
    let fresh = open_check(&session).expect("a fresh credential check");
    assert_ne!(fresh.1, check.1, "the withdrawn check came back");
    session.type_text(HEADLESS_PASSPHRASE);
    session.tap(keys::ENTER);
    session.wait_for("the fresh question to unlock", |session| {
        !lock_screen_up(session)
    });
    assert_eq!(session.generation_process_id(), generation);
}

fn scripted_password(session: &HeadlessSession) -> super::credentials::ScriptedPassword {
    match &session.runtime.authentication.check {
        CredentialCheck::Scripted { password, .. } => password.clone(),
        CredentialCheck::Pam => unreachable!("a headless session scripts its credentials"),
    }
}

fn ask_prompt(session: &mut HeadlessSession, masked: bool) -> WidgetAuthentication {
    session.tap(keys::ENTER);
    session.wait_for("the credential check to ask its question", |session| {
        authentication(session).phase == WidgetAuthenticationPhase::Prompt
    });
    let asked = authentication(session);
    assert_eq!(asked.prompt.map(|prompt| prompt.masked), Some(masked));
    asked
}

#[test]
fn cancelling_a_submitted_password_with_escape_counts_as_refused_and_escalates_delay() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start(&[VirtualDisplay::new("Virtual-1", 1280, 800)]);
    let password = scripted_password(&session);
    password.hold_after_answer(true);

    session.chord(&[keys::LEFT_META], keys::L);
    assert!(lock_screen_up(&session), "Super+L did not lock the desktop");

    for expected_rejections in 1u32..=5 {
        let expected_cooldown = session_authentication_cooldown(expected_rejections);
        ask_prompt(&mut session, true);
        session.type_text("wrong-passphrase");
        session.tap(keys::ENTER);
        session.wait_for("the password helper to receive the answer", |_| {
            password.waiting()
        });
        assert_eq!(
            session.runtime.authentication.password().rejections,
            expected_rejections - 1,
            "rejections moved before the cancelled helper finished"
        );

        session.tap(keys::ESCAPE);
        assert!(lock_screen_up(&session));
        assert!(
            open_check(&session).is_some_and(|(_, _, cancelled)| cancelled),
            "Escape did not mark the active password check cancelled"
        );

        // While the cancelled answered helper is still unwinding, the broker
        // already defers new attempts by the next rejection level.
        session.tap(keys::ENTER);
        session.wait_for(
            "the broker to defer with the next cooldown while unwinding",
            |session| {
                session.generation_state()["lock"]["cooldown_micros"].as_u64()
                    == Some(micros_of(expected_cooldown))
            },
        );
        assert!(
            open_check(&session).is_some_and(|(_, _, cancelled)| cancelled),
            "a second check started while the cancelled helper was still running"
        );

        // Let the generation's deferral countdown clear while the helper is
        // still held, then let the helper finish so `ready_at` is charged from
        // its actual exit.
        session.advance_in_steps(
            expected_cooldown + Duration::from_secs(1),
            Duration::from_millis(50),
        );
        assert!(authentication(&mut session).can_begin);
        assert!(password.release(), "held password helper vanished");
        session.wait_for("the cancelled password helper to finish", |session| {
            open_check(session).is_none()
        });

        assert_eq!(
            session.runtime.authentication.password().rejections,
            expected_rejections,
            "cancelling after submitting an answer did not raise rejections"
        );
        let ready = session
            .runtime
            .authentication
            .password()
            .ready_at
            .expect("the ended check set the next admission floor");
        assert_eq!(
            ready.saturating_duration_since(crate::clock::behaviour()),
            expected_cooldown,
            "the post-exit floor did not match rejection level {expected_rejections}"
        );

        let early_margin = Duration::from_millis(250);
        session.advance_in_steps(expected_cooldown - early_margin, Duration::from_millis(50));
        session.tap(keys::ENTER);
        session.wait_for(
            "the broker to enforce the remaining post-exit floor",
            |session| {
                session.generation_state()["lock"]["cooldown_micros"].as_u64()
                    == Some(micros_of(early_margin))
            },
        );
        assert_eq!(
            open_check(&session),
            None,
            "a new check started before the escalated floor expired"
        );

        session.advance_in_steps(
            early_margin + Duration::from_secs(1),
            Duration::from_millis(50),
        );
        assert!(authentication(&mut session).can_begin);
    }

    password.hold_after_answer(false);
    ask_prompt(&mut session, true);
    session.type_text(HEADLESS_PASSPHRASE);
    session.tap(keys::ENTER);
    session.wait_for("the accepted passphrase to unlock", |session| {
        !lock_screen_up(session)
    });
    assert_eq!(session.runtime.authentication.password().rejections, 0);
}

#[test]
fn cancelling_a_submitted_correct_password_with_escape_stays_locked_and_counts_as_refused() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start(&[VirtualDisplay::new("Virtual-1", 1280, 800)]);
    let password = scripted_password(&session);
    password.hold_after_answer(true);

    session.chord(&[keys::LEFT_META], keys::L);
    ask_prompt(&mut session, true);
    session.type_text(HEADLESS_PASSPHRASE);
    session.tap(keys::ENTER);
    session.wait_for("the password helper to receive the answer", |_| {
        password.waiting()
    });

    session.tap(keys::ESCAPE);
    assert!(password.release());
    session.wait_for("the cancelled password helper to finish", |session| {
        open_check(session).is_none()
    });

    assert!(
        lock_screen_up(&session),
        "a withdrawn passphrase unlocked the session"
    );
    assert_eq!(session.runtime.authentication.password().rejections, 1);
    let ready = session
        .runtime
        .authentication
        .password()
        .ready_at
        .expect("the ended check set a floor");
    assert_eq!(
        ready.saturating_duration_since(crate::clock::behaviour()),
        session_authentication_cooldown(1)
    );
}

/// Guards that auto-acknowledging an informational PAM message does not count as answering a prompt
/// if cancelled before an interactive question.
#[test]
fn cancelling_before_answering_keeps_rejection_count_even_after_information_prompt() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start(&[VirtualDisplay::new("Virtual-1", 1280, 800)]);
    let password = scripted_password(&session);
    password.set_leading_information(Some("Hardware notice"));
    password.hold_after_answer(true);

    session.chord(&[keys::LEFT_META], keys::L);
    ask_prompt(&mut session, true);
    session.type_text("half");
    session.tap(keys::ESCAPE);
    session.wait_for("the unanswered password helper to finish", |session| {
        open_check(session).is_none()
    });
    assert_eq!(
        session.runtime.authentication.password().rejections,
        0,
        "an informational acknowledgement counted as an answered password"
    );
    let ready = session
        .runtime
        .authentication
        .password()
        .ready_at
        .expect("the ended check set the minimum floor");
    assert_eq!(
        ready.saturating_duration_since(crate::clock::behaviour()),
        MIN_AUTHENTICATION_INTERVAL
    );

    session.advance_in_steps(
        MIN_AUTHENTICATION_INTERVAL + Duration::from_secs(1),
        Duration::from_millis(50),
    );
    password.set_leading_information(None);
    password.set_visible_question(true);
    ask_prompt(&mut session, false);
    session.type_text("visible-guess");
    session.tap(keys::ENTER);
    session.wait_for("the visible-prompt helper to receive the answer", |_| {
        password.waiting()
    });
    session.tap(keys::ESCAPE);
    assert!(password.release());
    session.wait_for("the cancelled visible-prompt helper to finish", |session| {
        open_check(session).is_none()
    });
    assert_eq!(session.runtime.authentication.password().rejections, 1);
    let ready = session
        .runtime
        .authentication
        .password()
        .ready_at
        .expect("the ended check set the level-1 floor");
    assert_eq!(
        ready.saturating_duration_since(crate::clock::behaviour()),
        session_authentication_cooldown(1)
    );

    // An unanswered cancellation when rejections is already 1 leaves it at 1
    // instead of bumping it to 2.
    session.advance_in_steps(
        session_authentication_cooldown(1) + Duration::from_secs(1),
        Duration::from_millis(50),
    );
    password.set_visible_question(false);
    ask_prompt(&mut session, true);
    session.type_text("half");
    session.tap(keys::ESCAPE);
    session.wait_for("the second unanswered helper to finish", |session| {
        open_check(session).is_none()
    });
    assert_eq!(session.runtime.authentication.password().rejections, 1);
    let ready = session
        .runtime
        .authentication
        .password()
        .ready_at
        .expect("the ended check kept the level-1 floor");
    assert_eq!(
        ready.saturating_duration_since(crate::clock::behaviour()),
        session_authentication_cooldown(1)
    );
}
