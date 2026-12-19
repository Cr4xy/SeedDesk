//! The machine locking and unlocking the login the desktop runs inside, and
//! Switch user, end to end on a headless session with logind and a display
//! manager stood in for ([`HeadlessStart::display_manager`],
//! `power_services.rs`).
//!
//! What a live login gets from them: `loginctl lock-session`, or a display
//! manager switching users, has logind send the login `Lock`, and the lock
//! screen goes up as it does before sleep, with the displays left on; the
//! machine is told the login is locked through its locked hint, which is what
//! a display manager reads before it leaves the login behind its greeter;
//! logind's `Unlock` lifts the screen again; and the lock screen's Switch user
//! button, which only a login a display manager opened shows, asks that
//! display manager for its greeter. What a real LightDM does with the request
//! — the VT switch and the way back — needs a real machine.

use super::power_services::PowerServices;
use super::probe::*;
use super::*;
use crate::desktop_protocol::DisplayPower;

const SETTLE: Duration = Duration::from_millis(500);

fn start(start: HeadlessStart) -> HeadlessSession {
    let mut session = HeadlessSession::start_with(start.capture_logs());
    session.wait_for(
        "the broker to tell logind the login is unlocked",
        |session| services(session).locked_hints() == [false],
    );
    session
}

fn display() -> HeadlessStart {
    HeadlessStart::default_display()
}

fn services(session: &HeadlessSession) -> &PowerServices {
    session
        .power_services
        .as_ref()
        .expect("the session was started with power services")
}

fn lock_screen(session: &HeadlessSession) -> bool {
    session.runtime.wayland.desktop_appearance.lock_screen
}

/// A program with one window, which has the keyboard.
fn program(session: &mut HeadlessSession) -> (Probe, u64) {
    let mut program = session.connect();
    program.create_window(session, "Program", (640, 480), None);
    let id = session.click_window_titled("Program");
    session.roundtrip(&mut program);
    assert_eq!(
        session.runtime.wayland.focused_window,
        Some(id),
        "the program's window did not take the keyboard"
    );
    (program, id)
}

fn switch_user_buttons(session: &mut HeadlessSession) -> Vec<WidgetInventoryNode> {
    session
        .inventory()
        .all(|node| node.role == "button" && node.label == "Switch user")
        .into_iter()
        .map(|(_, node)| node.clone())
        .collect()
}

#[test]
fn the_machine_locks_and_unlocks_the_login_and_is_told_whether_it_is_locked() {
    seeddesk_test_seal::seal_test!();
    let mut session = start(display().power_services());
    assert!(
        !performance::recorder().private_input(),
        "private_input must be false after an ordinary start"
    );
    let (_program, window) = program(&mut session);

    services(&session).lock_login();
    session.wait_for("the lock screen logind asked for", |session| {
        lock_screen(session)
    });
    assert!(
        performance::recorder().private_input(),
        "a machine lock must raise the recorder's private-input mark"
    );
    assert_eq!(
        session.runtime.wayland.desktop_appearance.scene_plane,
        ScenePlane::Exclusive
    );
    assert_eq!(
        session.runtime.wayland.focused_window, None,
        "the program kept the keyboard behind the lock screen"
    );
    assert_eq!(
        session.runtime.wayland.desktop_power.display_power,
        DisplayPower::On,
        "a lock the machine asked for while awake left the displays dark"
    );
    session.wait_for("the broker to tell logind the login is locked", |session| {
        services(session).locked_hints() == [false, true]
    });
    assert!(
        switch_user_buttons(&mut session).is_empty(),
        "a login no display manager opened offers Switch user"
    );

    services(&session).unlock_login();
    session.wait_for("logind's unlock to lift the lock screen", |session| {
        !lock_screen(session)
    });
    assert!(
        !performance::recorder().private_input(),
        "unlocking the login must lower the recorder's private-input mark"
    );
    assert!(
        performance::recorder().take_private_interval(),
        "the unlock interval must still drain as private"
    );
    assert!(
        !performance::recorder().take_private_interval(),
        "the following interval must no longer be marked private"
    );
    assert_eq!(
        session.runtime.wayland.focused_window,
        Some(window),
        "the window that had the keyboard did not get it back"
    );
    session.wait_for(
        "the broker to tell logind the login is unlocked",
        |session| services(session).locked_hints() == [false, true, false],
    );
}

#[test]
fn every_lock_locks_the_desktop_seeddesk_was_started_from_and_no_other_login() {
    seeddesk_test_seal::seal_test!();
    let mut session = start(display().power_services());
    assert!(
        services(&session).others_locked().is_empty(),
        "an unlocked desktop locked another login"
    );

    // Super+L: Ctrl+Alt+F<n> from the lock screen reaches the desktop it was
    // started from, so that desktop locks too — and nothing else does.
    session.chord(&[keys::LEFT_META], keys::L);
    assert!(lock_screen(&session), "Super+L did not lock the desktop");
    session.wait_for("the starting desktop to be asked to lock", |session| {
        !services(session).others_locked().is_empty()
    });
    session.advance(SETTLE);
    assert_eq!(
        services(&session).others_locked(),
        [power_services::STARTING_DESKTOP],
        "the lock asked other than exactly the starting desktop, once (another account's login is {}, a login on no seat is {})",
        power_services::OTHER_ACCOUNT,
        power_services::SEATLESS,
    );

    services(&session).unlock_login();
    session.wait_for("logind's unlock to lift the lock screen", |session| {
        !lock_screen(session)
    });
    session.wait_for(
        "the broker to tell logind the login is unlocked",
        |session| services(session).locked_hints() == [false, true, false],
    );

    services(&session).lock_login();
    session.wait_for("the lock screen logind asked for", |session| {
        lock_screen(session)
    });
    session.wait_for(
        "the starting desktop to be asked to lock again",
        |session| services(session).others_locked().len() == 2,
    );
    session.advance(SETTLE);
    assert_eq!(
        services(&session).others_locked(),
        [
            power_services::STARTING_DESKTOP,
            power_services::STARTING_DESKTOP
        ]
    );
}

