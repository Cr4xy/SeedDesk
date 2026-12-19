#[test]
fn super_tap_menu_placement_toggle_and_panel_dismissal() {
    let state = tap_super(click_focus_state());
    assert_eq!(open_menu_output(&state).map(|(i, _)| i), Some(0));
    assert!(open_menu_output(&tap_super(state)).is_none());

    for (hide_second_bar, expected) in [(false, 1), (true, 0)] {
        let mut state = screen_state(pt(2400.0, 40.0), &two_screens());
        if hide_second_bar {
            state = with_hidden_bar(state, 1);
        }
        assert_eq!(
            open_menu_output(&tap_super(state)).map(|(i, _)| i),
            Some(expected)
        );
    }

    let s = tap_super(open_settings_panel(desk_state()));
    assert!(open_menu_output(&s).is_some() && settings_state(&s).is_none());
    let c = tap_super(open_calendar_panel(ticked_desk_state()));
    assert!(open_menu_output(&c).is_some() && calendar_state(&c).is_none());
}

#[test]
fn super_tap_cancellation_and_modal_guards() {
    for (code, broker_owned) in [(TERMINAL_EVDEV_CODE, false), (999, false), (17, true)] {
        let (state, _, _) = press_super(click_focus_state());
        let mut key = key_press(code).mods(MOD_SUPER);
        if broker_owned {
            key = key.broker_owned();
        }
        let (state, _, _) = key_event(state, key);
        let (state, action, consumed) = release_super(state);
        assert_eq!(
            (action, consumed, open_menu_output(&state)),
            (DesktopAction::None, false, None)
        );
    }

    let before = physical_key_state(
        press_key(click_focus_state(), MOD_NONE, TERMINAL_EVDEV_CODE).0,
        MOD_SUPER,
    );
    let (after, action, consumed) =
        key_event(before.clone(), key_press(17).mods(MOD_SUPER).broker_owned());
    assert_eq!(
        (action, consumed, after),
        (DesktopAction::None, false, before)
    );

    let (state, _, _) = press_key(click_focus_state(), MOD_SUPER_CTRL, LEFT_SUPER_EVDEV_CODE);
    let (state, _, _) = key_event(
        state,
        key_press(LEFT_SUPER_EVDEV_CODE).mods(MOD_CTRL).released(),
    );
    assert!(open_menu_output(&state).is_none());

    let (state, _, _) = press_super(click_focus_state());
    let (state, action) = press_at(state, 150.0, 150.0);
    assert_eq!(action, DesktopAction::None);
    assert!(open_menu_output(&release_super(state).0).is_none());

    let (locked, action, consumed) = press_super(with_lock(click_focus_state()));
    assert_eq!((action, consumed), (DesktopAction::None, true));
    let (locked, action, consumed) = release_super(locked);
    assert_eq!((action, consumed), (DesktopAction::None, false));
    assert!(open_menu_output(&locked).is_none() && owned_generation_state(&locked).locked());

    let (snip, _, consumed) = press_super(snipping_state(pt(12.0, 34.0), &two_screens()));
    assert!(consumed);
    let (snip, action, _) = release_super(snip);
    assert_eq!(action, DesktopAction::None);
    assert!(open_menu_output(&snip).is_none() && snip_state(&snip).is_some());

    let mut state = click_focus_state();
    update_generation_state(&mut state, |g| g.super_tap = true);
    let state = restore_state(state);
    assert!(!owned_generation_state(&state).super_tap);
    assert!(open_menu_output(&release_super(state).0).is_none());
}

fn catalog_super_key(
    catalog: &HeldCatalog,
    evdev_code: u32,
) -> (DesktopState, DesktopAction, bool) {
    let mut state = screen_state(pt(960.0, 540.0), &[rect(0, 0, 1920, 1080)]);
    state.repository_catalog_id.clone_from(&catalog.identity);
    press_key(state, MOD_SUPER, evdev_code)
}

#[test]
fn desktop_launch_shortcuts_resolve_catalog_and_modifiers() {
    let run_with_catalog = |catalog: &HeldCatalog, mods, code| {
        if mods == MOD_SUPER {
            catalog_super_key(catalog, code)
        } else {
            let mut state = screen_state(pt(960.0, 540.0), &[rect(0, 0, 1920, 1080)]);
            state.repository_catalog_id.clone_from(&catalog.identity);
            press_key(state, mods, code)
        }
    };

    const APPS: &[(ShortcutModifiers, u32, &str, Rect, bool)] = &[
        (
            MOD_SUPER,
            TERMINAL_EVDEV_CODE,
            SEEDTERM_APPLICATION_ID,
            rect(490, 230, 940, 620),
            false,
        ),
        (
            MOD_SUPER,
            FILES_EVDEV_CODE,
            FILE_EXPLORER_APPLICATION_ID,
            rect(460, 220, 1000, 640),
            true,
        ),
        (
            MOD_CTRL_SHIFT,
            ESCAPE_EVDEV_CODE,
            TASK_MANAGER_APPLICATION_ID,
            rect(460, 200, 1000, 680),
            true,
        ),
    ];
    let fallback = hold_catalog(vec![catalog_app("focus-timer", 640, 480)]);
    for &(mods, code, id, bounds, with_image) in APPS {
        let present = hold_catalog(vec![catalog_app(id, bounds.width, bounds.height)]);
        let (_, action, consumed) = run_with_catalog(&present, mods, code);
        let mut expected = expected_launch(id, bounds).with_launch_context(launch_context(0, 1));
        if !with_image {
            expected = expected.without_image();
        }
        assert_eq!((consumed, action), (true, expected), "{id} present");

        let (_, action, consumed) = run_with_catalog(&fallback, mods, code);
        assert_eq!(
            (consumed, action),
            (true, DesktopAction::None),
            "{id} absent"
        );
    }

    let mut chosen = catalog_app("other-terminal", 800, 500);
    chosen.open_path = true;
    chosen.command_argv = true;
    let catalog = hold_catalog(vec![catalog_app(SEEDTERM_APPLICATION_ID, 940, 620), chosen]);
    let _pref = state_terminal_preference(&["seeddesk-other-terminal.desktop"]);
    let (_, action, consumed) = catalog_super_key(&catalog, TERMINAL_EVDEV_CODE);
    assert!(consumed && expect_launch(&action).application_id == SEEDTERM_APPLICATION_ID);

    let (action, consumed) = launch_key(MUTATOR_EVDEV_CODE);
    assert!(consumed);
    assert_eq!(
        action,
        expected_launch(MUTATOR_APPLICATION_ID, rect(470, 180, 980, 720))
            .without_image()
            .with_launch_context(launch_context(0, 1))
    );

    let tm = hold_catalog(vec![catalog_app(TASK_MANAGER_APPLICATION_ID, 1000, 680)]);
    let ctrl_shift_alt = ShortcutModifiers {
        ctrl: true,
        shift: true,
        alt: true,
        ..MOD_NONE
    };
    for mods in [MOD_NONE, MOD_CTRL, MOD_SHIFT, ctrl_shift_alt] {
        let (_, action, consumed) = run_with_catalog(&tm, mods, ESCAPE_EVDEV_CODE);
        assert_eq!((action, consumed), (DesktopAction::None, false), "{mods:?}");
    }
}

fn with_shutdown_shortcut(mut state: DesktopState, choice: ShutdownShortcut) -> DesktopState {
    update_persistent_state(&mut state, |p| p.shutdown_shortcut = choice);
    state
}

fn shutdown_chord(state: DesktopState) -> (DesktopState, DesktopAction, bool) {
    press_key(state, MOD_SUPER, ESCAPE_EVDEV_CODE)
}

fn session_end_confirmation(
    state: DesktopState,
    label: &str,
    directive: SessionDirective,
) -> DesktopState {
    let state = open_menu(state);
    let pos = menu_footer_center(label);
    let (state, action) = press_at(state, pos.x, pos.y);
    assert_eq!(action, DesktopAction::None);
    let g = owned_generation_state(&state);
    assert!(matches!(g.shutdown, Some(ShutdownState::Confirmation(_))));
    assert_eq!(g.session_end_directive, Some(directive));
    state
}

