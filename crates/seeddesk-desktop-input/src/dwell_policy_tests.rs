use super::*;

#[derive(Default)]
struct ManualClock(Duration);

impl ManualClock {
    fn advance(&mut self, milliseconds: u64) -> Duration {
        self.0 += Duration::from_millis(milliseconds);
        self.0
    }
}

fn observation() -> DwellObservation {
    DwellObservation {
        position: Point { x: 20.0, y: 20.0 },
        motion_serial: 1,
        context: 1,
        target: Some(DwellTarget {
            owner: 7,
            identity: "control-incarnation-1".into(),
            revision: 1,
            operations: 7,
            control: seeddesk_ui::accessibility::pointer::PointerControl::Ordinary,
            rectangle: Rect {
                x: 0,
                y: 0,
                width: 500,
                height: 500,
            },
        }),
        blocked: false,
        physical_hold: false,
    }
}

fn enabled() -> (DwellPolicy, DwellObservation, ManualClock) {
    let mut policy = DwellPolicy::default();
    let input = observation();
    assert_eq!(
        policy.configure(
            DwellSettings {
                on: true,
                ..DwellSettings::default()
            },
            &input
        ),
        None
    );
    (policy, input, ManualClock::default())
}

fn move_to(input: &mut DwellObservation, x: f64) {
    input.motion_serial += 1;
    input.position.x = x;
}

fn start_drag(
    policy: &mut DwellPolicy,
    input: &mut DwellObservation,
    clock: &mut ManualClock,
) -> u64 {
    assert_eq!(
        policy.control(
            DwellControl::SelectAction {
                action: DwellAction::Drag
            },
            input
        ),
        None
    );
    let next_x = input.position.x + 20.0;
    move_to(input, next_x);
    assert_eq!(policy.observe(clock.0, input), None);
    let Some(DwellEffect::Commit {
        gesture,
        action: DwellAction::Drag,
        ..
    }) = policy.observe(clock.advance(1000), input)
    else {
        panic!("one retained drag admission");
    };
    assert_eq!(policy.complete(gesture, true), None);
    assert_eq!(policy.status(clock.0).phase, DwellPhase::Dragging);
    gesture
}

#[test]
fn disabled_dwell_and_session_controls_do_no_work() {
    let mut policy = DwellPolicy::default();
    let mut input = observation();
    let mut clock = ManualClock::default();
    for control in [
        DwellControl::Resume,
        DwellControl::Pause,
        DwellControl::Cancel,
        DwellControl::SelectAction {
            action: DwellAction::Drag,
        },
    ] {
        assert_eq!(policy.control(control, &input), None);
    }
    for _ in 0..10 {
        move_to(&mut input, 80.0);
        assert_eq!(policy.observe(clock.advance(20_000), &input), None);
        assert_eq!(policy.deadline(), None);
        assert_eq!(policy.status(clock.0), DwellStatus::default());
    }
}

#[test]
fn one_dwell_uses_one_deadline_and_needs_movement_to_rearm() {
    let (mut policy, mut input, mut clock) = enabled();
    assert_eq!(policy.observe(clock.advance(30_000), &input), None);
    assert_eq!(policy.deadline(), None);
    move_to(&mut input, 40.0);
    assert_eq!(policy.observe(clock.0, &input), None);
    let deadline = policy.deadline().expect("one deadline after real movement");
    move_to(&mut input, 42.0);
    assert_eq!(policy.observe(clock.advance(500), &input), None);
    assert_eq!(policy.deadline(), Some(deadline));
    assert_eq!(policy.observe(clock.advance(499), &input), None);
    let Some(DwellEffect::Commit {
        gesture,
        action: DwellAction::PrimaryClick,
        target,
        ..
    }) = policy.observe(clock.advance(1), &input)
    else {
        panic!("click at the exact deadline");
    };
    assert_eq!(Some(target), input.target);
    assert_eq!(policy.deadline(), None);
    assert_eq!(policy.observe(clock.advance(50_000), &input), None);
    assert_eq!(policy.complete(gesture, true), None);
    move_to(&mut input, 43.0);
    assert_eq!(policy.observe(clock.0, &input), None);
    assert_eq!(policy.deadline(), None);
    move_to(&mut input, 60.0);
    assert_eq!(policy.observe(clock.0, &input), None);
    assert!(policy.deadline().is_some());
}

#[test]
fn replaced_or_newly_appeared_hover_targets_never_inherit_elapsed_dwell() {
    let (mut policy, mut input, mut clock) = enabled();
    move_to(&mut input, 40.0);
    policy.observe(clock.0, &input);
    input.target.as_mut().unwrap().identity = "new-confirmation".into();
    assert_eq!(policy.observe(clock.advance(1000), &input), None);
    assert_eq!(policy.deadline(), None);
    assert_eq!(policy.observe(clock.advance(100_000), &input), None);
    move_to(&mut input, 42.0);
    policy.observe(clock.0, &input);
    assert_eq!(policy.deadline(), None);
    move_to(&mut input, 60.0);
    policy.observe(clock.0, &input);
    input.target.as_mut().unwrap().revision += 1;
    assert_eq!(policy.observe(clock.advance(1000), &input), None);
    assert_eq!(policy.deadline(), None);
    input.target = None;
    policy.observe(clock.0, &input);
    assert_eq!(policy.status(clock.0).phase, DwellPhase::Unavailable);
    input.target = observation().target;
    assert_eq!(policy.observe(clock.advance(1000), &input), None);
    assert_eq!(policy.deadline(), None);
}