#[test]
fn an_unlock_for_a_login_that_is_not_locked_changes_nothing() {
    seeddesk_test_seal::seal_test!();
    let mut session = start(display().power_services());
    let (_program, _window) = program(&mut session);
    services(&session).unlock_login();
    session.wait_for("the broker to take the unlock", |session| {
        !session.logged("login_unlock_requested").is_empty()
    });
    // A later lock is still the one that raises the screen: the unlock that
    // came first is not kept to lift it.
    services(&session).lock_login();
    session.wait_for("the lock screen logind asked for", |session| {
        lock_screen(session)
    });
    session.advance(SETTLE);
    assert!(
        lock_screen(&session),
        "an earlier unlock lifted a later lock"
    );
    assert_eq!(session.runtime.wayland.focused_window, None);
}

#[test]
fn switch_user_asks_the_display_manager_for_its_greeter_from_behind_the_lock_screen() {
    seeddesk_test_seal::seal_test!();
    let mut session = start(display().display_manager());
    assert!(
        switch_user_buttons(&mut session).is_empty(),
        "Switch user is offered only from behind the lock screen"
    );
    session.chord(&[keys::LEFT_META], keys::L);
    assert!(lock_screen(&session), "Super+L did not lock the desktop");
    session.wait_for("the broker to tell logind the login is locked", |session| {
        services(session).locked_hints() == [false, true]
    });

    let [button] = switch_user_buttons(&mut session)
        .try_into()
        .unwrap_or_else(|buttons| {
            panic!("the lock screen does not offer exactly one Switch user: {buttons:#?}")
        });
    assert!(
        !button.interaction.enabled,
        "the button takes a press the moment the screen comes up"
    );
    session.click(centre(&button));
    assert!(
        session.logged("switch_user_requested").is_empty(),
        "a press landing as the screen came up asked for the greeter"
    );

    session.advance_through_wakes(SETTLE);
    let [button] = switch_user_buttons(&mut session)
        .try_into()
        .unwrap_or_else(|buttons| {
            panic!("the lock screen does not offer exactly one Switch user: {buttons:#?}")
        });
    assert!(button.interaction.enabled, "the button never settled");
    session.click(centre(&button));
    session.wait_for(
        "the display manager to be asked for its greeter",
        |session| services(session).greeter_switches() == 1,
    );
    assert_eq!(session.logged("switch_user_requested").len(), 1);
    assert!(
        lock_screen(&session),
        "the login must stay locked behind the greeter"
    );

    services(&session).unlock_login();
    session.wait_for("logind's unlock to lift the lock screen", |session| {
        !lock_screen(session)
    });
    assert_eq!(services(&session).greeter_switches(), 1);
}

fn observe_scanout_clear(session: &HeadlessSession) -> Arc<AtomicBool> {
    let cleared = Arc::new(AtomicBool::new(false));
    let observed = Arc::clone(&cleared);
    session.harness().on_next_output_clear(move |state| {
        assert_eq!(state.desktop_appearance.scene_plane, ScenePlane::Exclusive);
        assert!(state.focused_window.is_none());
        observed.store(true, Ordering::Release);
    });
    cleared
}

fn submitted_lock_frame_cancels_the_grace(before_deadline: bool) {
    let mut session = start(display().power_services());
    session.enable_software_rendering();
    let (mut program, window) = program(&mut session);
    session.capture_clock_held = true;
    let cleared = observe_scanout_clear(&session);
    services(&session).lock_login();
    session.wait_for("the safe lock composition", |session| lock_screen(session));
    session
        .clock()
        .advance(Duration::from_millis(if before_deadline {
            499
        } else {
            500
        }));
    // Submission and the due-grace decision share the broker thread. The
    // same-turn case queues the frame before the post-drawing grace check.
    let submitted = session.submit_render("Virtual-1");
    session.runtime.maintain_lock_frame_grace();
    let frame = session.complete_render(submitted);
    assert!(frame
        .pixels
        .as_chunks::<4>()
        .0
        .iter()
        .any(|pixel| pixel[..3] != [0, 0, 0]));
    session.clock().advance(Duration::from_secs(10));
    session.runtime.maintain_lock_frame_grace();
    assert!(
        !cleared.load(Ordering::Acquire),
        "no stale timer clears a submitted lock frame"
    );
    assert_eq!(
        session.runtime.wayland.desktop_power.display_power,
        DisplayPower::On
    );
    session.roundtrip(&mut program);
    assert!(session
        .runtime
        .wayland
        .windows
        .iter()
        .any(|record| record.id == window));
    let frame = session.render_output("Virtual-1");
    assert!(frame
        .pixels
        .as_chunks::<4>()
        .0
        .iter()
        .any(|pixel| pixel[..3] != [0, 0, 0]));
}

#[test]
fn a_lock_frame_submitted_before_the_deadline_cancels_the_grace() {
    seeddesk_test_seal::seal_test!();
    submitted_lock_frame_cancels_the_grace(true);
}

#[test]
fn a_lock_frame_submitted_in_the_deadline_turn_cancels_the_grace() {
    seeddesk_test_seal::seal_test!();
    submitted_lock_frame_cancels_the_grace(false);
}