fn shutdown_confirmation(state: DesktopState) -> DesktopState {
    session_end_confirmation(state, "Shut down", SessionDirective::PowerOff)
}

fn confirm_shutdown_with_pointer(state: DesktopState) -> (DesktopState, DesktopAction) {
    let conf = standing_question(&state).expect("shutdown confirmation must be open");
    let output = state.outputs[shutdown_output_index(&state, conf.output)];
    let point = center_of(shutdown_confirmation_layout(output).unwrap().shutdown);
    press_at(state, point.x, point.y)
}

const POWER_OFF_ACTION: DesktopAction = DesktopAction::SessionDirective {
    directive: SessionDirective::PowerOff,
};

fn end_session_action(transaction: u64, phase: EndSessionPhase) -> DesktopAction {
    DesktopAction::SetEndSessionPhase { transaction, phase }
}

fn close_window_action(window: u64) -> DesktopAction {
    DesktopAction::RequestWindow {
        window,
        request: WindowRequest::Close,
    }
}

#[track_caller]
fn expect_end_session_query(action: DesktopAction) -> u64 {
    let DesktopAction::SetEndSessionPhase {
        transaction,
        phase: EndSessionPhase::Query,
    } = action
    else {
        panic!("expected EndSessionPhase::Query, got {action:?}");
    };
    transaction
}

fn empty_click_focus_state() -> DesktopState {
    let mut state = click_focus_state();
    state.windows.clear();
    state.focused_window = None;
    state
}

fn registered_participant(application_id: &str, count: u32) -> ApplicationEndSessionParticipant {
    ApplicationEndSessionParticipant {
        application_id: application_id.to_owned(),
        transaction: None,
        state: ParticipantState::Registered,
        count,
    }
}

fn logout_inhibitor(application_id: &str, flags: u32, count: u32) -> ApplicationInhibitor {
    ApplicationInhibitor {
        application_id: application_id.to_owned(),
        flags,
        count,
    }
}

fn shutdown_event(state: DesktopState, event: DesktopEvent) -> (DesktopState, DesktopAction) {
    send_answered_event(state, event)
}

fn shutdown_wake(state: DesktopState, elapsed_micros: u64) -> (DesktopState, DesktopAction) {
    shutdown_event(state, DesktopEvent::Wake { elapsed_micros })
}

fn running_shutdown(state: &DesktopState) -> ShutdownTransaction {
    running_shutdown_option(state).expect("a polite shutdown transaction must be running")
}

fn running_shutdown_option(state: &DesktopState) -> Option<ShutdownTransaction> {
    match generation_state(state).shutdown.clone() {
        Some(ShutdownState::Running(tx)) => Some(tx),
        _ => None,
    }
}

fn standing_question(state: &DesktopState) -> Option<ShutdownConfirmation> {
    match generation_state(state).shutdown.clone() {
        Some(ShutdownState::Confirmation(c)) => Some(c),
        _ => None,
    }
}

fn test_capture(capture: u64) -> seeddesk_core::desktop_protocol::DesktopCapture {
    let region = rect(0, 0, 640, 480);
    seeddesk_core::desktop_protocol::DesktopCapture {
        capture,
        width: 640,
        height: 480,
        frames_per_second: 30,
        source: DesktopCaptureSource::DesktopRegion { region }.identity(),
        cursor_mode: DesktopCaptureCursorMode::Hidden,
        scale_percent: 100,
        application_instance: None,
        frames: 12,
    }
}

fn with_every_operation_sent(mut state: DesktopState) -> DesktopState {
    for _ in 0..8 {
        let (next, action) = shutdown_wake(state, MIN_DESKTOP_WAKE_MICROS);
        state = next;
        if action == DesktopAction::None {
            return state;
        }
    }
    panic!("the shutdown kept sending operations");
}

enum ProgressButton {
    Cancel,
    Wait,
    Anyway,
}

fn press_confirmation_cancel(state: DesktopState) -> (DesktopState, DesktopAction) {
    let shown = standing_question(&state).unwrap();
    let cancel = center_of(
        shutdown_confirmation_layout(state.outputs[shown.output])
            .unwrap()
            .cancel,
    );
    press_at(state, cancel.x, cancel.y)
}

fn press_progress_button(
    state: DesktopState,
    button: ProgressButton,
) -> (DesktopState, DesktopAction) {
    let r = running_shutdown(&state);
    let layout = shutdown_progress_layout(state.outputs[r.output], r.stage).unwrap();
    let rect = match button {
        ProgressButton::Cancel => layout.cancel,
        ProgressButton::Wait => layout.wait.unwrap(),
        ProgressButton::Anyway => layout.anyway.unwrap(),
    };
    let pt = center_of(rect);
    press_at(state, pt.x, pt.y)
}

#[track_caller]
fn assert_shutdown_clear(state: &DesktopState, ctx: &str) {
    let g = owned_generation_state(state);
    assert_eq!((g.shutdown, g.session_end_directive), (None, None), "{ctx}");
}

fn widget_picker_state(state: DesktopState, picker: u64) -> DesktopState {
    pointer_event(state, DesktopEvent::WidgetPickRequested { picker }).0
}

#[test]
fn super_escape_modes_and_standing_surface_precedence() {
    let mut before = with_shutdown_shortcut(click_focus_state(), ShutdownShortcut::Immediate);
    before.focused_window = Some(1);
    let (state, action, consumed) = shutdown_chord(before.clone());
    assert_eq!(
        (action, consumed, open_menu_output(&state)),
        (POWER_OFF_ACTION, true, None)
    );
    assert_eq!(
        (state.focused_window, &state.windows),
        (before.focused_window, &before.windows)
    );
    assert!(!owned_generation_state(&state).locked());

    let (state, action, _) = shutdown_chord(press_super(before).0);
    assert_eq!(action, POWER_OFF_ACTION);
    let (state, action, consumed) = key_event(
        state,
        key_press(ESCAPE_EVDEV_CODE).mods(MOD_SUPER).released(),
    );
    assert_eq!((action, consumed), (DesktopAction::None, false));
    assert!(open_menu_output(&release_super(state).0).is_none());

    let confirmation =
        session_end_confirmation(click_focus_state(), "Restart", SessionDirective::Reboot);
    let (mut progress, action) = confirm_shutdown_with_pointer(confirmation.clone());
    let _ = expect_end_session_query(action);
    progress.captures.push(test_capture(77));
    progress.application_session_control.inhibitors =
        vec![logout_inhibitor("files", INHIBIT_LOGOUT, 1)];
    for (name, state) in [
        ("menu", open_menu(click_focus_state())),
        ("restart conf", confirmation),
        ("restart progress", progress),
        ("snipping", snipping_state(pt(12.0, 34.0), &two_screens())),
        (
            "widget picker",
            widget_picker_state(click_focus_state(), 71),
        ),
        ("lock", locked_state()),
        ("lock passphrase", type_passphrase(locked_state(), "seed")),
    ] {
        let (_, action, consumed) =
            shutdown_chord(with_shutdown_shortcut(state, ShutdownShortcut::Immediate));
        assert_eq!((action, consumed), (POWER_OFF_ACTION, true), "{name}");
    }

    let (state, action, consumed) = shutdown_chord(open_menu(click_focus_state()));
    assert_eq!(
        (action, consumed, open_menu_output(&state)),
        (DesktopAction::None, true, None)
    );
    assert!(standing_question(&state).is_some());
    for (name, state) in [
        ("snipping", snipping_state(pt(12.0, 34.0), &two_screens())),
        (
            "widget picker",
            widget_picker_state(click_focus_state(), 72),
        ),
    ] {
        let (state, action, consumed) = shutdown_chord(state);
        assert_eq!(
            (action, consumed, standing_question(&state)),
            (DesktopAction::None, true, None),
            "{name}"
        );
    }

    let mut desk = with_shutdown_shortcut(click_focus_state(), ShutdownShortcut::Off);
    desk.focused_window = Some(1);
    for (name, state) in [
        ("desktop", desk.clone()),
        ("menu", open_menu(desk.clone())),
        ("widget picker", widget_picker_state(desk, 73)),
        (
            "lock",
            with_shutdown_shortcut(locked_state(), ShutdownShortcut::Off),
        ),
    ] {
        let before_meta = (
            open_menu_output(&state),
            owned_generation_state(&state).locked(),
            state.focused_window,
        );
        let (state, action, consumed) = shutdown_chord(state);
        let after_meta = (
            open_menu_output(&state),
            owned_generation_state(&state).locked(),
            state.focused_window,
        );
        assert_eq!(
            (action, consumed, owned_generation_state(&state).shutdown),
            (DesktopAction::None, true, None),
            "{name}"
        );
        assert_eq!(after_meta, before_meta, "{name}");
    }
}