#[test]
fn pause_cancel_and_refusal_require_fresh_movement_without_retry() {
    let (mut policy, mut input, mut clock) = enabled();
    move_to(&mut input, 40.0);
    policy.observe(clock.0, &input);
    policy.control(DwellControl::Pause, &input);
    assert_eq!(policy.status(clock.0).phase, DwellPhase::Paused);
    assert_eq!(policy.deadline(), None);
    assert_eq!(policy.observe(clock.advance(1000), &input), None);
    policy.control(DwellControl::Resume, &input);
    assert_eq!(policy.observe(clock.advance(1000), &input), None);
    move_to(&mut input, 60.0);
    policy.observe(clock.0, &input);
    let Some(DwellEffect::Commit { gesture, .. }) = policy.observe(clock.advance(1000), &input)
    else {
        panic!("admission requested once");
    };
    assert_eq!(policy.complete(gesture, false), None);
    assert_eq!(policy.observe(clock.advance(100_000), &input), None);
    assert_eq!(policy.deadline(), None);
    policy.control(DwellControl::Cancel, &input);
    move_to(&mut input, 62.0);
    policy.observe(clock.0, &input);
    assert_eq!(policy.deadline(), None);
}

#[test]
fn drag_needs_an_admission_receipt_and_a_new_rest_before_explicit_drop() {
    let (mut policy, mut input, mut clock) = enabled();
    let gesture = start_drag(&mut policy, &mut input, &mut clock);
    assert_eq!(
        policy.status(clock.0).next_action,
        DwellAction::PrimaryClick
    );
    assert_eq!(policy.observe(clock.advance(100_000), &input), None);
    assert_eq!(policy.deadline(), None);
    move_to(&mut input, 80.0);
    policy.observe(clock.0, &input);
    let Some(DwellEffect::Drop {
        request,
        gesture: owner,
        ..
    }) = policy.observe(clock.advance(1000), &input)
    else {
        panic!("deliberate destination rest requests drop");
    };
    assert_eq!(owner, gesture);
    assert_ne!(request, gesture);
    assert_eq!(policy.complete(gesture, true), None); // Late duplicate start reply cannot finish drop.
    assert_eq!(policy.status(clock.0).phase, DwellPhase::AwaitingInput);
    assert_eq!(policy.complete(request, true), None);
    assert_eq!(policy.status(clock.0).phase, DwellPhase::MoveToArm);
    assert_eq!(policy.observe(clock.advance(100_000), &input), None);
}

#[test]
fn context_loss_and_real_holds_cancel_only_the_assisted_lease() {
    for invalidation in 0..6 {
        let (mut policy, mut input, mut clock) = enabled();
        let gesture = start_drag(&mut policy, &mut input, &mut clock);
        match invalidation {
            0 => input.blocked = true,
            1 => input.physical_hold = true,
            2 => input.context += 1, // focus/device/keymap/protection retirement
            3 => input.context = 0,
            4 => input.motion_serial = 0,
            5 => input.position.x = f64::NAN,
            _ => unreachable!(),
        }
        assert_eq!(
            policy.observe(clock.advance(1000), &input),
            Some(DwellEffect::Cancel { gesture })
        );
        assert_eq!(policy.deadline(), None);
        assert_eq!(policy.complete(gesture, true), None);
        assert_ne!(policy.status(clock.0).phase, DwellPhase::Dragging);
        assert_eq!(policy.observe(clock.advance(1000), &input), None);
    }
}

#[test]
fn unavailable_drop_targets_keep_the_drag_without_fabricating_a_release() {
    let (mut policy, mut input, mut clock) = enabled();
    let gesture = start_drag(&mut policy, &mut input, &mut clock);
    input.target = None;
    assert_eq!(policy.observe(clock.advance(100_000), &input), None);
    assert_eq!(policy.status(clock.0).phase, DwellPhase::Dragging);
    assert_eq!(policy.deadline(), None);
    assert_eq!(
        policy.control(DwellControl::Pause, &input),
        Some(DwellEffect::Cancel { gesture })
    );
}

#[test]
fn replaced_pending_target_cancels_before_a_late_drag_receipt() {
    let (mut policy, mut input, mut clock) = enabled();
    policy.control(
        DwellControl::SelectAction {
            action: DwellAction::Drag,
        },
        &input,
    );
    move_to(&mut input, 40.0);
    policy.observe(clock.0, &input);
    let Some(DwellEffect::Commit { gesture, .. }) = policy.observe(clock.advance(1000), &input)
    else {
        panic!("pending drag");
    };
    input.target.as_mut().unwrap().revision += 1;
    assert_eq!(
        policy.observe(clock.0, &input),
        Some(DwellEffect::Cancel { gesture })
    );
    assert_eq!(policy.complete(gesture, true), None);
    assert_eq!(policy.status(clock.0).phase, DwellPhase::MoveToArm);
    assert_eq!(policy.deadline(), None);
}