#[test]
fn a_late_lock_clear_preserves_power_invalidates_old_submissions_and_repaints() {
    seeddesk_test_seal::seal_test!();
    let mut session = start(display().power_services());
    session.enable_software_rendering();
    let (mut program, window) = program(&mut session);
    session.capture_clock_held = true;
    let pre_lock = session.submit_render("Virtual-1");
    let cleared = observe_scanout_clear(&session);
    services(&session).lock_login();
    session.wait_for(
        "the safe lock composition before any submission",
        |session| lock_screen(session),
    );
    session.clock().advance(Duration::from_millis(499));
    session.runtime.maintain_lock_frame_grace();
    assert!(!cleared.load(Ordering::Acquire));
    session.clock().advance(Duration::from_millis(1));
    session.runtime.maintain_lock_frame_grace();
    assert!(cleared.load(Ordering::Acquire));
    assert_eq!(
        session.runtime.wayland.desktop_power.display_power,
        DisplayPower::On
    );
    assert!(
        session.try_complete_render(pre_lock).is_err(),
        "old scanout cannot return after clear"
    );
    session.roundtrip(&mut program);
    assert!(session
        .runtime
        .wayland
        .windows
        .iter()
        .any(|record| record.id == window));
    let frame = session.render_output("Virtual-1");
    assert!(frame
        .pixels
        .as_chunks::<4>()
        .0
        .iter()
        .any(|pixel| pixel[..3] != [0, 0, 0]));
    session.clock().advance(Duration::from_secs(10));
    session.runtime.maintain_lock_frame_grace();
    assert_eq!(
        session.runtime.wayland.desktop_power.display_power,
        DisplayPower::On
    );
    let frame = session.render_output("Virtual-1");
    assert!(frame
        .pixels
        .as_chunks::<4>()
        .0
        .iter()
        .any(|pixel| pixel[..3] != [0, 0, 0]));
}

#[test]
fn a_failed_locked_restore_clears_owned_scanout_without_powering_the_display_off() {
    seeddesk_test_seal::seal_test!();
    let mut session = start(display().power_services());
    session.enable_software_rendering();
    session.capture_clock_held = true;
    services(&session).lock_login();
    session.wait_for("the lock screen", |session| lock_screen(session));
    session.render_output("Virtual-1");
    let cleared = observe_scanout_clear(&session);
    // The real restore verifies the new worker against this retained manifest.
    // An exact mismatch deterministically takes its failure path.
    session.runtime.wayland.desktop.manifest.build_id = "different-retained-build".into();
    session.runtime.wayland.desktop.protection_interrupted = true;
    session.runtime.poll_power();
    assert!(cleared.load(Ordering::Acquire));
    assert_eq!(
        session.runtime.wayland.desktop_power.display_power,
        DisplayPower::On
    );
    assert!(lock_screen(&session));
}

#[test]
fn locked_scanout_clear_covers_every_output_keeps_off_power_and_respects_an_inactive_vt() {
    seeddesk_test_seal::seal_test!();
    let mut session = start(
        HeadlessStart::new(&[
            VirtualDisplay::new("Virtual-1", 1280, 800),
            VirtualDisplay::new("Virtual-2", 1280, 800),
        ])
        .power_services(),
    );
    session.capture_clock_held = true;
    services(&session).lock_login();
    session.wait_for("the lock screen", |session| lock_screen(session));
    let before: Vec<_> = session
        .runtime
        .virtual_outputs
        .values()
        .map(|surface| surface.frame_observation.observe().incarnation)
        .collect();
    session.runtime.wayland.desktop_power.display_power = DisplayPower::Off;
    let cleared = observe_scanout_clear(&session);
    session.runtime.clear_failed_locked_restore();
    assert!(cleared.load(Ordering::Acquire));
    assert_eq!(
        session.runtime.wayland.desktop_power.display_power,
        DisplayPower::Off
    );
    let after: Vec<_> = session
        .runtime
        .virtual_outputs
        .values()
        .map(|surface| surface.frame_observation.observe().incarnation)
        .collect();
    assert!(before
        .iter()
        .zip(&after)
        .all(|(before, after)| before != after));
    session.runtime.pause_session();
    let inactive: Vec<_> = session
        .runtime
        .virtual_outputs
        .values()
        .map(|surface| surface.frame_observation.observe().incarnation)
        .collect();
    let cleared = observe_scanout_clear(&session);
    session.runtime.clear_failed_locked_restore();
    assert!(
        !cleared.load(Ordering::Acquire),
        "another VT's scanout is never touched"
    );
    assert_eq!(
        inactive,
        session
            .runtime
            .virtual_outputs
            .values()
            .map(|surface| surface.frame_observation.observe().incarnation)
            .collect::<Vec<_>>()
    );
    assert_eq!(
        session.runtime.wayland.desktop_power.display_power,
        DisplayPower::Off
    );
}

fn wait_for_pending_login_requests(
    session: &HeadlessSession,
    what: &str,
    expected: super::super::power_service::LoginRequestBatch,
) {
    let guard = seeddesk_test_seal::hang_guard::deadline(HANG_GUARD);
    let published = session.runtime.power.service_publications();
    while session.runtime.power.pending_login_requests() != expected {
        assert!(
            seeddesk_wait::ready(&*published, seeddesk_wait::Interest::Readable, &|| {
                seeddesk_test_seal::hang_guard::remaining(guard)
            })
            .unwrap(),
            "the power-service thread never reached {what} (got {:?})",
            session.runtime.power.pending_login_requests()
        );
        published.clear().unwrap();
    }
}

fn two_displays() -> HeadlessStart {
    HeadlessStart::new(&[
        VirtualDisplay::new("Virtual-1", 1280, 800),
        VirtualDisplay::new("Virtual-2", 1280, 800),
    ])
}

#[test]
fn unlock_then_lock_before_one_broker_poll_keeps_the_screen_locked() {
    use super::super::power_service::LoginRequestBatch;

    seeddesk_test_seal::seal_test!();
    let mut session = start(display().power_services());
    let (_program, _window) = program(&mut session);
    services(&session).lock_login();
    session.wait_for("the lock screen logind asked for", |session| {
        lock_screen(session)
    });
    session.wait_for("the broker to tell logind the login is locked", |session| {
        services(session).locked_hints() == [false, true]
    });

    services(&session).unlock_login();
    wait_for_pending_login_requests(&session, "pending Unlock", LoginRequestBatch::Unlock);
    services(&session).lock_login();
    wait_for_pending_login_requests(&session, "Lock superseding Unlock", LoginRequestBatch::Lock);

    session.runtime.poll_power();
    session.settle();
    session.advance(SETTLE);
    assert!(
        lock_screen(&session),
        "Unlock followed by Lock before one broker poll lifted the lock screen"
    );
    assert_eq!(
        session.runtime.wayland.desktop_appearance.scene_plane,
        ScenePlane::Exclusive
    );
    assert_eq!(session.runtime.wayland.focused_window, None);
    assert!(!session.runtime.wayland.desktop_power.unlock_requested);
    assert!(
        session.logged("login_unlock_requested").is_empty(),
        "an unconsumed Unlock superseded by Lock should not be forwarded"
    );
}