#[test]
fn only_super_and_escape_alone_power_the_machine_off() {
    for mods in [
        MOD_NONE,
        MOD_SUPER_SHIFT,
        MOD_SUPER_CTRL,
        MOD_SUPER_ALT,
        MOD_CTRL_ALT,
    ] {
        let (_, action, consumed) = press_key(click_focus_state(), mods, ESCAPE_EVDEV_CODE);
        assert_eq!((action, consumed), (DesktopAction::None, false), "{mods:?}");
    }

    let shifted = key_press(ESCAPE_EVDEV_CODE)
        .mods(MOD_SUPER)
        .with_other_modifiers();
    for choice in [
        ShutdownShortcut::Immediate,
        ShutdownShortcut::Ask,
        ShutdownShortcut::Off,
    ] {
        for other in [true, false] {
            let mut state = with_shutdown_shortcut(click_focus_state(), choice);
            state.keyboard.other_modifiers = other;
            assert_eq!(
                effective_fixed_shortcut(&state, shifted),
                None,
                "{choice:?} {other}"
            );
            let (after, action, consumed) = key_event(state, shifted);
            assert_eq!(
                (action, consumed),
                (DesktopAction::None, false),
                "{choice:?} {other}"
            );
            assert!(
                owned_generation_state(&after).shutdown.is_none(),
                "{choice:?} {other}"
            );
        }
    }

    let mut locked = with_shutdown_shortcut(locked_state(), ShutdownShortcut::Immediate);
    locked.keyboard.other_modifiers = true;
    let (after, action, _) = key_event(locked, shifted);
    let g = owned_generation_state(&after);
    assert!(action == DesktopAction::None && g.locked() && g.shutdown.is_none());
}

#[test]
fn super_escape_ask_confirmation_repeat_and_courteous_completion() {
    let mut before = click_focus_state();
    before.focused_window = Some(1);
    assert_eq!(shutdown_shortcut(&before), ShutdownShortcut::Ask);
    let (state, action, consumed) = shutdown_chord(before.clone());
    assert_eq!((action, consumed), (DesktopAction::None, true));
    let q = standing_question(&state).unwrap();
    assert_eq!(
        (q.choice, q.restore_focus, state.focused_window),
        (ShutdownConfirmationChoice::Cancel, Some(1), None)
    );
    assert_eq!(
        owned_generation_state(&state).session_end_directive,
        Some(SessionDirective::PowerOff)
    );
    assert_eq!(
        InteractionRoute::of(&state).keyboard(),
        InteractionOwner::ShutdownConfirmation
    );

    let (escaped, action, consumed) = press_key(state, MOD_NONE, ESCAPE_EVDEV_CODE);
    assert_eq!(
        (action, consumed, escaped.focused_window),
        (DesktopAction::None, true, Some(1))
    );
    assert_shutdown_clear(&escaped, "escape cancels");
    assert_eq!(escaped.windows, before.windows);

    let (two, _, _) = shutdown_chord(screen_state(pt(2400.0, 500.0), &two_screens()));
    assert_eq!(standing_question(&two).map(|q| q.output), Some(1));

    let (state, _, _) = shutdown_chord(press_super(click_focus_state()).0);
    let asked = standing_question(&state).unwrap();
    let (state, action) = shutdown_wake(state, 3_000_000);
    assert_eq!(
        (action, standing_question(&state)),
        (DesktopAction::None, Some(asked.clone()))
    );
    let (state, action, consumed) = shutdown_chord(state);
    assert_eq!(
        (action, consumed, standing_question(&state)),
        (DesktopAction::None, true, Some(asked))
    );

    let (state, _, _) = press_key(state, MOD_NONE, RIGHT_EVDEV_CODE);
    assert_eq!(
        standing_question(&state).map(|q| q.choice),
        Some(ShutdownConfirmationChoice::ShutDown)
    );
    for _ in 0..3 {
        let (_, action, consumed) = shutdown_chord(state.clone());
        assert_eq!((action, consumed), (DesktopAction::None, true));
    }
    let (state, action, _) = shutdown_chord(state);
    assert_eq!(action, DesktopAction::None);
    assert!(standing_question(&state).is_some() && running_shutdown_option(&state).is_none());

    let (mut state, action, consumed) = press_key(state, MOD_NONE, RETURN_EVDEV_CODE);
    assert_eq!((consumed, state.focused_window), (true, Some(1)));
    let tx = expect_end_session_query(action);
    let (repeated, action, consumed) = shutdown_chord(state.clone());
    assert!(consumed && !matches!(action, DesktopAction::SessionDirective { .. }));
    assert_eq!(
        (
            running_shutdown(&repeated).transaction,
            standing_question(&repeated)
        ),
        (tx, None)
    );

    for window in [1, 2, 3] {
        let (next, action) = shutdown_wake(state, MIN_DESKTOP_WAKE_MICROS);
        state = next;
        assert_eq!(action, close_window_action(window));
    }
    let (mut state, action) = shutdown_wake(state, MIN_DESKTOP_WAKE_MICROS);
    assert_eq!(action, end_session_action(tx, EndSessionPhase::End));
    state.windows.clear();
    state.focused_window = None;
    assert_eq!(
        shutdown_event(state, DesktopEvent::ApplicationSessionControlChanged).1,
        POWER_OFF_ACTION
    );
}