#[test]
fn settings_are_normalized_and_reload_carries_no_elapsed_input_authority() {
    let (mut policy, mut input, mut clock) = enabled();
    let gesture = start_drag(&mut policy, &mut input, &mut clock);
    let settings = DwellSettings {
        on: true,
        delay_ms: u32::MAX,
        tolerance_px: 0,
    };
    assert_eq!(
        settings.normalized(),
        DwellSettings {
            on: true,
            delay_ms: 2000,
            tolerance_px: 4
        }
    );
    assert_eq!(
        policy.configure(settings, &input),
        Some(DwellEffect::Cancel { gesture })
    );
    assert_eq!(policy.configure(settings, &input), None);
    let mut restored = DwellPolicy::default();
    restored.configure(settings.normalized(), &input);
    assert_eq!(restored.observe(clock.advance(100_000), &input), None);
    assert_eq!(restored.deadline(), None);
    assert_eq!(policy.configure(DwellSettings::default(), &input), None);
    assert_eq!(policy.status(clock.0).phase, DwellPhase::Off);
}

#[test]
fn paused_policy_admits_only_confirmed_controller_targets_after_new_motion() {
    use seeddesk_ui::accessibility::pointer::PointerControl;
    let (mut policy, mut input, mut clock) = enabled();
    assert_eq!(policy.control(DwellControl::Pause, &input), None);
    move_to(&mut input, 60.0);
    assert_eq!(policy.observe(clock.advance(3000), &input), None);
    assert_eq!(
        policy.deadline(),
        None,
        "ordinary targets stay inert while paused"
    );
    let target = input.target.as_mut().unwrap();
    target.control = PointerControl::Resume;
    target.identity = "resume-controller".into();
    target.revision += 1;
    assert_eq!(policy.observe(clock.advance(3000), &input), None);
    assert_eq!(
        policy.deadline(),
        None,
        "newly appeared controller inherits no elapsed rest"
    );
    move_to(&mut input, 90.0);
    assert_eq!(policy.observe(clock.0, &input), None);
    let Some(DwellEffect::Commit {
        gesture,
        action: DwellAction::PrimaryClick,
        target,
        ..
    }) = policy.observe(clock.advance(1000), &input)
    else {
        panic!("one confirmed Resume admission");
    };
    assert_eq!(target.control, PointerControl::Resume);
    input.target.as_mut().unwrap().revision += 1;
    assert_eq!(
        policy.observe(clock.0, &input),
        Some(DwellEffect::Cancel { gesture })
    );
    assert_eq!(
        policy.complete(gesture, true),
        None,
        "a late replaced-controller result cannot resume"
    );
    assert_eq!(policy.status(clock.0).phase, DwellPhase::Paused);
    input.target.as_mut().unwrap().control = PointerControl::Cancel;
    move_to(&mut input, 120.0);
    policy.observe(clock.0, &input);
    let Some(DwellEffect::Commit {
        gesture, target, ..
    }) = policy.observe(clock.advance(1000), &input)
    else {
        panic!("Cancel remains reachable while paused");
    };
    assert_eq!(target.control, PointerControl::Cancel);
    policy.complete(gesture, true);
    policy.control(DwellControl::Cancel, &input);
    assert_eq!(policy.status(clock.0).phase, DwellPhase::Paused);
    policy.control(DwellControl::Resume, &input);
    assert_eq!(policy.status(clock.0).phase, DwellPhase::MoveToArm);
    assert_eq!(policy.observe(clock.advance(10000), &input), None);
    assert_eq!(
        policy.deadline(),
        None,
        "resuming still requires fresh movement"
    );
}

#[test]
fn confirmed_aid_controls_keep_primary_admission_while_an_ordinary_one_shot_is_selected() {
    use seeddesk_ui::accessibility::pointer::{PointerControl, POINTER_PRIMARY_CLICK};
    for action in [DwellAction::SecondaryClick, DwellAction::Drag] {
        for control in [PointerControl::Resume, PointerControl::Cancel] {
            let (mut policy, mut input, mut clock) = enabled();
            policy.control(DwellControl::SelectAction { action }, &input);
            input.target.as_mut().unwrap().operations = POINTER_PRIMARY_CLICK;
            input.target.as_mut().unwrap().control = control;
            move_to(&mut input, 60.0);
            assert_eq!(policy.observe(clock.0, &input), None);
            let Some(DwellEffect::Commit { action, target, .. }) =
                policy.observe(clock.advance(1000), &input)
            else {
                panic!("confirmed primary-only aid control stays reachable")
            };
            assert_eq!(action, DwellAction::PrimaryClick);
            assert_eq!(target.control, control);
            assert!(!policy.status(clock.0).paused);
        }
    }
}