#[test]
fn lock_then_unlock_before_one_broker_poll_locks_when_unlocked_and_unlocks_when_locked() {
    use super::super::power_service::LoginRequestBatch;

    seeddesk_test_seal::seal_test!();
    let mut session = start(display().power_services());
    let (_program, window) = program(&mut session);

    // While unlocked, Lock-then-Unlock in one undrained batch still honors the
    // Lock protection boundary; the trailing Unlock arrived before any lock
    // screen stood.
    services(&session).lock_login();
    wait_for_pending_login_requests(&session, "pending Lock", LoginRequestBatch::Lock);
    services(&session).unlock_login();
    wait_for_pending_login_requests(
        &session,
        "pending LockThenUnlock",
        LoginRequestBatch::LockThenUnlock,
    );
    session.wait_for(
        "Lock-then-Unlock while unlocked to raise the lock screen",
        |session| lock_screen(session),
    );
    session.advance(SETTLE);
    assert!(lock_screen(&session));
    assert_eq!(
        session.runtime.wayland.desktop_appearance.scene_plane,
        ScenePlane::Exclusive
    );
    assert_eq!(session.runtime.wayland.focused_window, None);
    assert!(!session.runtime.wayland.desktop_power.unlock_requested);

    // While already locked, Lock-then-Unlock in one undrained batch ends with
    // Unlock and lifts the standing lock screen.
    services(&session).lock_login();
    wait_for_pending_login_requests(
        &session,
        "pending Lock while locked",
        LoginRequestBatch::Lock,
    );
    services(&session).unlock_login();
    wait_for_pending_login_requests(
        &session,
        "pending LockThenUnlock while locked",
        LoginRequestBatch::LockThenUnlock,
    );
    session.wait_for(
        "Lock-then-Unlock while locked to lift the lock screen",
        |session| !lock_screen(session),
    );
    assert_eq!(session.runtime.wayland.focused_window, Some(window));
    session.wait_for(
        "the broker to tell logind the login is unlocked",
        |session| services(session).locked_hints().last() == Some(&false),
    );
}

#[test]
fn a_lock_arriving_while_an_earlier_unlock_is_pending_cancels_the_unlock_and_stays_locked() {
    use super::super::power_service::LoginRequestBatch;

    seeddesk_test_seal::seal_test!();
    let mut session = start(display().power_services());
    session.enable_software_rendering();
    let (_program, _window) = program(&mut session);
    session.capture_clock_held = true;

    services(&session).lock_login();
    session.wait_for("the lock screen", |session| lock_screen(session));
    session.render_output("Virtual-1");
    assert!(session.runtime.power_deadline().is_none());

    let cleared = observe_scanout_clear(&session);
    services(&session).unlock_login();
    wait_for_pending_login_requests(&session, "pending Unlock", LoginRequestBatch::Unlock);
    // Forward the Unlock to the generation without yet adopting its answer.
    session.runtime.poll_power();
    assert!(lock_screen(&session));
    assert!(session.runtime.wayland.desktop_power.unlock_requested);

    services(&session).lock_login();
    wait_for_pending_login_requests(&session, "fresh Lock", LoginRequestBatch::Lock);
    session.runtime.poll_power();
    session.settle();
    session.clock().advance(Duration::from_secs(10));
    session.runtime.maintain_lock_frame_grace();

    assert!(
        lock_screen(&session),
        "a fresh Lock while an Unlock was pending allowed the unlock to complete"
    );
    assert_eq!(
        session.runtime.wayland.desktop_appearance.scene_plane,
        ScenePlane::Exclusive
    );
    assert_eq!(session.runtime.wayland.focused_window, None);
    assert!(!session.runtime.wayland.desktop_power.unlock_requested);
    assert!(!session.runtime.wayland.desktop_power.lock_required);
    assert!(session.runtime.power_deadline().is_none());
    assert!(
        !cleared.load(Ordering::Acquire),
        "re-protecting a standing lock screen should not arm a scanout clear"
    );
}