#[test]
fn super_escape_over_lock_screen_preserves_curtain_and_privacy() {
    let assert_curtain = |s: &DesktopState, owner: InteractionOwner| {
        assert!(owned_generation_state(s).locked() && s.focused_window.is_none());
        assert_eq!(s.appearance.scene_plane, ScenePlane::Exclusive);
        assert_eq!(InteractionRoute::of(s).keyboard(), owner);
    };

    let state = type_passphrase(locked_state(), "seed");
    assert_eq!(lock_of(&state).checking, Some(0));
    let (state, action, consumed) = shutdown_chord(state);
    assert_eq!(
        (action, consumed, lock_of(&state).typed),
        (
            DesktopAction::CancelSessionAuthentication { attempt: 0 },
            true,
            0
        )
    );
    let q = standing_question(&state).unwrap();
    assert_eq!(
        (q.choice, q.restore_focus),
        (ShutdownConfirmationChoice::Cancel, None)
    );
    assert_curtain(&state, InteractionOwner::ShutdownConfirmation);
    assert_eq!(
        InteractionRoute::of(&state).pointer(),
        InteractionOwner::ShutdownConfirmation
    );
    validate_private_state(&state).expect("question over lock validates");

    let (state, action, consumed) = type_character(state, 'x');
    assert_eq!(
        (action, consumed, lock_of(&state).typed),
        (DesktopAction::None, true, 0)
    );
    assert!(standing_question(&state).is_some());

    let (state, action, consumed) = press_key(state, MOD_NONE, ESCAPE_EVDEV_CODE);
    assert_eq!(
        (action, consumed, standing_question(&state)),
        (DesktopAction::None, true, None)
    );
    assert_curtain(&state, InteractionOwner::Lock);

    let (cancelled, action) = press_confirmation_cancel(shutdown_chord(state).0);
    assert_eq!(
        (action, standing_question(&cancelled)),
        (DesktopAction::None, None)
    );
    assert_curtain(&cancelled, InteractionOwner::Lock);

    let (state, _, _) = press_key(shutdown_chord(locked_state()).0, MOD_NONE, RIGHT_EVDEV_CODE);
    let (state, action, _) = press_key(state, MOD_NONE, RETURN_EVDEV_CODE);
    let tx = expect_end_session_query(action);
    assert_curtain(&state, InteractionOwner::Lock);
    validate_private_state(&state).expect("running shutdown at lock validates");

    let (state, action) = shutdown_wake(state, MIN_DESKTOP_WAKE_MICROS);
    assert_eq!(action, close_window_action(1));
    assert_curtain(&state, InteractionOwner::Lock);

    let settled = with_every_operation_sent(state);
    let typed = type_passphrase(settled.clone(), "s");
    assert_eq!(lock_of(&typed).typed, 1);
    let (cancelled, action) = press_progress_button(typed, ProgressButton::Cancel);
    assert_eq!(
        (action, running_shutdown_option(&cancelled)),
        (end_session_action(tx, EndSessionPhase::Cancel), None)
    );
    assert_curtain(&cancelled, InteractionOwner::Lock);

    let unlocked = answer_attempt(
        press_key(
            type_passphrase(settled, "seed"),
            MOD_NONE,
            RETURN_EVDEV_CODE,
        )
        .0,
        0,
        AuthenticationOutcome::Accepted,
    );
    assert!(!owned_generation_state(&unlocked).locked());
    assert_eq!(
        (
            unlocked.focused_window,
            running_shutdown(&unlocked).transaction
        ),
        (Some(1), tx)
    );

    let busier = |mut state: DesktopState| {
        let mut extra = state.windows[0].clone();
        extra.id = 9;
        state.windows.push(extra);
        state.application_session_control.inhibitors = vec![logout_inhibitor(
            FILE_EXPLORER_APPLICATION_ID,
            INHIBIT_LOGOUT,
            2,
        )];
        state
    };
    let run_to_attention = |state: DesktopState| {
        let s = press_key(shutdown_chord(state).0, MOD_NONE, RIGHT_EVDEV_CODE).0;
        let mut s = press_key(s, MOD_NONE, RETURN_EVDEV_CODE).0;
        for _ in 0..8 {
            if running_shutdown(&s).stage != ShutdownProgressStage::Grace {
                break;
            }
            s = shutdown_wake(s, SHUTDOWN_GRACE_MICROS).0;
        }
        assert_eq!(
            running_shutdown(&s).stage,
            ShutdownProgressStage::NeedsAttention
        );
        s
    };
    let composed = |state: &DesktopState| {
        let scene = compose_scene(state, None, SceneDetail::FULL);
        let rasters = scene.rasters_as_protocol();
        (scene.elements, rasters)
    };
    assert_ne!(
        composed(&shutdown_chord(click_focus_state()).0),
        composed(&shutdown_chord(busier(click_focus_state())).0)
    );
    assert_eq!(
        composed(&shutdown_chord(locked_state()).0),
        composed(&shutdown_chord(busier(locked_state())).0)
    );
    assert_eq!(
        composed(&run_to_attention(locked_state())),
        composed(&run_to_attention(busier(locked_state())))
    );
}

fn shutdown_shortcut_request(
    state: &mut DesktopState,
    application: &str,
    body: &str,
) -> DesktopAction {
    app_service_call(
        state,
        81,
        application,
        8,
        asking_program("/opt/seeddesk/settings", 5320),
        body.as_bytes().to_vec(),
    )
}

#[track_caller]
fn shutdown_shortcut_answer(action: &DesktopAction) -> ShutdownShortcutReply {
    decode_service_reply(action)
}

#[test]
fn the_requests_settings_sends_about_super_escape_are_understood() {
    const Q1: &str = r#"{"operation":"query","service":"shutdown_shortcut","version":1}"#;
    const SET_IMM: &str =
        r#"{"operation":"set","service":"shutdown_shortcut","version":1,"choice":"immediate"}"#;
    const SET_OFF: &str =
        r#"{"operation":"set","service":"shutdown_shortcut","version":1,"choice":"off"}"#;
    const SET_ASK: &str =
        r#"{"operation":"set","service":"shutdown_shortcut","version":1,"choice":"ask"}"#;

    let mut state = desk_state();
    for (body, kept) in [
        (Q1, "ask"),
        (SET_IMM, "immediate"),
        (SET_OFF, "off"),
        (Q1, "off"),
        (SET_ASK, "ask"),
    ] {
        let action = shutdown_shortcut_request(&mut state, SETTINGS_APPLICATION_ID, body);
        let expected = ShutdownShortcutReply::ShutdownShortcut {
            version: SHUTDOWN_SHORTCUT_SERVICE_VERSION,
            choice: kept.to_owned(),
        };
        assert_eq!(shutdown_shortcut_answer(&action), expected, "{body}");
        assert_eq!(shutdown_shortcut(&state).key(), kept, "{body}");
    }
    assert_eq!(
        serde_json::to_string(&ShutdownShortcutReply::ShutdownShortcut {
            version: 1,
            choice: "immediate".into()
        })
        .unwrap(),
        r#"{"result":"shutdown_shortcut","version":1,"choice":"immediate"}"#
    );
    assert_eq!(
        serde_json::to_string(&ShutdownShortcutReply::Unavailable {
            version: 1,
            reason: "No.".into()
        })
        .unwrap(),
        r#"{"result":"unavailable","version":1,"reason":"No."}"#
    );

    let mut live = click_focus_state();
    shutdown_shortcut_request(&mut live, SETTINGS_APPLICATION_ID, SET_IMM);
    assert_eq!(
        live.persistent_state.encode().get("shutdown_shortcut"),
        Some(&serde_json::json!("immediate"))
    );
    let (mut live, action, _) = shutdown_chord(live);
    assert_eq!(action, POWER_OFF_ACTION);
    shutdown_shortcut_request(&mut live, SETTINGS_APPLICATION_ID, SET_ASK);
    let (live, action, _) = shutdown_chord(live);
    assert_eq!(action, DesktopAction::None);
    assert!(standing_question(&live).is_some());

    let mut guard = desk_state();
    let action = shutdown_shortcut_request(&mut guard, FILE_EXPLORER_APPLICATION_ID, SET_IMM);
    if let DesktopAction::AnswerDesktopServiceRequest { body, .. } = &action {
        assert!(serde_json::from_slice::<ShutdownShortcutReply>(body).is_err());
    }
    assert_eq!(shutdown_shortcut(&guard), ShutdownShortcut::Ask);

    let with_desc = handle_desktop_service_request(
        &mut guard,
        82,
        DesktopServiceRequestSource::Application,
        SETTINGS_APPLICATION_ID.to_owned(),
        DesktopApplicationInstance::Launch { serial: 9 },
        asking_program("/opt/seeddesk/settings", 5321),
        SET_IMM.as_bytes().to_vec(),
        true,
    );
    let bad_bodies = [
        (
            "v2",
            r#"{"operation":"set","service":"shutdown_shortcut","version":2,"choice":"immediate"}"#,
        ),
        (
            "unknown",
            r#"{"operation":"set","service":"shutdown_shortcut","version":1,"choice":"later"}"#,
        ),
        (
            "missing",
            r#"{"operation":"set","service":"shutdown_shortcut","version":1}"#,
        ),
    ];
    assert!(matches!(
        shutdown_shortcut_answer(&with_desc),
        ShutdownShortcutReply::Unavailable { .. }
    ));
    for (why, body) in bad_bodies {
        let action = shutdown_shortcut_request(&mut guard, SETTINGS_APPLICATION_ID, body);
        assert!(
            matches!(
                shutdown_shortcut_answer(&action),
                ShutdownShortcutReply::Unavailable { .. }
            ),
            "{why}"
        );
        assert_eq!(shutdown_shortcut(&guard), ShutdownShortcut::Ask, "{why}");
    }

    let read = |v: serde_json::Value| {
        serde_json::from_value::<PersistentState>(v)
            .unwrap()
            .shutdown_shortcut
    };
    for stored in [
        serde_json::json!({"hidden_bars": []}),
        serde_json::json!({"hidden_bars": [], "shutdown_shortcut": "panic_button"}),
        serde_json::json!({"hidden_bars": [], "shutdown_shortcut": 3}),
    ] {
        assert_eq!(read(stored), ShutdownShortcut::Ask);
    }
    for choice in [
        ShutdownShortcut::Immediate,
        ShutdownShortcut::Ask,
        ShutdownShortcut::Off,
    ] {
        let written = serde_json::to_value(choice).unwrap();
        assert_eq!(written, serde_json::json!(choice.key()));
        assert_eq!(
            read(serde_json::json!({"hidden_bars": [], "shutdown_shortcut": written})),
            choice
        );
    }
}