#[test]
fn a_submitted_lock_frame_on_one_output_does_not_cancel_the_grace_for_another_output() {
    seeddesk_test_seal::seal_test!();
    let mut session = start(two_displays().power_services());
    session.enable_software_rendering();
    let (mut program, window) = program(&mut session);
    session.capture_clock_held = true;
    session.render_output("Virtual-1");
    session.render_output("Virtual-2");

    let cleared = observe_scanout_clear(&session);
    services(&session).lock_login();
    session.wait_for("the lock screen on both outputs", |session| {
        lock_screen(session)
    });
    assert!(session.runtime.virtual_outputs[&0].pending_lock_frame);
    assert!(session.runtime.virtual_outputs[&1].pending_lock_frame);
    assert!(session.runtime.power_deadline().is_some());

    let lock_a = session.render_output("Virtual-1");
    assert!(lock_a
        .pixels
        .as_chunks::<4>()
        .0
        .iter()
        .any(|pixel| pixel[..3] != [0, 0, 0]));
    assert!(!session.runtime.virtual_outputs[&0].pending_lock_frame);
    assert!(session.runtime.virtual_outputs[&1].pending_lock_frame);
    assert!(
        session.runtime.power_deadline().is_some(),
        "output A submitting its lock frame must not cancel the grace for output B"
    );

    // Keep an in-flight lock frame on output A across output B's fallback clear
    // to prove clearing B neither invalidates A's scanout nor disturbs A's
    // color submission.
    let in_flight_a = session.submit_render("Virtual-1");
    let incarnation_a = session.runtime.virtual_outputs[&0]
        .frame_observation
        .observe()
        .incarnation;
    let incarnation_b = session.runtime.virtual_outputs[&1]
        .frame_observation
        .observe()
        .incarnation;

    session.clock().advance(Duration::from_millis(499));
    session.runtime.maintain_lock_frame_grace();
    assert!(!cleared.load(Ordering::Acquire));

    session.clock().advance(Duration::from_millis(1));
    session.runtime.maintain_lock_frame_grace();
    assert!(
        cleared.load(Ordering::Acquire),
        "stalled output B was not cleared when the 500ms grace expired"
    );
    assert!(session.runtime.power_deadline().is_none());
    assert!(!session.runtime.virtual_outputs[&1].pending_lock_frame);
    assert_eq!(
        session.runtime.wayland.desktop_power.display_power,
        DisplayPower::On
    );
    assert_eq!(
        session.runtime.virtual_outputs[&0]
            .frame_observation
            .observe()
            .incarnation,
        incarnation_a,
        "output A's already-submitted lock frame must not be cleared"
    );
    assert_ne!(
        session.runtime.virtual_outputs[&1]
            .frame_observation
            .observe()
            .incarnation,
        incarnation_b,
        "stalled output B's scanout lifetime must be invalidated at expiry"
    );
    assert!(session.completed_render("Virtual-1").is_some());
    assert!(session.completed_render("Virtual-2").is_none());

    let completed_a = session.complete_render(in_flight_a);
    assert!(completed_a
        .pixels
        .as_chunks::<4>()
        .0
        .iter()
        .any(|pixel| pixel[..3] != [0, 0, 0]));
    let lock_b = session.render_output("Virtual-2");
    assert!(lock_b
        .pixels
        .as_chunks::<4>()
        .0
        .iter()
        .any(|pixel| pixel[..3] != [0, 0, 0]));
    session.roundtrip(&mut program);
    assert!(session
        .runtime
        .wayland
        .windows
        .iter()
        .any(|record| record.id == window));
}

#[test]
fn a_lock_the_desktop_raises_clears_a_display_that_queues_no_lock_frame_within_500_ms() {
    seeddesk_test_seal::seal_test!();
    let mut session = start(two_displays().power_services());
    session.enable_software_rendering();
    let (_program, _window) = program(&mut session);
    session.capture_clock_held = true;
    session.render_output("Virtual-1");
    session.render_output("Virtual-2");
    let cleared = observe_scanout_clear(&session);

    session.chord(&[keys::LEFT_META], keys::L);
    session.wait_for("the desktop's own lock screen", |session| {
        lock_screen(session)
    });
    assert!(
        !session.runtime.wayland.desktop_power.lock_required,
        "the desktop locked by itself, not the machine"
    );
    assert!(session.runtime.virtual_outputs[&0].pending_lock_frame);
    assert!(session.runtime.virtual_outputs[&1].pending_lock_frame);
    assert!(session.runtime.power_deadline().is_some());

    let lock_a = session.render_output("Virtual-1");
    assert!(lock_a
        .pixels
        .as_chunks::<4>()
        .0
        .iter()
        .any(|pixel| pixel[..3] != [0, 0, 0]));
    assert!(!session.runtime.virtual_outputs[&0].pending_lock_frame);
    assert!(session.runtime.virtual_outputs[&1].pending_lock_frame);
    assert!(session.runtime.power_deadline().is_some());
    let incarnation_a = session.runtime.virtual_outputs[&0]
        .frame_observation
        .observe()
        .incarnation;
    let incarnation_b = session.runtime.virtual_outputs[&1]
        .frame_observation
        .observe()
        .incarnation;

    session.clock().advance(Duration::from_millis(499));
    session.runtime.maintain_lock_frame_grace();
    assert!(!cleared.load(Ordering::Acquire));

    session.clock().advance(Duration::from_millis(1));
    session.runtime.maintain_lock_frame_grace();
    assert!(
        cleared.load(Ordering::Acquire),
        "the display that drew no lock frame was not cleared when the 500ms grace expired"
    );
    assert!(session.runtime.power_deadline().is_none());
    assert!(!session.runtime.virtual_outputs[&1].pending_lock_frame);
    assert_eq!(
        session.runtime.wayland.desktop_power.display_power,
        DisplayPower::On
    );
    assert_eq!(
        session.runtime.virtual_outputs[&0]
            .frame_observation
            .observe()
            .incarnation,
        incarnation_a,
        "the display that drew its lock frame keeps it"
    );
    assert_ne!(
        session.runtime.virtual_outputs[&1]
            .frame_observation
            .observe()
            .incarnation,
        incarnation_b,
        "the stalled display's scanout is invalidated at expiry"
    );

    let lock_b = session.render_output("Virtual-2");
    assert!(lock_b
        .pixels
        .as_chunks::<4>()
        .0
        .iter()
        .any(|pixel| pixel[..3] != [0, 0, 0]));
}

#[test]
fn a_machine_locks_deadline_counts_from_its_request_when_the_desktop_answers_with_its_lock() {
    use super::super::power_service::LoginRequestBatch;

    seeddesk_test_seal::seal_test!();
    let mut session = start(two_displays().power_services());
    session.enable_software_rendering();
    session.capture_clock_held = true;
    // Installed before the lock: the harness hands a clear only to an
    // observer that already stands, and the request itself clears nothing.
    let cleared = observe_scanout_clear(&session);

    services(&session).lock_login();
    wait_for_pending_login_requests(&session, "Lock", LoginRequestBatch::Lock);
    session.runtime.poll_power();
    let armed = session
        .runtime
        .power_deadline()
        .expect("the machine's lock arms the first-frame deadline");
    assert!(session.runtime.wayland.desktop_power.lock_required);
    assert!(!lock_screen(&session));

    session.clock().advance(Duration::from_millis(300));
    session.wait_for("the desktop's answer with its lock screen", |session| {
        lock_screen(session)
    });
    assert_eq!(
        session.runtime.power_deadline(),
        Some(armed),
        "adopting the desktop's lock keeps the deadline the machine's lock armed"
    );

    session.clock().advance(Duration::from_millis(200));
    session.runtime.maintain_lock_frame_grace();
    assert!(
        cleared.load(Ordering::Acquire),
        "neither display drew, so the deadline counted from the request clears them"
    );
}

#[test]
fn submitting_lock_frames_on_every_output_cancels_the_grace_cleanly() {
    seeddesk_test_seal::seal_test!();
    let mut session = start(two_displays().power_services());
    session.enable_software_rendering();
    session.capture_clock_held = true;
    let cleared = observe_scanout_clear(&session);

    services(&session).lock_login();
    session.wait_for("the lock screen on both outputs", |session| {
        lock_screen(session)
    });
    session.clock().advance(Duration::from_millis(499));
    session.render_output("Virtual-1");
    assert!(session.runtime.power_deadline().is_some());

    session.clock().advance(Duration::from_millis(1));
    let submitted_b = session.submit_render("Virtual-2");
    assert!(
        session.runtime.power_deadline().is_none(),
        "grace deadline should cancel once the last pending output queues its lock frame"
    );
    session.runtime.maintain_lock_frame_grace();
    let lock_b = session.complete_render(submitted_b);
    assert!(lock_b
        .pixels
        .as_chunks::<4>()
        .0
        .iter()
        .any(|pixel| pixel[..3] != [0, 0, 0]));
    session.clock().advance(Duration::from_secs(10));
    session.runtime.maintain_lock_frame_grace();
    assert!(
        !cleared.load(Ordering::Acquire),
        "no clear should fire after every output queued its lock frame"
    );
    assert_eq!(
        session.runtime.wayland.desktop_power.display_power,
        DisplayPower::On
    );
}

#[test]
fn removing_the_only_pending_output_cancels_the_grace_and_adding_one_never_arms_it() {
    seeddesk_test_seal::seal_test!();
    let mut session = start(two_displays().power_services());
    session.enable_software_rendering();
    session.capture_clock_held = true;
    let cleared = observe_scanout_clear(&session);

    services(&session).lock_login();
    session.wait_for("the lock screen", |session| lock_screen(session));
    session.render_output("Virtual-1");
    assert!(session.runtime.power_deadline().is_some());

    // A freshly connected output has never scanned out the unlocked desktop.
    session
        .runtime
        .connect_virtual_output(2, &VirtualDisplay::new("Virtual-3", 1280, 800))
        .unwrap();
    assert!(!session.runtime.virtual_outputs[&2].pending_lock_frame);
    assert!(session.runtime.power_deadline().is_some());

    // Disconnecting the sole remaining pending output cancels the grace cleanly.
    session.runtime.disconnect_output(OutputKey::Virtual(1));
    assert!(session.runtime.power_deadline().is_none());
    session.clock().advance(Duration::from_secs(10));
    session.runtime.maintain_lock_frame_grace();
    assert!(
        !cleared.load(Ordering::Acquire),
        "disconnecting the only pending output should cancel the lock-frame grace"
    );
    assert!(session.completed_render("Virtual-1").is_some());
}

#[test]
fn keep_session_locked_does_not_arm_lock_frame_grace_or_clear_outputs() {
    use super::super::power_service::LoginRequestBatch;

    seeddesk_test_seal::seal_test!();
    let mut session = start(two_displays().power_services());
    session.enable_software_rendering();
    session.capture_clock_held = true;

    session.chord(&[keys::LEFT_META], keys::L);
    session.wait_for("Super+L to lock the desktop", |session| {
        lock_screen(session)
    });
    session.render_output("Virtual-1");
    session.render_output("Virtual-2");
    let before: Vec<_> = session
        .runtime
        .virtual_outputs
        .values()
        .map(|surface| surface.frame_observation.observe().incarnation)
        .collect();
    let cleared = observe_scanout_clear(&session);

    session.runtime.keep_session_locked();
    assert!(session.runtime.wayland.desktop_power.lock_required);
    assert!(session.runtime.power_deadline().is_none());
    assert!(session
        .runtime
        .virtual_outputs
        .values()
        .all(|surface| !surface.pending_lock_frame));

    // While lock_required is already set by keep_session_locked, a machine Lock
    // must not redundantly arm protect_session_for_lock or a fallback clear.
    services(&session).lock_login();
    wait_for_pending_login_requests(
        &session,
        "Lock while lock_required",
        LoginRequestBatch::Lock,
    );
    session.runtime.poll_power();
    assert!(session.runtime.power_deadline().is_none());
    assert!(session
        .runtime
        .virtual_outputs
        .values()
        .all(|surface| !surface.pending_lock_frame));

    session.clock().advance(Duration::from_secs(10));
    session.runtime.maintain_lock_frame_grace();
    assert!(
        !cleared.load(Ordering::Acquire),
        "keep_session_locked must not trigger a lock-frame grace clear"
    );
    let after: Vec<_> = session
        .runtime
        .virtual_outputs
        .values()
        .map(|surface| surface.frame_observation.observe().incarnation)
        .collect();
    assert_eq!(before, after);
}