#[test]
fn courteous_confirmation_cancellation_layout_and_surface_labels() {
    let before = click_focus_state();
    let conf = shutdown_confirmation(before.clone());
    assert_eq!(conf.appearance.scene_plane, ScenePlane::Modal);
    let (escaped, action, consumed) = press_key(conf.clone(), MOD_NONE, ESCAPE_EVDEV_CODE);
    assert_eq!(
        (action, consumed, escaped.focused_window),
        (DesktopAction::None, true, before.focused_window)
    );
    assert_eq!(
        (owned_generation_state(&escaped).shutdown, &escaped.windows),
        (None, &before.windows)
    );
    let (cancelled, action) = press_confirmation_cancel(conf);
    assert_eq!(
        (action, cancelled.focused_window),
        (DesktopAction::None, before.focused_window)
    );
    assert_eq!(owned_generation_state(&cancelled).shutdown, None);

    let mut busy = click_focus_state();
    busy.captures.push(test_capture(19));
    busy.application_session_control.inhibitors =
        vec![logout_inhibitor("files", INHIBIT_LOGOUT, 2)];
    let busy_conf = shutdown_confirmation(busy);
    assert_eq!(
        (
            logout_inhibitor_count(&busy_conf),
            trusted_inhibitor_labels(&busy_conf)
        ),
        (2, vec!["Files".to_owned()])
    );
    assert!(inhibitor_sentence(&busy_conf, SessionDirective::PowerOff)
        .unwrap()
        .contains("Files"));
    for screen in [
        rect(-480, 160, 480, 320),
        rect(0, 0, 640, 480),
        rect(640, -120, 960, 540),
    ] {
        let l = shutdown_confirmation_layout(screen).unwrap();
        assert!(
            rectangle_fits(l.panel, screen)
                && rectangle_fits(l.cancel, l.panel)
                && rectangle_fits(l.shutdown, l.panel)
        );
        assert!(l.cancel.right() <= l.shutdown.x);
    }

    const LABELS: &[(&str, SessionDirective, &str, &str, &str, &str)] = &[
        (
            "Log out",
            SessionDirective::EndSession,
            "Log out confirmation",
            "Safe logout progress",
            "Cancel log out",
            "Log out anyway",
        ),
        (
            "Restart",
            SessionDirective::Reboot,
            "Restart confirmation",
            "Safe restart progress",
            "Cancel restart",
            "Restart anyway",
        ),
        (
            "Shut down",
            SessionDirective::PowerOff,
            "Shutdown confirmation",
            "Safe shutdown progress",
            "Cancel shutdown",
            "Shut down anyway",
        ),
    ];
    for &(label, directive, conf_name, prog_name, cancel_label, force_label) in LABELS {
        let mut conf = session_end_confirmation(click_focus_state(), label, directive);
        let screen = conf.outputs[0];
        conf.pointer = center_of(shutdown_confirmation_layout(screen).unwrap().shutdown);
        let insp = shell_widget_inspection(&conf).unwrap();
        assert_eq!(
            (
                insp.nodes[1].label.as_str(),
                insp.nodes.last().unwrap().label.as_str()
            ),
            (conf_name, label)
        );

        let (mut progress, query) = confirm_shutdown_with_pointer(conf);
        let _ = expect_end_session_query(query);
        update_generation_state(&mut progress, |g| {
            let Some(ShutdownState::Running(tx)) = g.shutdown.as_mut() else {
                unreachable!()
            };
            tx.stage = ShutdownProgressStage::NeedsAttention;
        });
        let layout = shutdown_progress_layout(screen, running_shutdown(&progress).stage).unwrap();
        progress.pointer = center_of(layout.cancel);
        let insp = shell_widget_inspection(&progress).unwrap();
        assert!(insp.nodes.iter().any(|n| n.label == prog_name));
        assert_eq!(insp.nodes.last().unwrap().label, cancel_label);
        progress.pointer = center_of(layout.anyway.unwrap());
        assert_eq!(
            shell_widget_inspection(&progress)
                .unwrap()
                .nodes
                .last()
                .unwrap()
                .label,
            force_label
        );
    }

    for screen in [output(), rect(0, 0, 640, 360)] {
        let g = shutdown_progress_layout(screen, ShutdownProgressStage::Grace).unwrap();
        let a = shutdown_progress_layout(screen, ShutdownProgressStage::NeedsAttention).unwrap();
        assert_eq!(
            (g.panel, g.cancel, g.wait, g.anyway),
            (a.panel, a.cancel, None, None)
        );
        assert!(rectangle_intersection(g.cancel, a.wait.unwrap()).is_none());
        assert!(rectangle_intersection(g.cancel, a.anyway.unwrap()).is_none());
    }
    let mut initial = click_focus_state();
    initial.windows.truncate(1);
    let (mut state, _) = confirm_shutdown_with_pointer(shutdown_confirmation(initial));
    let r = running_shutdown(&state);
    let grace = shutdown_progress_layout(state.outputs[r.output], r.stage).unwrap();
    state.pointer = centre_of(grace.cancel);
    let state = shutdown_wake(state, MIN_DESKTOP_WAKE_MICROS).0;
    let state = shutdown_wake(state, MIN_DESKTOP_WAKE_MICROS).0;
    let state = shutdown_wake(state, SHUTDOWN_GRACE_MICROS).0;
    let (state, action) = press_at(
        state,
        grace.cancel.x as f64 + 1.0,
        grace.cancel.y as f64 + 1.0,
    );
    assert!(running_shutdown_option(&state).is_none());
    assert!(matches!(
        action,
        DesktopAction::SetEndSessionPhase {
            phase: EndSessionPhase::Cancel,
            ..
        }
    ));
}