#[test]
fn a_mirrored_output_tracks_its_own_lock_frame_grace_independently() {
    seeddesk_test_seal::seal_test!();
    let mut session = start(two_displays().power_services());
    session.enable_software_rendering();
    session.capture_clock_held = true;
    let mut config: Vec<_> = session
        .runtime
        .display_inventory()
        .into_iter()
        .map(|display| DisplayConfiguration {
            name: display.name,
            enabled: true,
            x: 0,
            y: 0,
            mode: display.mode,
            scale_percent: display.scale_percent,
            orientation: display.orientation,
            primary: display.primary,
            mirror_of: display.mirror_of,
            adaptive_sync: display.adaptive_sync,
        })
        .collect();
    config[1].mirror_of = Some("Virtual-1".into());
    session
        .runtime
        .apply_display_configuration(&config)
        .unwrap();
    assert_eq!(
        session.runtime.virtual_outputs[&1].mirror_of.as_deref(),
        Some("Virtual-1")
    );
    session.render_output("Virtual-1");
    session.render_output("Virtual-2");

    let cleared = observe_scanout_clear(&session);
    services(&session).lock_login();
    session.wait_for("the lock screen with a mirrored output", |session| {
        lock_screen(session)
    });
    assert!(session.runtime.virtual_outputs[&0].pending_lock_frame);
    assert!(session.runtime.virtual_outputs[&1].pending_lock_frame);

    // Source submits its lock frame; the mirror stalls and must still clear at 500ms.
    session.render_output("Virtual-1");
    assert!(!session.runtime.virtual_outputs[&0].pending_lock_frame);
    assert!(session.runtime.virtual_outputs[&1].pending_lock_frame);
    assert!(session.runtime.power_deadline().is_some());

    let source_incarnation = session.runtime.virtual_outputs[&0]
        .frame_observation
        .observe()
        .incarnation;
    let mirror_incarnation = session.runtime.virtual_outputs[&1]
        .frame_observation
        .observe()
        .incarnation;

    session.clock().advance(Duration::from_millis(500));
    session.runtime.maintain_lock_frame_grace();
    assert!(cleared.load(Ordering::Acquire));
    assert!(session.runtime.power_deadline().is_none());
    assert_eq!(
        session.runtime.virtual_outputs[&0]
            .frame_observation
            .observe()
            .incarnation,
        source_incarnation
    );
    assert_ne!(
        session.runtime.virtual_outputs[&1]
            .frame_observation
            .observe()
            .incarnation,
        mirror_incarnation
    );
    assert!(session.completed_render("Virtual-1").is_some());
    assert!(session.completed_render("Virtual-2").is_none());
}

/// Asserts lock protection (lock_required, no client keyboard focus, curtain only); the last
/// adopted desktop may still name the previously focused window even though keyboard focus left it.
fn assert_protected_for_lock(session: &HeadlessSession) {
    assert!(
        session.runtime.wayland.desktop_power.lock_required,
        "the lock is not required"
    );
    assert!(
        session.runtime.wayland.keyboard.current_focus().is_none(),
        "a window kept the keyboard"
    );
    assert_eq!(
        session.runtime.wayland.desktop_appearance.scene_plane,
        ScenePlane::Exclusive,
        "windows stayed on the screen"
    );
}

/// Guards that Super+L still locks when the broker refuses the lock-screen scene over GPU budget,
/// bringing up the lock screen in the same generation once an answer fits.
#[test]
fn a_lock_answer_the_broker_refuses_still_locks_the_session() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_with(display().capture_logs());
    // Only a session that draws uploads the lock screen's text, which is
    // what the limited budget refuses.
    session.enable_software_rendering();
    let (_program, _window) = program(&mut session);
    session.render_output("Virtual-1");
    let generation = session.generation_process_id();
    let budget = rendering::managed::process_budget();
    let limit = budget.limit_additional(1);
    let reservation = budget.charge(1).unwrap();

    session.chord(&[keys::LEFT_META], keys::L);
    assert!(
        !session
            .logged("desktop_resource_admission_refused")
            .is_empty()
            || !session.logged("held_desktop_frame_failed").is_empty(),
        "the lock answer must reach resource admission"
    );
    assert!(
        session
            .logged("session_lock_kept")
            .iter()
            .any(|line| line["reason"]
                == "the broker did not adopt the answer that locks the screen"),
        "{:?}",
        session.logged("session_lock_kept")
    );
    assert!(!lock_screen(&session));
    assert_protected_for_lock(&session);

    drop(reservation);
    drop(limit);
    session
        .runtime
        .dispatch_desktop_event(DesktopEvent::StateChanged);
    session.settle();
    assert!(lock_screen(&session), "the kept lock must reach the screen");
    assert!(!session.runtime.wayland.desktop_power.lock_required);
    assert_eq!(session.generation_process_id(), generation);
    assert!(session.generation_failure().is_none());
    assert!(session.logged("desktop_event_failed").is_empty());
}

/// Guards that Super+L still locks if the generation fails on the answer: the broker holds the lock
/// across recovery, the replacement starts locked, and the fingerprint reader is excluded.
#[test]
fn a_lock_answer_the_generation_fails_on_keeps_the_session_locked() {
    use crate::desktop_protocol::{GpuScene, SceneBox, SceneRect};
    use crate::generation_primitives::builders;
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_with(display().capture_logs());
    let (_program, _window) = program(&mut session);
    session.expect_generation_failures();
    session.spend_automatic_recovery_budget();
    let candidate = session.stage_generation(super::generations::Bundle {
        desktop: "kept-lock-takeover",
        applications: "",
    });

    // From the press of L on, every answer names a shaped box in front of
    // more shell solids than the scene has, which the broker refuses.
    session.key(keys::LEFT_META, true);
    let fixture = session
        .directory()
        .join("config/seeddesk/gpu-scene-fixture.json");
    fs::create_dir_all(fixture.parent().unwrap()).unwrap();
    let scene = GpuScene {
        scene_boxes: vec![SceneBox {
            solid_elements_before: u32::MAX,
            value: builders::shaped_box(
                SceneRect {
                    x: 0,
                    y: 0,
                    width: 64 * 1024,
                    height: 64 * 1024,
                },
                [255, 0, 0, 255],
            ),
            clip: Vec::new(),
        }],
        ..GpuScene::default()
    };
    seeddesk_atomic_file::write(
        &fixture,
        serde_json::to_vec(&serde_json::json!({ "scene": scene })).unwrap(),
    )
    .unwrap();
    session.key(keys::L, true);
    session.key(keys::L, false);
    session.key(keys::LEFT_META, false);
    assert!(!session.logged("desktop_event_failed").is_empty());
    assert!(
        session
            .logged("session_lock_kept")
            .iter()
            .any(|line| line["reason"]
                == "the desktop generation failed on the answer that locks the screen"),
        "{:?}",
        session.logged("session_lock_kept")
    );
    assert!(session.generation_failure().is_some());
    assert_protected_for_lock(&session);

    fs::remove_file(&fixture).unwrap();
    let reply = session.activate_bundle(&candidate);
    assert_eq!(reply["status"], "activated", "{reply}");
    assert!(session.generation_failure().is_none());
    assert!(lock_screen(&session), "the replacement must come up locked");
    assert!(!session.runtime.wayland.desktop_power.lock_required);
    assert_eq!(session.runtime.wayland.focused_window, None);
    assert_eq!(
        session.generation_state()["lock"]["devices"]["fingerprint"]["absent"],
        true,
        "a lock taken over leaves the fingerprint reader out"
    );
}