#[test]
fn courteous_session_end_directives_negotiate_wait_cancel_and_override() {
    for (label, directive) in [
        ("Log out", SessionDirective::EndSession),
        ("Restart", SessionDirective::Reboot),
        ("Shut down", SessionDirective::PowerOff),
    ] {
        let conf = session_end_confirmation(empty_click_focus_state(), label, directive);
        assert_eq!(session_end_labels(directive).action, label);
        let (state, query) = confirm_shutdown_with_pointer(conf);
        let tx = expect_end_session_query(query);
        let (state, end) = shutdown_wake(state, MIN_DESKTOP_WAKE_MICROS);
        assert_eq!(end, end_session_action(tx, EndSessionPhase::End), "{label}");
        let (state, terminal) = shutdown_wake(state, MIN_DESKTOP_WAKE_MICROS);
        assert_eq!(
            terminal,
            DesktopAction::SessionDirective { directive },
            "{label}"
        );
        assert_shutdown_clear(&state, label);

        let mut initial = click_focus_state();
        initial.windows.truncate(1);
        let (state, query) =
            confirm_shutdown_with_pointer(session_end_confirmation(initial, label, directive));
        let tx = expect_end_session_query(query);
        let (state, close) = shutdown_wake(state, MIN_DESKTOP_WAKE_MICROS);
        assert!(
            matches!(close, DesktopAction::RequestWindow { .. }),
            "{label}"
        );
        let (state, end) = shutdown_wake(state, MIN_DESKTOP_WAKE_MICROS);
        assert_eq!(end, end_session_action(tx, EndSessionPhase::End), "{label}");
        let (attention, timeout) = shutdown_wake(state, SHUTDOWN_GRACE_MICROS);
        assert_eq!(timeout, DesktopAction::None, "{label}");
        assert_eq!(
            running_shutdown(&attention).stage,
            ShutdownProgressStage::NeedsAttention,
            "{label}"
        );
        assert_eq!(
            owned_generation_state(&attention).session_end_directive,
            Some(directive),
            "{label}"
        );

        let (cancelled, action) = press_progress_button(attention.clone(), ProgressButton::Cancel);
        assert_eq!(
            action,
            end_session_action(tx, EndSessionPhase::Cancel),
            "{label}"
        );
        assert_shutdown_clear(&cancelled, label);

        let (waiting, action) = press_progress_button(attention, ProgressButton::Wait);
        let r = running_shutdown(&waiting);
        assert_eq!(
            (action, r.stage, r.grace_remaining_micros),
            (
                DesktopAction::None,
                ShutdownProgressStage::Grace,
                SHUTDOWN_GRACE_MICROS
            ),
            "{label}"
        );
        let (attention, timeout) = shutdown_wake(waiting, SHUTDOWN_GRACE_MICROS);
        assert_eq!(timeout, DesktopAction::None, "{label}");
        let (forced, action) = press_progress_button(attention, ProgressButton::Anyway);
        assert_eq!(
            action,
            DesktopAction::SessionDirective { directive },
            "{label}"
        );
        assert_shutdown_clear(&forced, label);
    }

    let mut legacy = shutdown_confirmation(empty_click_focus_state());
    update_generation_state(&mut legacy, |g| g.session_end_directive = None);
    assert_eq!(
        requested_session_end_directive(&owned_generation_state(&legacy)),
        SessionDirective::PowerOff
    );
    let (state, query) = confirm_shutdown_with_pointer(legacy);
    let _ = expect_end_session_query(query);
    let (state, _) = shutdown_wake(state, MIN_DESKTOP_WAKE_MICROS);
    assert_eq!(
        shutdown_wake(state, MIN_DESKTOP_WAKE_MICROS).1,
        POWER_OFF_ACTION
    );
}

#[test]
fn courteous_shutdown_window_closing_and_cancellation() {
    let before = click_focus_state();
    let conf = shutdown_confirmation(before.clone());
    assert_eq!(conf.windows, before.windows);
    assert!(running_shutdown_option(&conf).is_none());
    let (mut state, action) = confirm_shutdown_with_pointer(conf);
    let tx = expect_end_session_query(action);
    assert_ne!(tx, 0);
    for window in [1, 2, 3] {
        let (next, action) = shutdown_wake(state, MIN_DESKTOP_WAKE_MICROS);
        state = next;
        assert_eq!(action, close_window_action(window));
    }
    let (state, action) = shutdown_wake(state, MIN_DESKTOP_WAKE_MICROS);
    assert_eq!(action, end_session_action(tx, EndSessionPhase::End));
    let (mut state, action) = shutdown_wake(state, MIN_DESKTOP_WAKE_MICROS);
    assert_eq!(action, DesktopAction::None);
    assert_eq!(
        running_shutdown(&state).asked_windows,
        BTreeSet::from([1, 2, 3])
    );
    state.windows.clear();
    state.focused_window = None;
    let (state, action) = shutdown_event(state, DesktopEvent::ApplicationSessionControlChanged);
    assert_eq!(
        (action, owned_generation_state(&state).shutdown),
        (POWER_OFF_ACTION, None)
    );
    assert_eq!(
        shutdown_wake(state, MIN_DESKTOP_WAKE_MICROS).1,
        DesktopAction::None
    );

    let mut initial = click_focus_state();
    initial.windows.truncate(1);
    initial.focused_window = Some(1);
    let template = initial.windows[0].clone();
    let (state, query) = confirm_shutdown_with_pointer(shutdown_confirmation(initial));
    let tx = expect_end_session_query(query);
    let (state, close) = shutdown_wake(state, MIN_DESKTOP_WAKE_MICROS);
    assert_eq!(close, close_window_action(1));
    let (mut state, end) = shutdown_wake(state, MIN_DESKTOP_WAKE_MICROS);
    assert_eq!(end, end_session_action(tx, EndSessionPhase::End));
    state.windows.push(DesktopWindow {
        launch_context: 0,
        id: 4,
        parent: None,
        ..template.clone()
    });
    state.windows.push(DesktopWindow {
        launch_context: 0,
        id: 5,
        parent: Some(1),
        title: "Save changes?".into(),
        ..template
    });
    let (state, action) = shutdown_event(state, DesktopEvent::ApplicationSessionControlChanged);
    assert_eq!(action, close_window_action(4));
    let (state, action) = shutdown_wake(state, MIN_DESKTOP_WAKE_MICROS);
    assert_eq!(
        (action, state.focused_window, state.appearance.scene_plane),
        (DesktopAction::None, Some(1), ScenePlane::Chrome)
    );
    assert_eq!(
        running_shutdown(&state).asked_windows,
        BTreeSet::from([1, 4])
    );

    let mut two = click_focus_state();
    two.windows.truncate(2);
    let (state, query) = confirm_shutdown_with_pointer(shutdown_confirmation(two));
    let tx = expect_end_session_query(query);
    let (mut state, close) = shutdown_wake(state, MIN_DESKTOP_WAKE_MICROS);
    assert_eq!(close, close_window_action(1));
    state.windows.retain(|w| w.id != 1);
    state.focused_window = Some(2);
    let (state, action) = press_progress_button(state, ProgressButton::Cancel);
    assert_eq!(action, end_session_action(tx, EndSessionPhase::Cancel));
    assert_eq!(
        (
            owned_generation_state(&state).shutdown,
            window_order(&state)
        ),
        (None, vec![2])
    );
    assert!(standing_question(&shutdown_confirmation(state)).is_some());
}