/// Guards that the exclusive plane withholds pointer events (enter, motion, press, wheel) even over
/// uncovered areas of a display hotplugged under lock before its curtain is adopted.
#[test]
fn a_display_connected_under_the_lock_gives_no_program_the_pointer_before_its_curtain_stands() {
    seeddesk_test_seal::seal_test!();
    let mut session = start(two_displays().power_services());
    let (mut program, window) = program(&mut session);
    let layout = session.layout();
    let first = layout[0];
    let edge = f64::from(first.x + first.width);

    let standing = session.window_record(window).rectangle;
    let title_bar = session.client_rectangle(window).y - standing.y;
    let grab = point(
        f64::from(standing.x + standing.width / 2),
        f64::from(standing.y + title_bar / 2),
    );
    session.move_pointer(grab);
    session.button(true);
    let destination = point(edge - 40.0, grab.y);
    for step in 1..=12 {
        let travel = f64::from(step) / 12.0;
        session.move_pointer(point(
            (grab.x + (destination.x - grab.x) * travel).round(),
            grab.y,
        ));
    }
    session.button(false);
    session.roundtrip(&mut program);

    session.runtime.disconnect_output(OutputKey::Virtual(1));
    session.runtime.finish_topology_change().unwrap();
    session.settle();
    session.roundtrip(&mut program);
    let client = session.client_rectangle(window);
    assert!(
        f64::from(client.x + client.width) > edge + 120.0,
        "the window no longer reaches past the first display: {client:?}"
    );

    session.chord(&[keys::LEFT_META], keys::L);
    session.wait_for("the lock screen", |session| lock_screen(session));
    session.roundtrip(&mut program);
    let before = program.state.events.len();

    // Hold the desktop's answers back without stopping the generation: the
    // reconciliation the new display queues waits behind the held key.
    let held = session
        .runtime
        .hold_desktop_answer_after_key_for_test(keys::A);
    session.key_unanswered(keys::A, true);
    session.turn_until("A's request to be held", |_| held.press_serial().is_some());

    session
        .runtime
        .connect_virtual_output(1, &VirtualDisplay::new("Virtual-2", 1280, 800))
        .unwrap();
    session.runtime.finish_topology_change().unwrap();
    let y = f64::from(client.y + client.height / 2);
    let inside = point(edge + 40.0, y);
    let further = point(edge + 80.0, y);
    assert!(
        session
            .layout()
            .iter()
            .any(|display| display.x == first.x + first.width),
        "the display came back somewhere else: {:?}",
        session.layout()
    );
    assert!(
        !crate::compositor::windows::point_claimed_by_shell(
            &session.runtime.wayland.desktop_scene,
            &session.runtime.wayland.desktop_scene_rasters,
            inside,
        ),
        "the adopted scene already covers the new display, so nothing stands in the gap"
    );

    session.move_pointer_unanswered(inside);
    session.pointer_button_unanswered(PRIMARY_BUTTON, true);
    session.pointer_button_unanswered(PRIMARY_BUTTON, false);
    session.pointer_wheel_unanswered(1, further);
    session.roundtrip_without_the_generation(&mut program);
    let reached = |program: &Probe| {
        program.state.events[before..]
            .iter()
            .filter(|event| {
                matches!(
                    event,
                    ProbeEvent::PointerEnter { .. }
                        | ProbeEvent::PointerAt { .. }
                        | ProbeEvent::Button { .. }
                        | ProbeEvent::Scroll { .. }
                )
            })
            .cloned()
            .collect::<Vec<_>>()
    };
    assert_eq!(
        reached(&program),
        Vec::new(),
        "the pointer reached a program from under the lock"
    );

    drop(held);
    session.settle();
    assert!(
        crate::compositor::windows::point_claimed_by_shell(
            &session.runtime.wayland.desktop_scene,
            &session.runtime.wayland.desktop_scene_rasters,
            inside,
        ),
        "the desktop's curtain now covers the new display"
    );
    session.key_unanswered(keys::A, false);
    session.settle();
    session.roundtrip(&mut program);
    assert_eq!(reached(&program), Vec::new());
    assert!(lock_screen(&session));
}

#[test]
fn a_sleep_no_power_service_saw_locks_before_the_next_input() {
    seeddesk_test_seal::seal_test!();
    // No power services at all: nothing announces this sleep.
    let mut session = HeadlessSession::start_with(display());
    let (mut program, _window) = program(&mut session);
    session.tap(30);
    session.roundtrip(&mut program);
    assert!(
        program.has_key(30, true),
        "the program did not get a key while awake"
    );
    let typed_awake = program.keys().len();

    session.clock().sleep(Duration::from_secs(3600));
    session.tap(31);
    session.roundtrip(&mut program);
    assert_eq!(
        program.keys().len(),
        typed_awake,
        "a key typed after an unseen sleep reached the unlocked session"
    );
    session.wait_for("the lock screen after an unseen sleep", |session| {
        lock_screen(session)
    });
    assert_eq!(session.runtime.wayland.focused_window, None);
    assert_eq!(
        session.runtime.wayland.desktop_power.display_power,
        DisplayPower::On,
        "a lock on waking left the displays dark"
    );
}