#[test]
fn courteous_shutdown_inhibitor_and_participant_protocol() {
    let mut inhibited = empty_click_focus_state();
    inhibited.application_session_control.inhibitors = vec![
        logout_inhibitor("files", INHIBIT_LOGOUT, 2),
        logout_inhibitor(
            "terminal",
            INHIBIT_LOGOUT | seeddesk_core::session_control::INHIBIT_IDLE,
            1,
        ),
    ];
    let (state, _) = confirm_shutdown_with_pointer(shutdown_confirmation(inhibited));
    let (state, a1) = shutdown_wake(state, MIN_DESKTOP_WAKE_MICROS);
    let (mut state, a2) = shutdown_wake(state, MIN_DESKTOP_WAKE_MICROS);
    assert_eq!((a1, a2), (DesktopAction::None, DesktopAction::None));
    state.application_session_control.inhibitors.remove(0);
    let (mut state, a3) = shutdown_event(state, DesktopEvent::ApplicationSessionControlChanged);
    assert_eq!(a3, DesktopAction::None);
    state.application_session_control.inhibitors.clear();
    state.application_session_control.capacity_exhausted = true;
    let (mut state, a4) = shutdown_event(state, DesktopEvent::ApplicationSessionControlChanged);
    assert_eq!(a4, DesktopAction::None);
    state.application_session_control.capacity_exhausted = false;
    let (state, a5) = shutdown_event(state, DesktopEvent::ApplicationSessionControlChanged);
    assert!(matches!(
        a5,
        DesktopAction::SetEndSessionPhase {
            phase: EndSessionPhase::End,
            ..
        }
    ));
    assert_eq!(
        shutdown_wake(state, MIN_DESKTOP_WAKE_MICROS).1,
        POWER_OFF_ACTION
    );

    let mut participating = empty_click_focus_state();
    participating.application_session_control.participants =
        vec![registered_participant("files", 2)];
    let (mut state, query) = confirm_shutdown_with_pointer(shutdown_confirmation(participating));
    let tx = expect_end_session_query(query);
    state.application_session_control.participants[0].transaction = Some(tx);
    state.application_session_control.participants[0].state = ParticipantState::QueryApproved;
    let (mut state, action) = shutdown_event(state, DesktopEvent::ApplicationSessionControlChanged);
    assert_eq!(action, end_session_action(tx, EndSessionPhase::End));
    state.application_session_control.participants[0].state = ParticipantState::EndRejected;
    let (mut state, action) = shutdown_event(state, DesktopEvent::ApplicationSessionControlChanged);
    assert_eq!(action, DesktopAction::None);
    state.application_session_control.participants[0].state = ParticipantState::EndApproved;
    assert_eq!(
        shutdown_event(state, DesktopEvent::ApplicationSessionControlChanged).1,
        POWER_OFF_ACTION
    );

    let mut state = empty_click_focus_state();
    state.application_session_control.participants = vec![registered_participant("fixture", 1)];
    open_shutdown_confirmation(&mut state, 0, SessionDirective::PowerOff);
    confirm_shutdown(&mut state);
    drive_shutdown(&mut state, DesktopAction::None);
    let mut tx = running_shutdown(&state);
    state.application_session_control.participants[0].transaction = Some(tx.transaction);
    state.application_session_control.participants[0].state = ParticipantState::QueryApproved;
    reconcile_shutdown(&state, &mut tx);
    assert!(pending_has(&tx.pending, ShutdownOperation::EndParticipants));

    let mut pending_check = tx.clone();
    state.application_session_control.participants[0].state = ParticipantState::QueryPending;
    reconcile_shutdown(&state, &mut pending_check);
    assert!(!pending_has(
        &pending_check.pending,
        ShutdownOperation::EndParticipants
    ));

    state.application_session_control.participants[0].state = ParticipantState::QueryApproved;
    update_generation_state(&mut state, |g| {
        g.shutdown = Some(ShutdownState::Running(tx))
    });
    state
        .application_session_control
        .inhibitors
        .push(logout_inhibitor("fixture", INHIBIT_LOGOUT, 1));
    assert_eq!(
        drive_shutdown(&mut state, DesktopAction::None),
        DesktopAction::None
    );
    assert!(!running_shutdown(&state).end_sent);
    state.application_session_control.inhibitors.clear();
    let end = drive_shutdown(&mut state, DesktopAction::None);
    assert!(matches!(
        end,
        DesktopAction::SetEndSessionPhase {
            phase: EndSessionPhase::End,
            ..
        }
    ));

    let mut initial = empty_click_focus_state();
    initial.application_session_control.participants = vec![registered_participant("files", 1)];
    let (mut state, query) = confirm_shutdown_with_pointer(shutdown_confirmation(initial));
    let tx = expect_end_session_query(query);
    state.application_session_control.participants[0].transaction = Some(tx);
    state.application_session_control.participants[0].state = ParticipantState::QueryApproved;
    let (state, action) = shutdown_event(state, DesktopEvent::ApplicationSessionControlChanged);
    assert_eq!(action, end_session_action(tx, EndSessionPhase::End));
    let (state, a1) = shutdown_event(state, DesktopEvent::ApplicationSessionControlChanged);
    let (mut state, a2) = shutdown_wake(state, MIN_DESKTOP_WAKE_MICROS);
    assert_eq!(
        (a1, a2, running_shutdown(&state).end_sent),
        (DesktopAction::None, DesktopAction::None, true)
    );
    state
        .application_session_control
        .participants
        .push(registered_participant("editor", 1));
    assert_eq!(
        shutdown_event(state, DesktopEvent::ApplicationSessionControlChanged).1,
        end_session_action(tx, EndSessionPhase::Query)
    );
}

fn ring_key_as_remote_power(state: DesktopState) -> (DesktopState, DesktopAction, bool) {
    expect_key(answer_with_reader(
        BrokerRequest::Key {
            source: seeddesk_core::desktop_protocol::KeyInputSource::Remote { input: 1 },
            state,
            key: key_press(116).remote(),
        },
        &desktop_policy(),
    ))
}

#[test]
fn the_owned_physical_power_button_always_uses_courteous_confirmation() {
    for shortcut in [
        ShutdownShortcut::Off,
        ShutdownShortcut::Immediate,
        ShutdownShortcut::Ask,
    ] {
        let mut initial = with_shutdown_shortcut(click_focus_state(), shortcut);
        initial.windows.truncate(1);
        initial.power.connected = true;
        initial.power.session_active = true;
        initial.power.power_key_owned = true;
        let _ = settle_power(&mut initial);
        let (question, action, consumed) = press_key(initial.clone(), MOD_NONE, 116);
        assert!(
            consumed && action == DesktopAction::None && standing_question(&question).is_some()
        );
        let (again, action, _) = press_key(question.clone(), MOD_NONE, 116);
        assert_eq!(
            (action, &generation_state(&again).shutdown),
            (DesktopAction::None, &generation_state(&question).shutdown)
        );
        let (running, query) = confirm_shutdown_with_pointer(question);
        let _ = expect_end_session_query(query);
        let tx = running_shutdown(&running).transaction;
        let (running, action, _) = press_key(running, MOD_NONE, 116);
        assert_eq!(running_shutdown(&running).transaction, tx);
        assert!(!matches!(action, DesktopAction::SessionDirective { .. }));
        for (owned, active, other) in [
            (false, true, false),
            (true, false, false),
            (true, true, true),
        ] {
            let mut unowned = initial.clone();
            unowned.power.power_key_owned = owned;
            unowned.power.session_active = active;
            unowned.power.other_power_key_owner = other;
            let (after, action, _) = press_key(unowned, MOD_NONE, 116);
            assert!(generation_state(&after).shutdown.is_none());
            assert!(!matches!(action, DesktopAction::SessionDirective { .. }));
        }
        let (after, action, _) = ring_key_as_remote_power(initial);
        assert!(generation_state(&after).shutdown.is_none());
        assert!(!matches!(action, DesktopAction::SessionDirective { .. }));
    }
}

#[test]
fn courteous_shutdown_stops_captures_and_waits_for_recording_saves() {
    let mut state = click_focus_state();
    state.windows.truncate(1);
    state.captures = (0..9).map(test_capture).collect();
    open_shutdown_confirmation(&mut state, 0, SessionDirective::PowerOff);
    confirm_shutdown(&mut state);
    let stopped: Vec<_> = (0..12)
        .filter_map(|_| match drive_shutdown(&mut state, DesktopAction::None) {
            DesktopAction::StopDesktopCapture { capture } => Some(capture),
            _ => None,
        })
        .collect();
    assert_eq!(stopped, (0..9).collect::<Vec<_>>());
    assert_eq!(running_shutdown(&state).asked_captures.len(), 9);
    validate_shutdown_state(&generation_state(&state)).unwrap();
    state.captures.retain(|c| c.capture == 8);
    drive_shutdown(&mut state, DesktopAction::None);
    let r = running_shutdown(&state);
    assert_eq!(
        (r.asked_captures, r.capacity_exhausted),
        (BTreeSet::from([8]), false)
    );

    let mut initial = empty_click_focus_state();
    initial.captures.push(test_capture(0));
    let conf = shutdown_confirmation(initial.clone());
    assert_ne!(conf.appearance.scene_plane, ScenePlane::Exclusive);
    let (cancelled, action) = press_confirmation_cancel(conf);
    assert_eq!(
        (action, &cancelled.captures),
        (DesktopAction::None, &initial.captures)
    );

    let (state, _) = confirm_shutdown_with_pointer(shutdown_confirmation(cancelled));
    let (state, a1) = shutdown_wake(state, MIN_DESKTOP_WAKE_MICROS);
    assert_eq!(a1, DesktopAction::StopDesktopCapture { capture: 0 });
    let (state, a2) = shutdown_wake(state, MIN_DESKTOP_WAKE_MICROS);
    assert!(matches!(
        a2,
        DesktopAction::SetEndSessionPhase {
            phase: EndSessionPhase::End,
            ..
        }
    ));
    let (mut state, a3) = shutdown_wake(state, SHUTDOWN_GRACE_MICROS);
    assert_eq!(a3, DesktopAction::None);
    state.captures.clear();
    let end_ev = capture_ended_event(0, 12, DesktopCaptureOutcome::Completed);
    assert_eq!(shutdown_event(state, end_ev).1, POWER_OFF_ACTION);

    let (mut state, action) = recording_state(pt(12.0, 34.0), &[output()]);
    let capture = expect_start_capture_id(&action);
    let running = owned_generation_state(&state).recording.unwrap();
    let frames = u64::from(running.frames_per_second) * 7;
    state.captures = vec![seeddesk_core::desktop_protocol::DesktopCapture {
        capture,
        width: running.width,
        height: running.height,
        frames_per_second: running.frames_per_second,
        source: running.source.identity(),
        cursor_mode: DesktopCaptureCursorMode::Embedded,
        scale_percent: running.scale_percent,
        application_instance: None,
        frames,
    }];
    let (state, _) = confirm_shutdown_with_pointer(shutdown_confirmation(state));
    let (mut state, action) = shutdown_wake(state, MIN_DESKTOP_WAKE_MICROS);
    assert_eq!(action, DesktopAction::StopDesktopCapture { capture });
    state.captures.clear();
    recording_completion_file(&running, frames);
    let ended = capture_ended_event(
        capture,
        u64::from(RecordingQuality::Balanced.frames_per_second()) * 7,
        DesktopCaptureOutcome::Completed,
    );
    let (state, action) = shutdown_event(state, ended);
    assert!(action != POWER_OFF_ACTION && recording_job_running(&state));
    let (mut state, action) = shutdown_wake(state, MIN_DESKTOP_WAKE_MICROS);
    assert_eq!(action, DesktopAction::None);
    let action = complete_recording_metadata(&mut state);
    let job_view = expect_background_job(&action);
    let job = job_view.job;
    assert_eq!(job_view.application_id, SAVER_APPLICATION_ID);
    let dest = session_home().unwrap().join(RECORDING_DIRECTORY_NAME);
    assert_eq!(
        job_view
            .parameters
            .get(MEDIA_DESTINATION_PARAMETER)
            .map(Vec::as_slice),
        dest.as_os_str().to_str().map(str::as_bytes)
    );
    let save = owned_generation_state(&state)
        .recording_save
        .first()
        .cloned()
        .unwrap();
    assert!(save.job == job && valid_saved_recording_path(&save.saved));
    let (state, action) = shutdown_wake(state, MIN_DESKTOP_WAKE_MICROS);
    assert_ne!(action, POWER_OFF_ACTION);
    let msg = shutdown_waiting_sentence(
        &state,
        &running_shutdown(&state),
        SessionDirective::PowerOff,
    );
    assert!(msg.contains("1 recording being written"));
    let (state, action) = shutdown_event(
        state,
        background_job_ended(job, BackgroundJobOutcome::Completed),
    );
    assert_eq!(
        owned_generation_state(&state)
            .recording_notice
            .and_then(|n| n.path),
        Some(save.saved)
    );
    assert_eq!(action, POWER_OFF_ACTION);

    for reverse in [false, true] {
        let mut state = finished_recording_state();
        let draft = recording_path(&state).unwrap();
        save_recording_draft(&mut state, draft, "SeedDesk-second.mp4".into(), None);
        let mut jobs: Vec<_> = generation_state(&state)
            .recording_save
            .iter()
            .map(|s| s.job)
            .collect();
        if reverse {
            jobs.reverse();
        }
        open_shutdown_confirmation(&mut state, 0, SessionDirective::PowerOff);
        let (state, _) = confirm_shutdown_with_pointer(state);
        let (state, a1) = shutdown_wake(state, MIN_DESKTOP_WAKE_MICROS);
        assert!(
            !matches!(a1, DesktopAction::SessionDirective { .. }) && recording_job_running(&state)
        );
        let (state, a2) = shutdown_event(
            state,
            background_job_ended(jobs[0], BackgroundJobOutcome::Completed),
        );
        assert!(
            !matches!(a2, DesktopAction::SessionDirective { .. }) && recording_job_running(&state)
        );
        assert!(generation_state(&state).shutdown.is_some());
        let (state, a3) = shutdown_event(
            state,
            background_job_ended(jobs[1], BackgroundJobOutcome::Completed),
        );
        assert!(
            !recording_job_running(&state) && a3 == POWER_OFF_ACTION,
            "reverse={reverse}"
        );
    }
}

#[test]
fn courteous_shutdown_reload_and_lock_boundaries() {
    let bump_owner = |state: &mut DesktopState| {
        update_generation_state(state, |g| match g.shutdown.as_mut() {
            Some(ShutdownState::Confirmation(c)) => c.owner.pid = c.owner.pid.saturating_add(1),
            Some(ShutdownState::Running(r)) => r.owner.pid = r.owner.pid.saturating_add(1),
            None => unreachable!(),
        });
    };

    let before = click_focus_state();
    let mut conf = session_end_confirmation(before.clone(), "Restart", SessionDirective::Reboot);
    bump_owner(&mut conf);
    let state = restore_state(conf);
    assert_shutdown_clear(&state, "replacement confirmation");
    assert_eq!(state.focused_window, before.focused_window);

    let (state, query) = confirm_shutdown_with_pointer(session_end_confirmation(
        empty_click_focus_state(),
        "Log out",
        SessionDirective::EndSession,
    ));
    let tx = expect_end_session_query(query);
    let (mut state, end) = shutdown_wake(state, MIN_DESKTOP_WAKE_MICROS);
    assert_eq!(end, end_session_action(tx, EndSessionPhase::End));
    bump_owner(&mut state);
    let state = restore_state(state);
    assert_shutdown_clear(&state, "replacement progress");
    assert_eq!(
        shutdown_wake(state, MIN_DESKTOP_WAKE_MICROS).1,
        end_session_action(tx, EndSessionPhase::Cancel)
    );

    for directive in [
        SessionDirective::EndSession,
        SessionDirective::Reboot,
        SessionDirective::PowerOff,
    ] {
        let mut state = locked_state();
        let action = activate_menu_action(
            &mut state,
            MenuAction::SessionEnd(directive),
            shell(output()),
            &[],
        );
        assert_eq!(action, DesktopAction::None, "{directive:?}");
        assert!(owned_generation_state(&state).locked(), "{directive:?}");
        assert_shutdown_clear(&state, "locked menu");
    }

    let (state, query) =
        confirm_shutdown_with_pointer(shutdown_confirmation(empty_click_focus_state()));
    let tx = expect_end_session_query(query);
    let (state, action, consumed) = press_key(state, MOD_SUPER, LOCK_EVDEV_CODE);
    assert_eq!(
        (consumed, action),
        (true, end_session_action(tx, EndSessionPhase::Cancel))
    );
    let g = owned_generation_state(&state);
    assert!(g.locked() && g.shutdown.is_none());
}

const FLOATING: Rect = rect(200, 150, 900, 600);
const FILLED: Rect = rect(0, 0, 1920, 1046);
const WHOLE_SCREEN: Rect = rect(0, 0, 1920, 1080);
const LEFT_HALF: Rect = rect(0, 0, 960, 1046);
const RIGHT_HALF: Rect = rect(960, 0, 960, 1046);
const TOP_LEFT: Rect = rect(0, 0, 960, 523);
const BOTTOM_LEFT: Rect = rect(0, 523, 960, 523);
const BOTTOM_RIGHT: Rect = rect(960, 523, 960, 523);
const BESIDE_LEFT_HALF: Rect = rect(1920, 0, 640, 990);
const BESIDE_FILLED: Rect = rect(1920, 0, 1280, 990);
const BESIDE_WHOLE_SCREEN: Rect = rect(1920, 0, 1280, 1024);
const BESIDE_FLOATING: Rect = rect(2120, 150, 900, 600);

fn broker_round_trip(held: &DesktopState, event: DesktopEvent) -> (DesktopState, DesktopState) {
    let response = super::handle_request(
        BrokerRequest::Event {
            state: held.for_generation(),
            event,
        },
        &DesktopPolicy::default(),
    );
    let (wire, _) = expect_updated(response);
    let mut applied = wire.clone();
    applied
        .resolve_composition_splices_from(held)
        .expect("rebuild composition splices");
    applied
        .resolve_held_raster_images_from(held)
        .expect("resolve held raster images");
    validate_migration(held, &applied).expect("broker accepts generation response");
    applied.adopt_unchanged_scene_from(held);
    (wire, applied)
}
