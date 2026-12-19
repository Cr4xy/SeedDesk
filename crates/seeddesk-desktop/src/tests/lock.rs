fn automatic_lock_state(seconds: u64) -> DesktopState {
    let mut state = click_focus_state();
    state.activity = DesktopActivity {
        serial: 41,
        idle_micros: 250_000,
    };
    state.persistent_state = serde_json::to_value(PersistentState {
        lock_after_seconds: LockAfterSeconds(seconds),
        ..PersistentState::default()
    })
    .unwrap()
    .into();
    migrate_state(state)
}

fn at_activity(mut state: DesktopState, serial: u64, idle_micros: u64) -> DesktopState {
    state.activity = DesktopActivity {
        serial,
        idle_micros,
    };
    migrate_state(state)
}

fn inhibitor(application_id: &str, count: u32) -> ApplicationIdleInhibitor {
    ApplicationIdleInhibitor {
        application_id: Some(application_id.to_owned()),
        count,
    }
}

#[test]
fn a_new_profile_locks_after_ten_minutes_and_older_profiles_migrate_to_that_default() {
    assert_eq!(
        PersistentState::default().lock_after_seconds,
        LockAfterSeconds(10 * 60)
    );
    assert_eq!(lock_after_label(10 * 60), "10 minutes");
    let older = serde_json::from_value::<PersistentState>(serde_json::json!({
        "hidden_bars": [],
        "pinned": [],
        "full_window_buttons": false,
        "future_preference": { "kept": true }
    }))
    .expect("state written before idle locking must migrate");
    assert_eq!(older.lock_after_seconds, LockAfterSeconds(10 * 60));
    assert_eq!(
        older.carried.get("future_preference"),
        Some(&serde_json::json!({ "kept": true }))
    );

    let short = serde_json::from_value::<PersistentState>(serde_json::json!({
        "lock_after_seconds": 2,
        "hidden_bars": [],
        "pinned": [],
        "full_window_buttons": false
    }))
    .expect("the VM's short persisted interval is still a numeric preference");
    assert_eq!(short.lock_after_seconds, LockAfterSeconds(2));
    assert_eq!(lock_after_label(2), "2 seconds");
}

#[test]
fn automatic_lock_uses_the_exact_monotonic_deadline_and_late_wakes_lock_once() {
    let state = automatic_lock_state(2);
    let idle = owned_generation_state(&state).idle_lock;
    assert_eq!(idle.deadline_idle_micros, 2_250_000);
    assert_eq!(state.wake_after_micros, Some(2_000_000));

    let before = at_activity(state.clone(), 41, idle.deadline_idle_micros - 1);
    assert!(!owned_generation_state(&before).locked());

    let exact = at_activity(state.clone(), 41, idle.deadline_idle_micros);
    assert!(
        owned_generation_state(&exact).locked(),
        "the exact deadline is due"
    );
    let keyboard_settle = lock_of(&exact).keyboard_settle_micros;
    assert_eq!(
        exact.wake_after_micros,
        Some(keyboard_settle),
        "the new lock wakes only for keyboard recovery"
    );
    let exact = wake(exact, keyboard_settle);
    assert_eq!(
        exact.wake_after_micros, None,
        "a settled locked session has no idle wake"
    );

    let mut late = state;
    late.activity.idle_micros = idle.deadline_idle_micros + 700_000;
    let late = updated_state(answered_event(
        late,
        DesktopEvent::Wake { elapsed_micros: 1 },
    ));
    assert!(
        owned_generation_state(&late).locked(),
        "the measured idle age, not an on-time wake assumption, decides"
    );
    let again = wake(late, 5_000_000);
    assert!(owned_generation_state(&again).locked());
    assert_eq!(again.wake_after_micros, None);
}

#[test]
fn every_physical_input_kind_resets_the_interval_even_when_a_client_gets_it() {
    let baseline = automatic_lock_state(2);
    let events = [
        pointer_motion(300.0, 300.0),
        pointer_button_on(
            272,
            Point { x: 300.0, y: 300.0 },
            DesktopPointerButtonState::Released,
            Some(2),
        ),
        DesktopEvent::PointerAxis { vertical: 1.0 },
    ];
    for (offset, event) in events.into_iter().enumerate() {
        let mut state = baseline.clone();
        state.activity = DesktopActivity {
            serial: 42 + u64::try_from(offset).unwrap(),
            idle_micros: 125_000,
        };
        let state = updated_state(answered_event(state, event));
        let idle = owned_generation_state(&state).idle_lock;
        assert_eq!(idle.activity_serial, state.activity.serial);
        assert_eq!(idle.deadline_idle_micros, 2_000_000);
        assert_eq!(state.wake_after_micros, Some(1_875_000));
    }

    let mut state = baseline;
    state.activity = DesktopActivity {
        serial: 55,
        idle_micros: 125_000,
    };
    let (state, action, consumed) = key_event(state, key_press(TYPING_EVDEV_CODE).with_text('a'));
    assert_eq!(action, DesktopAction::None);
    assert!(!consumed, "the focused application receives this key");
    assert_eq!(owned_generation_state(&state).idle_lock.activity_serial, 55);
    assert_eq!(state.wake_after_micros, Some(1_875_000));
}

#[test]
fn drawing_clocks_statistics_and_ordinary_wakes_are_not_user_activity() {
    // Exercise the running desktop after its independent initial device query.
    let _ = settle_mouse();
    let baseline = automatic_lock_state(2);
    let deadline = owned_generation_state(&baseline)
        .idle_lock
        .deadline_idle_micros;
    for event in [
        DesktopEvent::Clock {
            time: WallClockTime {
                year: 2040,
                month: 6,
                day: 7,
                hour: 8,
                minute: 9,
                second: 10,
            },
        },
        DesktopEvent::Frames {
            interval_micros: 1_000_000,
            displays: Vec::new(),
        },
        DesktopEvent::Wake {
            elapsed_micros: 500_000,
        },
    ] {
        let mut state = baseline.clone();
        state.activity.idle_micros = 1_000_000;
        let (state, _) = expect_updated(answered_event(state, event));
        assert!(!owned_generation_state(&state).locked());
        assert_eq!(
            owned_generation_state(&state)
                .idle_lock
                .deadline_idle_micros,
            deadline,
            "a non-input event must not restart the idle interval"
        );
    }
}

#[test]
fn never_and_an_already_locked_session_create_no_idle_wakeups() {
    let mut never = automatic_lock_state(0);
    never.activity.idle_micros = 1_000_000_000;
    let never = updated_state(answered_event(
        never,
        DesktopEvent::Wake {
            elapsed_micros: 1_000_000_000,
        },
    ));
    assert!(!owned_generation_state(&never).locked());
    assert_eq!(never.wake_after_micros, None);

    let mut locked = automatic_lock_state(2);
    lock_desktop(&mut locked);
    refresh_scene(&mut locked);
    assert!(owned_generation_state(&locked).locked());
    let keyboard_settle = lock_of(&locked).keyboard_settle_micros;
    let locked = wake(locked, keyboard_settle);
    assert_eq!(locked.wake_after_micros, None);
}

#[test]
fn inhibitors_pause_only_automatic_lock_and_the_final_release_gets_fresh_grace() {
    let mut state = automatic_lock_state(2);
    state.idle_inhibitors = vec![inhibitor("reader", 2), inhibitor("presenter", 1)];
    state = at_activity(state, 41, 1_000_000);
    assert!(owned_generation_state(&state).idle_lock.inhibited);
    assert_eq!(state.wake_after_micros, None);

    state.activity.idle_micros = 20_000_000;
    state.idle_inhibitors.remove(0);
    state = migrate_state(state);
    assert!(!owned_generation_state(&state).locked());
    assert!(owned_generation_state(&state).idle_lock.inhibited);
    assert_eq!(state.wake_after_micros, None);

    state.idle_inhibitors.clear();
    state = migrate_state(state);
    let fresh_deadline = owned_generation_state(&state)
        .idle_lock
        .deadline_idle_micros;
    assert_eq!(fresh_deadline, 22_000_000);
    assert_eq!(state.wake_after_micros, Some(2_000_000));
    let before = at_activity(state.clone(), 41, fresh_deadline - 1);
    assert!(!owned_generation_state(&before).locked());
    let due = at_activity(state, 41, fresh_deadline);
    assert!(owned_generation_state(&due).locked());

    let mut manual = automatic_lock_state(2);
    manual.idle_inhibitors = vec![inhibitor("presenter", 1)];
    manual = migrate_state(manual);
    let (manual, action, consumed) = key_event(manual, key_press(LOCK_EVDEV_CODE).mods(MOD_SUPER));
    assert_eq!(action, DesktopAction::None);
    assert!(consumed);
    assert!(
        owned_generation_state(&manual).locked(),
        "a standard inhibitor cannot block Super+L"
    );
}

#[test]
fn portal_idle_flags_in_session_control_share_automatic_lock_policy() {
    let mut state = automatic_lock_state(2);
    state.activity.idle_micros = 20_000_000;
    state.application_session_control.inhibitors = vec![ApplicationInhibitor {
        application_id: "reader".to_owned(),
        flags: INHIBIT_IDLE,
        count: 1,
    }];
    state = migrate_state(state);
    assert!(!owned_generation_state(&state).locked());
    assert!(owned_generation_state(&state).idle_lock.inhibited);
    assert_eq!(state.wake_after_micros, None);

    state.application_session_control.inhibitors.clear();
    state = migrate_state(state);
    assert_eq!(
        owned_generation_state(&state)
            .idle_lock
            .deadline_idle_micros,
        22_000_000,
        "releasing the final portal inhibitor starts fresh grace"
    );

    let mut logout_only = automatic_lock_state(2);
    logout_only.activity.idle_micros = 3_000_000;
    logout_only.application_session_control.inhibitors = vec![ApplicationInhibitor {
        application_id: "editor".to_owned(),
        flags: INHIBIT_LOGOUT,
        count: 1,
    }];
    logout_only = migrate_state(logout_only);
    assert!(
        owned_generation_state(&logout_only).locked(),
        "a non-idle portal flag must not hold automatic locking off"
    );

    let mut overflow = automatic_lock_state(2);
    overflow.activity.idle_micros = 20_000_000;
    overflow.application_session_control.capacity_exhausted = true;
    overflow = migrate_state(overflow);
    assert!(owned_generation_state(&overflow).idle_lock.inhibited);
    assert!(
        !owned_generation_state(&overflow).locked(),
        "an omitted bounded record must fail closed for automatic locking"
    );
}

#[test]
fn unlocking_starts_a_whole_new_interval() {
    let mut state = automatic_lock_state(2);
    state.activity.idle_micros = 9_000_000;
    state = migrate_state(state);
    assert!(owned_generation_state(&state).locked());
    update_generation_state(&mut state, |generation| {
        generation.lock.as_mut().unwrap().checking = Some(0);
    });
    let state = answer_attempt(state, 0, AuthenticationOutcome::Accepted);
    assert!(!owned_generation_state(&state).locked());
    assert_eq!(
        owned_generation_state(&state)
            .idle_lock
            .deadline_idle_micros,
        11_000_000
    );
    assert_eq!(state.wake_after_micros, Some(2_000_000));
}

#[test]
fn recording_uses_the_same_inhibition_transition_and_stopping_gets_fresh_grace() {
    a_session_home_is_standing();
    let mut state = automatic_lock_state(2);
    let source = DesktopCaptureSource::DesktopRegion { region: output() };
    let quality = RecordingQuality::Balanced;
    let scale_percent = quality.scale_percent();
    let (width, height) = capture_device_size(source.initial_region(), scale_percent);
    let path = recording_draft_directory()
        .unwrap()
        .join(".draft-idle-inhibition.mp4")
        .to_string_lossy()
        .into_owned();
    update_generation_state(&mut state, |generation| {
        generation.recording = Some(Recording {
            audio_lost: Vec::new(),
            capture: 7,
            output: 0,
            path,
            region: Some(output()),
            source,
            quality,
            scale_percent,
            width: u32::try_from(width).unwrap(),
            height: u32::try_from(height).unwrap(),
            frames_per_second: quality.frames_per_second(),
            microphone: None,
            system: None,
            finalizing: false,
            stop_reason: None,
        });
    });
    state.activity.idle_micros = 20_000_000;
    state = migrate_state(state);
    assert!(!owned_generation_state(&state).locked());
    assert!(owned_generation_state(&state).idle_lock.inhibited);
    assert_eq!(state.wake_after_micros, None);

    update_generation_state(&mut state, |generation| generation.recording = None);
    state = migrate_state(state);
    assert_eq!(
        owned_generation_state(&state)
            .idle_lock
            .deadline_idle_micros,
        22_000_000
    );
    let state = at_activity(state, 41, 22_000_000);
    assert!(owned_generation_state(&state).locked());
}

#[test]
fn idle_state_and_active_inhibitors_survive_reload_and_share_the_earliest_wake() {
    let mut state = automatic_lock_state(2);
    let expected = owned_generation_state(&state).idle_lock;
    state.idle_inhibitors = vec![inhibitor("reader", 1)];
    state = migrate_state(state);
    let inhibited = owned_generation_state(&state).idle_lock;
    let state = restore_state(state.clone());
    assert_eq!(state.idle_inhibitors, vec![inhibitor("reader", 1)]);
    assert_eq!(owned_generation_state(&state).idle_lock, inhibited);

    let mut animated = automatic_lock_state(2);
    update_generation_state(&mut animated, |generation| {
        generation.float = Some(SproutFloat {
            output: 0,
            micros: 0,
            released_micros: None,
        });
    });
    animated = migrate_state(animated);
    assert_eq!(
        animated.wake_after_micros,
        Some(FLOAT_FRAME_MICROS),
        "idle policy composes with the earlier animation deadline"
    );
    assert_eq!(expected.deadline_idle_micros, 2_250_000);
}

fn restored_after_failure(
    idle_micros: u64,
    inhibitors: Vec<ApplicationIdleInhibitor>,
    recovering: bool,
) -> DesktopState {
    let mut state = automatic_lock_state(2);
    // A failed worker takes its private state, idle deadline included, with it.
    state.generation_state = PrivateState::default();
    state.activity = DesktopActivity {
        serial: 41,
        idle_micros,
    };
    state.idle_inhibitors = inhibitors;
    let previous = RECOVERY_REPLACEMENT.with(|replacement| replacement.replace(recovering));
    let response = restore(state);
    RECOVERY_REPLACEMENT.with(|replacement| replacement.set(previous));
    expect_restored(response)
}

#[test]
fn a_recovered_desktop_idle_past_lock_after_comes_back_locked() {
    let state = restored_after_failure(2_000_000, Vec::new(), true);
    assert!(owned_generation_state(&state).locked());
}

#[test]
fn a_recovered_desktop_counts_idle_time_from_the_last_input() {
    let state = restored_after_failure(1_500_000, Vec::new(), true);
    assert!(!owned_generation_state(&state).locked());
    assert_eq!(
        owned_generation_state(&state)
            .idle_lock
            .deadline_idle_micros,
        2_000_000,
        "the deadline the last input gave, not a new interval"
    );
    let mut later = state;
    later.activity.idle_micros = 2_000_000;
    let later = updated_state(answered_event(
        later,
        DesktopEvent::Wake {
            elapsed_micros: 500_000,
        },
    ));
    assert!(owned_generation_state(&later).locked());
}

#[test]
fn a_recovered_desktop_held_awake_by_an_inhibitor_stays_unlocked() {
    let state = restored_after_failure(5_000_000, vec![inhibitor("reader", 1)], true);
    assert!(!owned_generation_state(&state).locked());
}

#[test]
fn a_desktop_restored_without_recovery_gets_a_whole_interval() {
    let state = restored_after_failure(5_000_000, Vec::new(), false);
    assert!(!owned_generation_state(&state).locked());
    assert_eq!(
        owned_generation_state(&state)
            .idle_lock
            .deadline_idle_micros,
        7_000_000
    );
}

/// Locked session with one focused window, matching the menu's Lock entry. Clears the
/// process-global passphrase buffer so typing from one test cannot leak into the next.
fn locked_state() -> DesktopState {
    clear_lock_secret();
    let mut state = click_focus_state();
    state.focused_window = Some(1);
    let state = open_menu(state);
    let position = menu_footer_center("Lock");
    let (state, action) = press_at(state, position.x, position.y);
    assert_eq!(action, DesktopAction::None);
    assert!(
        owned_generation_state(&state).locked(),
        "the fixture must lock"
    );
    state
}

/// The key every character in these tests is typed on. Which key it is only
/// matters to the codes a field reads instead of the character — none of
/// which is a letter.
const TYPING_EVDEV_CODE: u32 = 30;

/// Simulates typing one character as press + release (physical evdev code and mapped char), because
/// the field distinguishes a held key from a released one.
fn type_character(state: DesktopState, character: char) -> (DesktopState, DesktopAction, bool) {
    let (state, action, consumed) =
        key_event(state, key_press(TYPING_EVDEV_CODE).with_text(character));
    let (state, ..) = key_event(state, key_press(TYPING_EVDEV_CODE).released());
    (state, action, consumed)
}

fn password_prompt_state(mut state: DesktopState) -> DesktopState {
    if lock_of(&state).checking.is_none() && lock_of(&state).cooldown_micros == 0 {
        let action = offer_lock_passphrase(&mut state);
        let DesktopAction::AuthenticateSession { attempt, .. } = action else {
            panic!("begin PAM");
        };
        receive_lock_prompt(&mut state, attempt, password_prompt());
    }
    state
}

fn type_passphrase(state: DesktopState, passphrase: &str) -> DesktopState {
    let mut state = password_prompt_state(state);
    for character in passphrase.chars() {
        let (typed, action, consumed) = type_character(state, character);
        assert_eq!(action, DesktopAction::None);
        assert!(consumed, "a character typed at the lock screen is its own");
        state = typed;
    }
    state
}

fn password_prompt() -> SessionPrompt {
    instruction(1, "Password:", SessionPromptStyle::Masked)
}

fn respond_session(attempt: u64, prompt: u64, response: &str) -> DesktopAction {
    DesktopAction::RespondSession {
        attempt,
        prompt,
        response: SessionResponse::copy_of(response).unwrap(),
    }
}

fn device_start_kinds(actions: &[DesktopAction]) -> Vec<SessionCredential> {
    device_starts(actions)
        .into_iter()
        .map(|(credential, _)| credential)
        .collect()
}

#[track_caller]
fn answer_attempt(
    state: DesktopState,
    attempt: u64,
    outcome: AuthenticationOutcome,
) -> DesktopState {
    let (state, action) = send_event(
        state,
        DesktopEvent::SessionAuthenticated { attempt, outcome },
    );
    assert_eq!(action, DesktopAction::None);
    state
}

/// One wake-up, and what it left the desktop asking the broker for. A retry
/// wait that has just run out answers with the transaction it opened.
#[track_caller]
fn wake_with_action(state: DesktopState, elapsed_micros: u64) -> (DesktopState, DesktopAction) {
    let (state, action) = send_answered_event(state, DesktopEvent::Wake { elapsed_micros });
    let action = apply_test_text_input(&state, action);
    (state, action)
}

/// The line under the field, read the way the screen draws it: the pager is
/// named only when the module has really said more than its block can hold.
fn answer_line(state: &DesktopState) -> String {
    let width = lock_layout(state.outputs[0])
        .expect("the prompt must fit")
        .messages
        .width;
    let paged = lock_message_lines(width).len() > LOCK_MESSAGE_ROWS as usize;
    lock_answer_line(lock_of(state), paged).0
}

fn lock_of(state: &DesktopState) -> Lock {
    generation_state(state)
        .lock
        .expect("the session must be locked")
}

/// The dots the field is drawing, which is the only thing the scene ever
/// says about a passphrase.
fn lock_dots(state: &DesktopState) -> usize {
    let field = lock_layout(state.outputs[0])
        .expect("the prompt must fit")
        .field;
    state
        .scene
        .iter()
        .filter(|element| {
            element.rgba == text_rgba()
                && element.rectangle.width == units(LOCK_DOT_SIZE)
                && element.rectangle.height == units(LOCK_DOT_SIZE)
                && element.rectangle.fits(field)
        })
        .count()
}

/// The caret the field draws where the next character would land, which is
/// there exactly when the field is taking characters at all.
fn lock_carets(state: &DesktopState) -> usize {
    let field = lock_layout(state.outputs[0])
        .expect("the prompt must fit")
        .field;
    state
        .scene
        .iter()
        .filter(|element| {
            element.rgba == lock_caret_rgba()
                && element.rectangle.width == units(lock_caret_width())
                && element.rectangle.height == units(field.height - lock_caret_inset() * 2)
                && element.rectangle.fits(field)
        })
        .count()
}

fn lock_selection_marks(state: &DesktopState) -> usize {
    let field = lock_layout(state.outputs[0])
        .expect("the prompt must fit")
        .field;
    state
        .scene
        .iter()
        .filter(|element| element.rgba == lock_selection_rgba() && element.rectangle.fits(field))
        .count()
}

#[test]
fn super_l_locks_the_session_and_takes_the_desktop_with_it() {
    clear_lock_secret();
    let mut state = open_menu(click_focus_state());
    state.focused_window = Some(1);
    let (state, action, consumed) = press_key(state, MOD_SUPER, LOCK_EVDEV_CODE);
    assert_eq!(action, DesktopAction::None);
    assert!(consumed, "the combination is the desktop's own");
    assert!(owned_generation_state(&state).locked());
    assert_eq!(
        state.focused_window, None,
        "the window being typed into loses the keyboard in the same answer"
    );
    assert_eq!(
        owned_generation_state(&state)
            .lock
            .and_then(|lock| lock.restore_focus),
        Some(1),
        "and is remembered so that unlocking gives the session back as it was"
    );
    assert!(
        open_menu_output(&state).is_none(),
        "an open menu is a question asked of a session that has since been locked"
    );
    assert!(
        !state.scene.iter().any(|element| element.rgba == bar_rgba()),
        "and the bar goes behind the screen with everything else"
    );
}

/// The broker turns `lock_screen` into logind's `LockedHint`, which users and the fresh-install run
/// wait on before typing immediately. Any delay before the field accepts keys would drop the start
/// of that password.
#[test]
fn a_password_typed_as_soon_as_super_l_reports_the_lock_unlocks_it() {
    clear_lock_secret();
    let mut state = click_focus_state();
    state.focused_window = Some(1);
    let (mut state, action, consumed) = press_key(state, MOD_SUPER, LOCK_EVDEV_CODE);
    assert_eq!(action, DesktopAction::None);
    assert!(consumed);
    assert!(
        state.appearance.lock_screen,
        "the answer that raises the lock screen tells the machine the login is locked"
    );
    let mut begun = None;
    for character in "Test123".chars() {
        let (typed, action, consumed) = type_character(state, character);
        assert!(consumed, "a character typed at the lock screen is its own");
        match action {
            DesktopAction::AuthenticateSession { attempt, .. } => {
                assert!(begun.is_none(), "one attempt for one password");
                begun = Some(attempt);
            }
            other => assert_eq!(other, DesktopAction::None),
        }
        state = typed;
    }
    let attempt = begun.expect("the first character typed at the lock screen begins the check");
    let (mut state, action, consumed) = press_key(state, MOD_NONE, RETURN_EVDEV_CODE);
    assert!(consumed);
    assert_eq!(
        action,
        DesktopAction::None,
        "the Enter waits for the question"
    );
    let action = receive_lock_prompt(&mut state, attempt, password_prompt());
    assert_eq!(
        action,
        respond_session(attempt, 1, "Test123"),
        "and the whole password, typed with no pause, is the answer"
    );
}

#[test]
fn the_lock_screen_stands_over_every_client_and_owns_the_pointer() {
    let state = locked_state();
    assert_eq!(
        state.appearance.scene_plane,
        ScenePlane::Exclusive,
        "a lock screen a client popup could draw over, or one that let a \
         program watch the pointer, is not holding the session shut"
    );
    let state = type_passphrase(state, "seed");
    let (state, _, _) = press_key(state, MOD_NONE, RETURN_EVDEV_CODE);
    let unlocked = answer_attempt(state, 0, AuthenticationOutcome::Accepted);
    assert!(!owned_generation_state(&unlocked).locked());
    assert_eq!(unlocked.appearance.scene_plane, ScenePlane::Chrome);
}

/// Locking hides the panel bars and their window buttons; unlocking restores the bars without
/// un-minimizing windows behind the lock screen.
#[test]
fn a_minimized_window_stays_minimized_through_lock_and_unlock() {
    clear_lock_secret();
    let mut state = click_focus_state();
    state.focused_window = Some(1);
    assert!(window_has_button(&state, 2), "the bar lists the window");
    minimize_window(&mut state, 2);
    assert!(!state.windows[1].presentation.shown);
    let state = open_menu(state);
    let position = menu_footer_center("Lock");
    let (state, _) = press_at(state, position.x, position.y);
    assert!(owned_generation_state(&state).locked());
    let (state, _) = expect_updated(answered_event(state, DesktopEvent::StateChanged));
    assert!(
        !state.windows[1].presentation.shown,
        "the window stays put away behind the curtain"
    );
    let state = type_passphrase(state, "seed");
    let (state, _, _) = press_key(state, MOD_NONE, RETURN_EVDEV_CODE);
    let unlocked = answer_attempt(state, 0, AuthenticationOutcome::Accepted);
    assert!(!owned_generation_state(&unlocked).locked());
    assert!(
        !unlocked.windows[1].presentation.shown,
        "unlocking does not bring a minimized window back"
    );
    assert!(
        owned_generation_state(&unlocked).desktops.windows[&2].minimized,
        "and it is still minimized, to come back through its button"
    );
    assert!(window_has_button(&unlocked, 2));
    assert_eq!(unlocked.focused_window, Some(1));
}

#[test]
fn every_key_at_the_lock_screen_belongs_to_the_lock_screen() {
    // No listed key may reach a client or trigger unlocked-desktop actions; the only intentional
    // exception is the shutdown chord (tested separately).
    let state = locked_state();
    let mut state = state;
    for (modifiers, evdev_code) in [
        (MOD_NONE, PRINT_EVDEV_CODE),
        (MOD_SUPER, TERMINAL_EVDEV_CODE),
        (MOD_SUPER, LEFT_EVDEV_CODE),
        (MOD_ALT, TAB_EVDEV_CODE),
    ] {
        let (pressed, action, consumed) = press_key(state, modifiers, evdev_code);
        assert_eq!(
            action,
            DesktopAction::None,
            "key {evdev_code} must do nothing at a locked desktop"
        );
        assert!(consumed, "key {evdev_code} must not reach a client");
        state = pressed;
        assert!(owned_generation_state(&state).locked());
        assert!(snip_state(&state).is_none(), "and must open no tool");
        assert!(switcher_state(&state).is_none(), "and no switcher");
        assert_eq!(state.focused_window, None, "and hand out no keyboard");
    }
    // A key the broker keeps is news rather than an offer: it was answered
    // before the desktop heard of it, and its routing is not the lock's to
    // decide.
    let (state, action, consumed) = key_event(
        state,
        key_press(17).mods(MOD_SUPER).with_text('w').broker_owned(),
    );
    assert_eq!(action, DesktopAction::None);
    assert!(!consumed);
    assert_eq!(lock_of(&state).typed, 0, "and types nothing into the field");
}

/// Intentional exception: when configured for immediate power-off, the shutdown chord acts from
/// behind the lock curtain without requiring the passphrase first.
#[test]
fn the_shutdown_chord_is_answered_from_behind_the_lock_curtain() {
    let state = type_passphrase(
        with_shutdown_shortcut(locked_state(), ShutdownShortcut::Immediate),
        "seed",
    );
    let (state, action, consumed) = shutdown_chord(state);
    assert_eq!(
        action,
        DesktopAction::SessionDirective {
            directive: SessionDirective::PowerOff
        },
        "the curtain must not swallow the shutdown chord"
    );
    assert!(consumed, "and the session behind it must not see the key");
    assert!(
        owned_generation_state(&state).locked(),
        "a chord that unlocked what it was pressed through would be a way in"
    );
    assert_eq!(lock_of(&state).typed, 4);

    let (state, action, consumed) = press_key(state, MOD_NONE, ESCAPE_EVDEV_CODE);
    assert_eq!(
        action,
        DesktopAction::CancelSessionAuthentication { attempt: 0 },
        "Escape cancels the transaction"
    );
    assert!(consumed);
    assert!(owned_generation_state(&state).locked());
    assert_eq!(lock_of(&state).typed, 0, "and empties the field");
}

#[test]
fn the_field_takes_characters_and_shows_one_dot_for_each() {
    let state = type_passphrase(locked_state(), "seed");
    assert_eq!(lock_of(&state).typed, 4);
    assert_eq!(lock_dots(&state), 4);

    let (state, _, consumed) = press_key(state, MOD_NONE, BACKSPACE_EVDEV_CODE);
    assert!(consumed);
    assert_eq!(lock_of(&state).typed, 3);
    assert_eq!(lock_dots(&state), 3);
    let (state, _, _) = press_key(state, MOD_NONE, ESCAPE_EVDEV_CODE);
    assert_eq!(lock_of(&state).typed, 0);
    assert_eq!(lock_dots(&state), 0);

    let state = type_passphrase(state, "seed");
    let (state, _, _) = key_event(state, key_press(48).mods(MOD_CTRL).with_text('b'));
    assert_eq!(lock_of(&state).typed, 4, "a held Ctrl types nothing");

    let (state, _, _) = key_event(
        state,
        key_press(CLEAR_LINE_EVDEV_CODE)
            .mods(MOD_CTRL)
            .with_text('u'),
    );
    assert_eq!(lock_of(&state).typed, 0);
}

#[test]
fn typing_at_the_locked_screen_opens_the_conversation_and_keeps_every_character() {
    let state = locked_state();
    assert_eq!(
        answer_line(&state),
        "Type your password and press Enter",
        "and the screen says so rather than naming a key to press first"
    );
    let (mut state, action, consumed) = type_character(state, 's');
    assert!(consumed);
    assert_eq!(
        action,
        DesktopAction::AuthenticateSession {
            attempt: 0,
            credential: SessionCredential::Password,
        },
        "the first character opens the transaction it is the answer to"
    );
    assert_eq!(lock_of(&state).typed, 1, "and stays in the field");
    for character in "eed".chars() {
        let (typed, action, _) = type_character(state, character);
        assert_eq!(
            action,
            DesktopAction::None,
            "and opens nothing further while it runs"
        );
        state = typed;
    }
    assert_eq!(lock_of(&state).typed, 4);

    // When the delayed PAM password prompt arrives, it must adopt the pre-typed buffer rather than
    // clearing the field mid-typing.
    receive_lock_prompt(&mut state, 0, password_prompt());
    assert_eq!(lock_secret_length(), 4);
    let (state, _) = wake_with_action(state, 0);
    assert_eq!(lock_dots(&state), 4);
    let (_, action, _) = press_key(state, MOD_NONE, RETURN_EVDEV_CODE);
    assert_eq!(
        action,
        respond_session(0, 1, "seed"),
        "and Enter submits exactly what was typed"
    );
}

#[test]
fn live_window_and_output_changes_preserve_the_lock_conversation_and_typed_answer() {
    let mut state = locked_state();
    let scope = lock_authentication_observation(&state).scope;
    for (index, character) in "seed".chars().enumerate() {
        (state, ..) = type_character(state, character);
        if index == 1 {
            receive_lock_prompt(&mut state, 0, password_prompt());
        }
        // The same worker sees changing canonical resources while typing,
        // both before PAM asks and while its question is standing.
        state.windows[0].mapped = index % 2 == 0;
        state.outputs[0].width += 1;
        let (updated, action) = send_answered_event(state, DesktopEvent::StateChanged);
        state = updated;
        assert_eq!(action, DesktopAction::None);
        assert_eq!(lock_authentication_observation(&state).scope, scope);
        assert_eq!(lock_of(&state).checking, Some(0));
        assert_eq!(lock_dots(&state), index + 1);
        assert_eq!(state.focused_window, None);
        assert_eq!(state.appearance.scene_plane, ScenePlane::Exclusive);
    }
    let (_, action, _) = press_key(state, MOD_NONE, RETURN_EVDEV_CODE);
    assert_eq!(action, respond_session(0, 1, "seed"));
}

/// Guards against fast typists beating the first PAM prompt with Enter: the Enter must be held and
/// submitted as soon as the question arrives, rather than falling through and appearing ignored.
#[test]
fn an_enter_that_beats_the_first_question_submits_as_soon_as_it_arrives() {
    let mut state = locked_state();
    for character in "seed".chars() {
        let (typed, ..) = type_character(state, character);
        state = typed;
    }
    let (mut state, action, consumed) = press_key(state, MOD_NONE, RETURN_EVDEV_CODE);
    assert!(consumed);
    assert_eq!(
        action,
        DesktopAction::None,
        "there is nothing to submit yet"
    );
    assert_eq!(
        lock_of(&state).typed,
        4,
        "and the field is still holding it"
    );
    let action = receive_lock_prompt(&mut state, 0, password_prompt());
    assert_eq!(
        action,
        respond_session(0, 1, "seed"),
        "the question spends the Enter that was waiting for it"
    );
    assert_eq!(
        lock_secret_length(),
        0,
        "and the field is emptied by the offer"
    );
    assert_eq!(lock_of(&state).checking, Some(0));
}

/// Security invariant: pre-typed input is never given to an echo-on prompt (which would expose the
/// secret on the curtain) or to a second prompt (which expects a different answer).
#[test]
fn only_the_first_masked_question_inherits_what_was_typed_ahead_of_it() {
    let state = locked_state();
    let (mut state, ..) = type_character(state, 'a');
    // A message that asks nothing is news, not a question: it leaves the
    // typing where it is and is read under the field.
    let action = receive_lock_prompt(
        &mut state,
        0,
        instruction(1, "Touch the test device", SessionPromptStyle::Information),
    );
    assert_eq!(action, respond_session(0, 1, ""));
    assert_eq!(lock_secret_length(), 1, "an instruction erases nothing");
    receive_lock_prompt(
        &mut state,
        0,
        instruction(2, "Password:", SessionPromptStyle::Masked),
    );
    assert_eq!(
        lock_secret_length(),
        1,
        "and the question after it still finds it"
    );
    receive_lock_prompt(
        &mut state,
        0,
        instruction(3, "Second factor:", SessionPromptStyle::Masked),
    );
    assert_eq!(lock_secret_length(), 0);

    let state = locked_state();
    let (mut state, ..) = type_character(state, 'a');
    receive_lock_prompt(
        &mut state,
        0,
        instruction(1, "Which reader?", SessionPromptStyle::Visible),
    );
    assert_eq!(
        lock_secret_length(),
        0,
        "a question with echo on never inherits a secret"
    );
}

/// The caret is what says the field is taking characters, so it stands at a
/// screen nobody has typed at yet — and goes only while an answer already
/// given is out with the helper, where a keystroke would reach nothing.
#[test]
fn the_caret_stands_wherever_the_next_character_would_land() {
    let state = locked_state();
    assert_eq!(
        lock_carets(&state),
        1,
        "a locked screen may simply be typed at"
    );
    let state = type_passphrase(state, "seed");
    assert_eq!(lock_carets(&state), 1);
    let (state, ..) = press_key(state, MOD_NONE, RETURN_EVDEV_CODE);
    assert_eq!(
        lock_carets(&state),
        0,
        "an answer that is out with the helper is taking nothing"
    );
    let (state, action, _) = type_character(state, 'x');
    assert_eq!(
        action,
        DesktopAction::None,
        "and swallows what is typed at it"
    );
    assert_eq!(lock_of(&state).typed, 0);
    let state = answer_attempt(
        state,
        0,
        AuthenticationOutcome::Rejected {
            retry_after_micros: 0,
        },
    );
    assert_eq!(lock_carets(&state), 1, "a refusal gives the field back");
}

/// What the module says is drawn; what it calls the box above is not. A
/// password question is the field under the account's name, and writing
/// "Password:" under it would be a word on the curtain restating the box.
#[test]
fn the_field_s_own_label_is_never_written_out_beneath_it() {
    for label in [
        "Password:",
        "Password: ",
        "UNIX password:",
        "Enter your passphrase:",
    ] {
        assert_eq!(
            asking(label, SessionPromptStyle::Masked),
            Vec::<String>::new(),
            "{label:?} says nothing the field does not"
        );
    }
    // Everything a person could not have known without being told is kept.
    for text in ["Enter the PIN for your token:", "Which reader?"] {
        assert_eq!(
            asking(text, SessionPromptStyle::Masked),
            vec![text.to_owned()]
        );
    }
    assert_eq!(
        asking("Password:", SessionPromptStyle::Visible),
        vec!["Password:".to_owned()],
        "a question with echo on is answered with something to be looked up, \
         and only its own words say what"
    );
    let state = locked_state();
    let (mut state, ..) = type_character(state, 'a');
    receive_lock_prompt(&mut state, 0, password_prompt());
    receive_lock_prompt(
        &mut state,
        0,
        instruction(2, "Touch the test device", SessionPromptStyle::Information),
    );
    assert_eq!(
        lock_message_lines(lock_field_width()),
        vec!["Touch the test device".to_owned()],
        "an instruction stands on its own, with no label above it"
    );
}

fn asking(text: &str, style: SessionPromptStyle) -> Vec<String> {
    let state = locked_state();
    let (mut state, ..) = type_character(state, 'a');
    receive_lock_prompt(&mut state, 0, instruction(1, text, style));
    lock_message_lines(lock_field_width())
}

#[test]
fn the_pager_is_named_only_once_there_is_more_than_a_page() {
    let state = locked_state();
    let (mut state, ..) = type_character(state, 'a');
    receive_lock_prompt(&mut state, 0, password_prompt());
    assert_eq!(answer_line(&state), "Enter submits · Esc cancels");
    let width = lock_layout(state.outputs[0]).unwrap().messages.width;
    let mut serial = 1;
    while lock_message_lines(width).len() <= LOCK_MESSAGE_ROWS as usize {
        serial += 1;
        assert!(
            serial < 16,
            "the block must fill in a bounded number of messages"
        );
        receive_lock_prompt(
            &mut state,
            0,
            instruction(
                serial,
                &format!("Instruction {serial}"),
                SessionPromptStyle::Information,
            ),
        );
    }
    // Every one of those said something and asked nothing, so the module is
    // still working and the screen is still waiting on it.
    assert_eq!(
        answer_line(&state),
        "Waiting… Esc cancels · PgUp/PgDn reads more"
    );
    receive_lock_prompt(
        &mut state,
        0,
        instruction(serial + 1, "Second factor:", SessionPromptStyle::Masked),
    );
    assert_eq!(
        answer_line(&state),
        "Enter submits · Esc cancels · PgUp/PgDn reads more"
    );
}

#[test]
fn ctrl_a_selects_the_passphrase_for_deletion_or_replacement() {
    let state = type_passphrase(locked_state(), "wrong");
    let (state, action, consumed) = key_event(
        state,
        key_press(SELECT_ALL_EVDEV_CODE)
            .mods(MOD_CTRL)
            .with_text('a'),
    );
    assert_eq!(action, DesktopAction::None);
    assert!(consumed);
    assert_eq!(
        lock_of(&state).typed,
        5,
        "selecting does not erase the value"
    );
    assert_eq!(lock_dots(&state), 5);
    assert_eq!(lock_selection_marks(&state), 1, "the selection is visible");

    let (state, _, _) = press_key(state, MOD_NONE, BACKSPACE_EVDEV_CODE);
    assert_eq!(lock_of(&state).typed, 0);
    assert_eq!(lock_dots(&state), 0);
    assert_eq!(lock_selection_marks(&state), 0);

    let state = type_passphrase(state, "right");
    let (_, action, _) = press_key(state, MOD_NONE, RETURN_EVDEV_CODE);
    assert_eq!(
        action,
        respond_session(0, 1, "right"),
        "only the newly typed passphrase is offered"
    );

    let state = type_passphrase(locked_state(), "mistake");
    let (state, _, _) = press_key(state, MOD_CTRL, SELECT_ALL_EVDEV_CODE);
    let (state, _, _) = type_character(state, 'n');
    assert_eq!(lock_of(&state).typed, 1, "typing replaces the selection");
    assert_eq!(lock_dots(&state), 1);
    assert_eq!(lock_selection_marks(&state), 0);
    let (_, action, _) = press_key(state, MOD_NONE, RETURN_EVDEV_CODE);
    assert_eq!(action, respond_session(0, 1, "n"));
}

#[test]
fn the_passphrase_leaves_the_desktop_once_and_only_as_the_attempt() {
    let state = type_passphrase(locked_state(), "seed desk");
    // Nothing about what was typed is in the state the broker holds, in
    // the scene it draws, or in the desktop it keeps across a reload.
    let encoded = serde_json::to_string(&state).expect("a desktop state serializes");
    assert!(
        !encoded.contains("seed desk"),
        "the state a lock screen answers with must not carry the passphrase"
    );
    let (state, action, consumed) = press_key(state, MOD_NONE, RETURN_EVDEV_CODE);
    assert!(consumed);
    assert_eq!(action, respond_session(0, 1, "seed desk"));
    let lock = lock_of(&state);
    assert_eq!(lock.checking, Some(0));
    assert_eq!(lock.typed, 0, "the offer empties the field");
    assert_eq!(lock_secret_length(), 0, "and this process holds nothing");

    // A second Enter while the first answer is out offers nothing: the
    // broker would refuse it, and the screen would replace the line the
    // person is reading with one about a check that never ran.
    let (state, action, _) = press_key(state, MOD_NONE, RETURN_EVDEV_CODE);
    assert_eq!(action, DesktopAction::None);
    assert_eq!(lock_of(&state).checking, Some(0));
}

#[test]
fn an_accepted_passphrase_lifts_the_screen_and_gives_the_keyboard_back() {
    let state = type_passphrase(locked_state(), "seed");
    let (state, _, _) = press_key(state, MOD_NONE, RETURN_EVDEV_CODE);
    let state = answer_attempt(state, 0, AuthenticationOutcome::Accepted);
    assert!(!owned_generation_state(&state).locked());
    assert_eq!(
        state.focused_window,
        Some(1),
        "the window that held the keyboard when the screen went up gets it back"
    );
    assert!(
        state.scene.iter().any(|element| element.rgba == bar_rgba()),
        "and the desktop comes back with it"
    );
}

#[test]
fn unlocking_after_that_window_closed_types_into_the_front_one_instead() {
    // Locking retires pending file dialogs and closes their windows, so the previously focused
    // window closing while locked is common; unlocking must fall back to the frontmost window
    // instead of leaving focus empty.
    let mut state = type_passphrase(locked_state(), "seed");
    assert_eq!(
        generation_state(&state)
            .lock
            .and_then(|lock| lock.restore_focus),
        Some(1),
        "the fixture must remember the window this test then closes"
    );
    state.windows.retain(|window| window.id != 1);
    let (state, _, _) = press_key(state, MOD_NONE, RETURN_EVDEV_CODE);
    let state = answer_attempt(state, 0, AuthenticationOutcome::Accepted);
    assert!(!generation_state(&state).locked());
    assert_eq!(
        state.focused_window,
        Some(2),
        "the keyboard falls back to the front-most window rather than to nothing"
    );
}

#[test]
fn a_refused_passphrase_says_so_and_sits_out_the_wait_the_broker_stated() {
    let state = type_passphrase(locked_state(), "wrong");
    let (state, _, _) = press_key(state, MOD_NONE, RETURN_EVDEV_CODE);
    assert_eq!(
        answer_line(&state),
        "Waiting… Esc cancels",
        "a passphrase that is out says so"
    );
    let state = answer_attempt(
        state,
        0,
        AuthenticationOutcome::Rejected {
            retry_after_micros: 2_000_000,
        },
    );
    let lock = lock_of(&state);
    assert!(owned_generation_state(&state).locked(), "and stays locked");
    assert_eq!(lock.checking, None);
    assert_eq!(lock.answer, Some(LockAnswer::Refused));
    assert_eq!(
        answer_line(&state),
        "Authentication failed. Try again in 2s."
    );
    assert_eq!(
        state.wake_after_micros,
        Some(LOCK_COUNTDOWN_MICROS),
        "a wait that counts itself down has to ask to be asked again"
    );

    // During the post-failure cooldown, the field still buffers typed characters for fast re-entry,
    // but opens no broker transaction until the wait expires (the broker would reject it).
    let mut state = state;
    for character in "right".chars() {
        let (typed, action, _) = type_character(state, character);
        assert_eq!(action, DesktopAction::None, "the wait opens no transaction");
        state = typed;
    }
    assert_eq!(lock_of(&state).typed, 5, "and holds what was typed into it");
    let (state, action, _) = press_key(state, MOD_NONE, RETURN_EVDEV_CODE);
    assert_eq!(action, DesktopAction::None);
    assert_eq!(
        lock_of(&state).typed,
        5,
        "which an early Enter cannot submit"
    );

    let (state, action) = wake_with_action(state, 1_000_000);
    assert_eq!(action, DesktopAction::None);
    assert_eq!(
        answer_line(&state),
        "Authentication failed. Try again in 1s."
    );
    // The wait running out asks the question the waiting characters are the
    // answer to, so the next Enter submits instead of opening what should be
    // open already.
    let (state, action) = wake_with_action(state, 1_000_000);
    assert_eq!(lock_of(&state).cooldown_micros, 0);
    assert_eq!(
        action,
        DesktopAction::AuthenticateSession {
            attempt: 1,
            credential: SessionCredential::Password,
        },
        "a field somebody filled during the wait is offered when it ends"
    );
    assert_eq!(lock_of(&state).checking, Some(1));
    assert_eq!(lock_of(&state).typed, 5, "still holding every character");
    assert_eq!(state.wake_after_micros, None, "and stops costing anything");
    let mut state = state;
    receive_lock_prompt(&mut state, 1, password_prompt());
    let (_, action, _) = press_key(state, MOD_NONE, RETURN_EVDEV_CODE);
    assert_eq!(action, respond_session(1, 1, "right"));
}

#[test]
fn a_wait_nobody_typed_through_ends_without_asking_pam_anything() {
    let state = type_passphrase(locked_state(), "wrong");
    let (state, _, _) = press_key(state, MOD_NONE, RETURN_EVDEV_CODE);
    let state = answer_attempt(
        state,
        0,
        AuthenticationOutcome::Rejected {
            retry_after_micros: 1_000_000,
        },
    );
    let (state, action) = wake_with_action(state, 1_000_000);
    assert_eq!(action, DesktopAction::None, "an empty field asks nothing");
    assert_eq!(lock_of(&state).checking, None);
    let (state, action, _) = type_character(state, 'r');
    assert_eq!(
        action,
        DesktopAction::AuthenticateSession {
            attempt: 1,
            credential: SessionCredential::Password,
        }
    );
    assert_eq!(lock_of(&state).typed, 1);
}

/// The desktop's cooldown is an estimate (wake elapsed time can predate the refusal), so the broker
/// may defer an early attempt as too soon. The field must retain all typed characters for the real
/// attempt; losing them sent a truncated password and triggered another lockout.
#[test]
fn an_attempt_the_broker_defers_keeps_every_character_typed_into_the_field() {
    let state = type_passphrase(locked_state(), "wrong");
    let (state, _, _) = press_key(state, MOD_NONE, RETURN_EVDEV_CODE);
    let state = answer_attempt(
        state,
        0,
        AuthenticationOutcome::Rejected {
            retry_after_micros: 1_000_000,
        },
    );
    let (state, action) = wake_with_action(state, 40_000_000);
    assert_eq!(action, DesktopAction::None, "an empty field asks nothing");
    assert_eq!(lock_of(&state).cooldown_micros, 0);

    let (state, action, _) = type_character(state, 'r');
    assert_eq!(
        action,
        DesktopAction::AuthenticateSession {
            attempt: 1,
            credential: SessionCredential::Password,
        }
    );
    let (state, action, _) = type_character(state, 'i');
    assert_eq!(action, DesktopAction::None);
    let state = answer_attempt(
        state,
        1,
        AuthenticationOutcome::Deferred {
            retry_after_micros: 600_000,
        },
    );
    let lock = lock_of(&state);
    assert_eq!(lock.checking, None);
    assert_eq!(lock.answer, Some(LockAnswer::TooSoon));
    assert_eq!(answer_line(&state), "Wait 1s before trying again.");
    assert_eq!(
        lock_secret_length(),
        2,
        "nothing was submitted, so nothing left"
    );
    assert_eq!(lock.typed, 2);
    assert_eq!(lock_dots(&state), 2, "and the field still shows it");

    let mut state = state;
    for character in "ght".chars() {
        let (typed, action, _) = type_character(state, character);
        assert_eq!(action, DesktopAction::None, "the wait opens no transaction");
        state = typed;
    }
    assert_eq!(lock_of(&state).typed, 5);
    let (state, action) = wake_with_action(state, 600_000);
    assert_eq!(
        action,
        DesktopAction::AuthenticateSession {
            attempt: 2,
            credential: SessionCredential::Password,
        },
        "the stated wait running out opens the attempt the field is waiting for"
    );
    let mut state = state;
    receive_lock_prompt(&mut state, 2, password_prompt());
    let (_, action, _) = press_key(state, MOD_NONE, RETURN_EVDEV_CODE);
    assert_eq!(
        action,
        respond_session(2, 1, "right"),
        "the whole password goes out as one answer"
    );
}

#[test]
fn a_passphrase_typed_at_the_lock_screen_lies_in_memory_no_core_dump_contains() {
    let state = type_passphrase(locked_state(), "kept-out-of-cores");
    assert_eq!(lock_secret_length(), "kept-out-of-cores".len());
    LOCK_SECRET.with(|secret| {
        let secret = secret.borrow();
        assert_eq!(secret.text(), "kept-out-of-cores");
        assert!(
            seeddesk_session_policy::secret_text::excluded_from_core_dumps(secret.text().as_ptr())
        );
    });
    drop(state);
    clear_lock_secret();
}

#[track_caller]
fn assert_submitted_in_a_no_dump_page(action: &DesktopAction, typed: &str) {
    let DesktopAction::RespondSession { response, .. } = action else {
        panic!("Enter must submit the field, not {action:?}");
    };
    assert_eq!(response.as_str(), typed);
    assert!(seeddesk_core::authentication::excluded_from_core_dumps(
        response.as_str().as_ptr()
    ));
    assert_eq!(lock_secret_length(), 0, "the field keeps no copy");
}

#[test]
fn a_submitted_passphrase_travels_in_memory_no_core_dump_contains() {
    let state = type_passphrase(locked_state(), "kept-out-of-cores");
    let (state, action, _) = press_key(state, MOD_NONE, RETURN_EVDEV_CODE);
    assert_submitted_in_a_no_dump_page(&action, "kept-out-of-cores");
    drop(state);
    clear_lock_secret();
}

#[test]
fn a_passphrase_submitted_ahead_of_its_question_travels_in_memory_no_core_dump_contains() {
    let mut state = locked_state();
    for character in "kept-out-of-cores".chars() {
        (state, ..) = type_character(state, character);
    }
    let (mut state, action, _) = press_key(state, MOD_NONE, RETURN_EVDEV_CODE);
    assert_eq!(
        action,
        DesktopAction::None,
        "there is nothing to submit yet"
    );
    let action = receive_lock_prompt(&mut state, 0, password_prompt());
    assert_submitted_in_a_no_dump_page(&action, "kept-out-of-cores");
    drop(state);
    clear_lock_secret();
}

/// When not even one page can be mapped for the answer, the attempt ends as
/// a cancellation rather than sending the answer from ordinary memory.
#[test]
fn an_answer_with_no_page_of_its_own_cancels_the_attempt() {
    let mut state = type_passphrase(locked_state(), "half-typed");
    assert_eq!(lock_of(&state).checking, Some(0));
    let action = answer_unavailable(
        &mut state,
        &std::io::Error::from(std::io::ErrorKind::OutOfMemory),
    );
    assert_eq!(
        action,
        DesktopAction::CancelSessionAuthentication { attempt: 0 }
    );
    assert_eq!(
        answer_line(&state),
        "Cancelled. Type your password to begin again."
    );
    assert_eq!(lock_secret_length(), 0);
    assert!(owned_generation_state(&state).locked());
}

#[test]
fn beginning_an_unlock_leaves_this_generation_s_own_services_startable() {
    // Must not set non-dumpable: D-Bus services launch via /proc/<pid>/exe, which fails if
    // non-dumpable; protect with RLIMIT_CORE.
    let mut state = locked_state();
    let action = offer_lock_passphrase(&mut state);
    assert_eq!(
        action,
        DesktopAction::AuthenticateSession {
            attempt: 0,
            credential: SessionCredential::Password,
        }
    );
    assert_eq!(seeddesk_core::authentication::core_dump_limit(), (0, 0));
    assert!(
        seeddesk_core::authentication::process_is_dumpable(),
        "a generation that gave up its own /proc entry gave up its own services"
    );
    std::fs::read_link(format!("/proc/{}/exe", std::process::id()))
        .expect("the path this generation publishes its services as");
}

#[test]
fn escape_abandons_a_conversation_and_leaves_a_refusal_that_is_still_useful() {
    // After a refusal no conversation is running, so Escape clears the field while preserving the
    // refusal/cooldown message instead of overwriting it.
    let state = type_passphrase(locked_state(), "wrong");
    let (state, _, _) = press_key(state, MOD_NONE, RETURN_EVDEV_CODE);
    let state = answer_attempt(
        state,
        0,
        AuthenticationOutcome::Rejected {
            retry_after_micros: 2_000_000,
        },
    );
    let refused = answer_line(&state);
    assert_eq!(refused, "Authentication failed. Try again in 2s.");
    let (state, action, consumed) = press_key(state, MOD_NONE, ESCAPE_EVDEV_CODE);
    assert!(consumed, "the screen still owns the key");
    assert_eq!(
        action,
        DesktopAction::None,
        "there was no conversation left to tell the broker about"
    );
    assert_eq!(answer_line(&state), refused);
    assert_eq!(lock_of(&state).cooldown_micros, 2_000_000);

    let state = type_passphrase(locked_state(), "half-typed");
    let (state, action, _) = press_key(state, MOD_NONE, ESCAPE_EVDEV_CODE);
    assert_eq!(
        action,
        DesktopAction::CancelSessionAuthentication { attempt: 0 }
    );
    assert_eq!(
        answer_line(&state),
        "Cancelled. Type your password to begin again."
    );
    assert_eq!(lock_secret_length(), 0);
    assert!(owned_generation_state(&state).locked());
}

#[test]
fn an_unavailable_service_is_told_apart_from_a_refused_response() {
    for (fault, expected) in [
        (
            CredentialFault::Unreadable,
            "Unlocking unavailable. Check the PAM setup; Ctrl+Alt+F1 reaches a console.",
        ),
        (
            CredentialFault::SecretTooLong,
            "That is longer than a password can be.",
        ),
        (
            CredentialFault::HelperFailed,
            "Unlocking could not start or finish. Try again; Ctrl+Alt+F1 reaches a console.",
        ),
    ] {
        let state = type_passphrase(locked_state(), "seed");
        let (state, _, _) = press_key(state, MOD_NONE, RETURN_EVDEV_CODE);
        let state = answer_attempt(state, 0, AuthenticationOutcome::Faulted { fault });
        assert!(owned_generation_state(&state).locked());
        assert_eq!(answer_line(&state), expected);
        assert_eq!(
            lock_of(&state).cooldown_micros,
            0,
            "a check that never ran imposes no wait of its own"
        );
    }
}

#[test]
fn an_answer_to_an_attempt_the_screen_has_forgotten_changes_nothing() {
    let state = type_passphrase(locked_state(), "seed");
    let (state, _, _) = press_key(state, MOD_NONE, RETURN_EVDEV_CODE);
    let state = answer_attempt(state, 7, AuthenticationOutcome::Accepted);
    assert!(
        owned_generation_state(&state).locked(),
        "an answer naming another attempt cannot unlock this one"
    );
    assert_eq!(lock_of(&state).checking, Some(0), "and is simply dropped");
}

#[test]
fn a_reload_comes_back_to_an_empty_field() {
    // Process-local passphrase bytes and pending auth checks belong to the old generation, so after
    // a reload the new generation must clear both typed dots and in-flight check state.
    let state = type_passphrase(locked_state(), "seed");
    let (mut state, _, _) = press_key(state, MOD_NONE, RETURN_EVDEV_CODE);
    update_generation_state(&mut state, |generation| {
        if let Some(lock) = generation.lock.as_mut() {
            lock.typed = 4;
        }
    });
    clear_lock_secret();
    let state = restore_state(state);
    let lock = lock_of(&state);
    assert!(owned_generation_state(&state).locked(), "and stays locked");
    assert_eq!(lock.typed, 0);
    assert_eq!(lock.checking, None);
    assert_eq!(lock_dots(&state), 0);
}

#[test]
fn the_field_stops_at_the_longest_passphrase_the_broker_will_check() {
    let state = locked_state();
    let long = "x".repeat(MAX_SESSION_SECRET_BYTES + 8);
    let state = type_passphrase(state, &long);
    assert_eq!(lock_of(&state).typed, MAX_SESSION_SECRET_BYTES);
    let (state, action, _) = press_key(state, MOD_NONE, RETURN_EVDEV_CODE);
    let DesktopAction::RespondSession {
        response: secret, ..
    } = action
    else {
        panic!("the field must offer what it took");
    };
    assert_eq!(secret.as_str().len(), MAX_SESSION_SECRET_BYTES);
    // The row of dots is bounded by the field rather than by the
    // passphrase: it stops growing instead of running out of the box.
    assert!(lock_dots(&state) < MAX_SESSION_SECRET_BYTES);
}

#[test]
fn migration_closes_a_menu_whose_output_disappeared() {
    let state = open_menu(click_focus_state());
    let mut state = state;
    state.outputs.clear();
    rehome_displays(&mut state);
    let migrated = migrate_state(state);
    assert_eq!(owned_generation_state(&migrated).menu_output, None);
    assert!(migrated.scene.is_empty());
}

#[test]
fn a_locked_desktop_ignores_window_move_requests() {
    let state = open_menu(click_focus_state());
    let position = menu_footer_center("Lock");
    let (state, _) = press_at(state, position.x, position.y);
    let state = drag_event(state, window_move_request(2));
    assert_eq!(drag_state(&state), None);
}

/// The compositor scene has no clipping, so any menu element extending past its panel would draw
/// over the desktop.
#[test]
fn every_part_of_the_menu_stands_inside_its_own_panel() {
    let panel = menu_panel_rect(shell(output()));
    let layout = menu_layout(shell(output())).expect("the menu must lay out on this screen");
    let mut boxes = vec![layout.search, layout.list];
    boxes.extend(layout.rail);
    boxes.extend(layout.footer);
    boxes.extend(layout.rows.iter().map(|row| row.rectangle));
    boxes.extend(layout.rail_rows.iter().map(|(rectangle, _)| *rectangle));
    boxes.extend(
        layout
            .footer_buttons
            .iter()
            .map(|(rectangle, _)| *rectangle),
    );
    boxes.extend(
        layout
            .scrollbar
            .into_iter()
            .flat_map(|(track, thumb)| [track, thumb]),
    );
    for rectangle in boxes {
        assert!(
            rectangle_fits(rectangle, panel),
            "{rectangle:?} reaches outside the menu panel {panel:?}"
        );
    }
    for row in &layout.rows {
        assert!(
            rectangle_fits(row.rectangle, layout.list),
            "a listed row must stand inside the viewport it scrolls in"
        );
    }
}

/// Every word the menu writes itself has to exist in the required face.
/// The names of installed programs are the system's own content and may be
/// anything; what this generation spells is its own.
#[test]
fn every_label_the_menu_writes_itself_is_renderable() {
    let mut labels = vec!["Search programs", "No program answers that"];
    labels.extend(SESSION_BUTTONS.iter().map(|button| button.label));
    labels.extend(
        own_menu_applications().flat_map(|(application, detail)| [application.label, detail]),
    );
    labels.extend(
        [
            MenuFilter::All,
            MenuFilter::Own,
            MenuFilter::Catalog,
            MenuFilter::Other,
        ]
        .into_iter()
        .chain((0..MENU_CATEGORIES.len()).map(MenuFilter::Category))
        .map(menu_filter_label),
    );
    for label in labels {
        assert!(
            label
                .chars()
                .all(|character| shell_font().lookup_glyph_index(character) != 0),
            "label {label:?} needs real glyphs in the required face"
        );
    }
}

#[test]
fn every_session_button_holds_the_whole_of_its_own_word() {
    let layout = menu_layout(shell(output())).expect("the menu must lay out on this screen");
    assert_eq!(
        layout.footer_buttons.len(),
        SESSION_BUTTONS.len(),
        "this screen is wide enough for every session button"
    );
    for (rectangle, index) in &layout.footer_buttons {
        let button = &SESSION_BUTTONS[*index];
        let marked = button
            .icon
            .map_or(0, |_| START_FOOTER_ICON_SIZE + start_footer_icon_gap());
        assert_eq!(
            rectangle.width,
            text_width(body_font(), button.label) + start_footer_button_padding() * 2 + marked,
            "the {:?} button is sized from its own label",
            button.label
        );
    }
    // Right to left, in the order they are declared, and never overlapping.
    let mut placed = layout.footer_buttons.clone();
    placed.sort_by_key(|(rectangle, _)| rectangle.x);
    assert_eq!(
        placed.iter().map(|(_, index)| *index).collect::<Vec<_>>(),
        (0..SESSION_BUTTONS.len()).collect::<Vec<_>>()
    );
    for pair in placed.windows(2) {
        assert!(
            pair[0].0.right() <= pair[1].0.x,
            "session buttons must not overlap: {:?}",
            pair
        );
    }
}

#[test]
fn the_power_icon_reads_as_a_power_button() {
    for scale_percent in scale_steps() {
        let runs = menu_icon_runs(MenuIcon::Power, scale_percent);
        let scale = scale_percent as f32 / 100.0;
        // Device pixel `n` covers logical span `[(n - 0.5) / scale, (n + 0.5) / scale)`, so a
        // logical offset from the hotspot maps to `(logical * scale).round()`.
        let device = |logical: f32| (logical * scale).round() as i32;
        let half = device(MENU_ICON_HALF_EXTENT as f32);
        let coverage = |dx: i32, dy: i32| {
            runs.iter()
                .find(|run| {
                    (run.y..run.y + run.height).contains(&dy)
                        && (run.x..run.x + run.width).contains(&dx)
                })
                .map_or(0, |run| run.sample)
        };
        // How much ink one row carries: coverage times width, so a row
        // compares by how much of the symbol it holds rather than by how
        // many pixels the sampling happened to touch at its edges.
        let row_ink = |dy: i32| -> u32 {
            runs.iter()
                .filter(|run| (run.y..run.y + run.height).contains(&dy))
                .map(|run| u32::from(run.sample) * run.width.unsigned_abs())
                .sum()
        };
        assert!(
            runs.iter().any(|run| run.sample < 255),
            "a round symbol must anti-alias its edge at scale {scale_percent}"
        );
        for dy in -half..=half {
            for dx in 0..=half {
                assert_eq!(
                    coverage(dx, dy),
                    coverage(-dx, dy),
                    "the power icon must stay mirror symmetric at ({dx}, {dy}), \
                     scale {scale_percent}"
                );
            }
        }
        assert!(
            coverage(0, -half) > 0 && coverage(0, device(-1.0)) > 0,
            "the stem must run from the icon's top row down toward the center"
        );
        assert_eq!(
            coverage(device(0.0), device(0.0)),
            0,
            "the ring must stay hollow at its center"
        );
        assert!(
            coverage(-half, device(0.0)) > 0 && coverage(half, device(0.0)) > 0,
            "the ring must reach both sides of the icon"
        );
        // The ring is cut where the stem rises through it, so five logical
        // pixels above the center the band carries two short arcs and the
        // stem, while five below it carries one unbroken arc.
        assert!(
            row_ink(device(-5.0)) < row_ink(device(5.0)),
            "the ring must open at the top and stay closed at the bottom: \
             {} vs {} at scale {scale_percent}",
            row_ink(device(-5.0)),
            row_ink(device(5.0))
        );
        assert!(
            coverage(device(0.0), device(-5.0)) > 0,
            "the stem must stand in that opening, scale {scale_percent}"
        );
        assert!(
            row_ink(-half) > 0,
            "the stem must reach the icon's top row, scale {scale_percent}"
        );
        let reach = ((MENU_ICON_HALF_EXTENT as f32 + 0.5) * scale).ceil() as i32;
        for run in runs.iter() {
            assert!(
                run.x >= -reach
                    && run.x + run.width <= reach + 1
                    && run.y >= -reach
                    && run.y + run.height <= reach + 1,
                "run {run:?} must stay inside the icon column at scale {scale_percent}"
            );
        }
    }
}

#[test]
fn only_the_shut_down_button_draws_an_icon_and_it_stays_decoration() {
    let state = open_menu(click_focus_state());
    let layout = menu_layout(shell(output())).expect("the menu must lay out on this screen");
    let marked = |label: &str| -> Rect {
        let (rectangle, index) = layout
            .footer_buttons
            .iter()
            .find(|(_, index)| SESSION_BUTTONS[*index].label == label)
            .unwrap_or_else(|| panic!("the footer must carry {label:?}"));
        assert_eq!(
            SESSION_BUTTONS[*index].icon,
            (label == "Shut down").then_some(MenuIcon::Power),
            "only ending the machine carries the power symbol"
        );
        rect(
            rectangle.x + start_footer_button_padding(),
            rectangle.y + (rectangle.height - START_FOOTER_ICON_SIZE) / 2,
            START_FOOTER_ICON_SIZE,
            START_FOOTER_ICON_SIZE,
        )
    };
    let column = marked("Shut down");
    let icon_runs = state
        .scene
        .iter()
        .filter(|element| element.rectangle.fits(column))
        .collect::<Vec<_>>();
    assert!(
        !icon_runs.is_empty(),
        "the Shut down button must draw its power icon"
    );
    assert!(
        icon_runs.iter().any(|element| element.rgba == text_rgba()),
        "a button icon reaches the label color where it is fully covered"
    );
    for element in &icon_runs {
        assert!(
            (1..=255).any(|coverage| premultiplied_rgba(text_rgba(), coverage) == element.rgba),
            "a button icon shares the label color, scaled by its coverage"
        );
        assert!(
            !element.pointer_opaque,
            "an icon run is decoration; the button behind it takes the click"
        );
    }
    // Only "Shut down" has an icon; other session buttons omit a reserved icon column so they stay
    // tightly sized to their label (cross-checked by
    // `every_session_button_holds_the_whole_of_its_own_word`).
    for button in SESSION_BUTTONS {
        assert_eq!(
            button.icon.is_some(),
            button.label == "Shut down",
            "only ending the machine is drawn with a symbol beside its word"
        );
    }
}

#[test]
fn every_shell_label_is_covered_by_the_required_face() {
    for label in [
        "Menu",
        "Displays",
        "Primary",
        "Type your password and press Enter",
        "Enter submits · Esc cancels",
        "Waiting… Esc cancels · PgUp/PgDn reads more",
        "Authentication failed. Try again in 8s.",
        "Wait 8s before trying again.",
        "Type your password to try again.",
        "Cancelled. Type your password to begin again.",
        "That is longer than a password can be.",
        "Unlocking unavailable. Check the PAM setup; Ctrl+Alt+F1 reaches a console.",
    ] {
        for character in label.chars() {
            assert!(
                shell_font().lookup_glyph_index(character) != 0,
                "label {label:?} needs a real glyph for {character:?}"
            );
        }
    }
}

/// Text is placed by the top of its line box, so a glyph rasterized for a
/// scaled display must still sit inside the room that box reserves — at
/// every render scale, since each one rasterizes the face afresh.
#[test]
fn rasterized_glyphs_stay_inside_their_declared_line_box() {
    for font in [body_font(), lock_clock_font()] {
        for scale_percent in scale_steps() {
            let grid = scaled_grid(scale_percent);
            let size = font.size * grid.scale();
            let room = grid.device_y(font.line_height) - grid.device_y(0);
            for character in "0123456789.: ABCDEFGHIJKLMNOPQRSTUVWXYZ                                  abcdefghijklmnopqrstuvwxyz"
                .chars()
            {
                let glyph = shell_glyph(font.face, size, character);
                assert!(
                    glyph.top >= 0 && glyph.top + glyph.height <= room,
                    "{character:?} at size {size} spans rows {}..{} of a {room}-row line box",
                    glyph.top,
                    glyph.top + glyph.height
                );
            }
        }
    }
}

/// Merging equal coverage downward is what keeps a text-heavy scene small,
/// and it must not change one blended pixel: the runs a label produces have
/// to tile exactly the pixels its glyph bitmaps cover, at every scale.
#[test]
fn merged_text_runs_keep_the_exact_per_pixel_coverage() {
    let text = "Menu 01:23";
    for scale_percent in scale_steps() {
        let grid = scaled_grid(scale_percent);
        let mut reference = HashMap::new();
        let mut row_run_count = 0usize;
        let line = shell_line(body_font(), text);
        for (left, top, glyph) in positioned_shell_glyphs(body_font(), &line, grid) {
            let origin_x = grid.device_x(40) + left;
            let origin_y = grid.device_y(40) + top;
            for row in 0..glyph.height {
                let mut previous = 0;
                for column in 0..glyph.width {
                    let coverage = glyph.coverage[(row * glyph.width + column) as usize];
                    row_run_count += usize::from(coverage != previous && previous != 0);
                    previous = coverage;
                    if coverage != 0 {
                        reference.insert((origin_x + column, origin_y + row), coverage);
                    }
                }
                row_run_count += usize::from(previous != 0);
            }
        }
        let mut elements = Vec::new();
        push_text(&mut elements, grid, body_font(), text, 40, 40, text_rgba());
        assert!(
            elements.len() < row_run_count,
            "vertical merging must produce fewer elements than one per row run"
        );
        let mut rendered = HashMap::new();
        for element in &elements {
            for (pixel, rgba) in element_device_pixels(grid, element) {
                assert!(
                    rendered.insert(pixel, rgba).is_none(),
                    "text runs must never overlap or translucent pixels blend twice"
                );
            }
        }
        let expected: HashMap<_, _> = reference
            .into_iter()
            .map(|(pixel, coverage)| (pixel, premultiplied_rgba(text_rgba(), coverage)))
            .collect();
        assert_eq!(
            rendered, expected,
            "merged runs must blend into exactly the unmerged pixels at scale {scale_percent}"
        );

        let raster = text_raster(body_font(), text, text_rgba(), grid)
            .expect("a visible label has a raster image");
        let raster_left = grid.device_x(40) + raster.left;
        let raster_top = grid.device_y(40) + raster.top;
        let stride = usize::try_from(raster.image.width).expect("raster width fits usize");
        let raster_pixels = raster
            .image
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .enumerate()
            .filter(|(_, pixel)| pixel[3] != 0)
            .map(|(index, pixel)| {
                let x = i32::try_from(index % stride).expect("raster x fits i32");
                let y = i32::try_from(index / stride).expect("raster y fits i32");
                ((raster_left + x, raster_top + y), *pixel)
            })
            .collect::<HashMap<_, [u8; 4]>>();
        assert_eq!(
            raster_pixels, expected,
            "the complete cached image must preserve every glyph pixel at scale {scale_percent}"
        );
    }
}

#[test]
fn complete_text_images_are_cached_by_pixels_and_render_scale() {
    verify_shell_font().expect("the required test font is available");
    TEXT_RASTERS.with(|cache| cache.borrow_mut().clear());
    let grid = OutputGrid {
        output: output(),
        scale_percent: 100,
    };
    let moved = OutputGrid {
        output: Rect { x: 800, ..output() },
        scale_percent: 100,
    };
    let first = text_raster(body_font(), "Menu", text_rgba(), grid).expect("Menu has pixels");
    let again = text_raster(body_font(), "Menu", text_rgba(), grid).expect("Menu has pixels");
    let elsewhere = text_raster(body_font(), "Menu", text_rgba(), moved).expect("Menu has pixels");

    assert!(Rc::ptr_eq(&first, &again));
    assert!(
        Rc::ptr_eq(&first, &elsewhere),
        "moving a label must reuse the same rasterization"
    );

    let scaled = text_raster(
        body_font(),
        "Menu",
        text_rgba(),
        OutputGrid {
            scale_percent: 200,
            ..grid
        },
    )
    .expect("scaled Menu has pixels");
    assert_ne!(first.image.id, scaled.image.id);
    assert!(scaled.image.width > first.image.width);
    assert!(scaled.image.height > first.image.height);
    assert!(scaled
        .image
        .pixels
        .as_chunks::<4>()
        .0
        .iter()
        .all(|pixel| pixel[..3].iter().all(|channel| *channel <= pixel[3])));
}

#[test]
fn each_menu_bar_label_is_one_raster_placement() {
    let mut state = click_focus_state();
    refresh_scene(&mut state);
    let button = menu_button_rect(shell(output()));
    let icon = seed_icon_rect(shell(output()));
    let labels = state
        .scene_rasters
        .iter()
        .filter(|raster| {
            raster.rectangle.fits(button)
                && raster.rectangle.x >= units(icon.right())
                && raster.image.pixels.as_chunks::<4>().0.iter().any(|pixel| {
                    (1..=255).any(|coverage| premultiplied_rgba(text_rgba(), coverage) == *pixel)
                })
        })
        .collect::<Vec<_>>();

    assert_eq!(
        labels.len(),
        1,
        "the Menu label must be one scene primitive"
    );
    assert!(labels[0].image.width > 1 && labels[0].image.height > 1);
    assert!(
        state.scene.iter().all(|element| {
            !element.rectangle.fits(button)
                || !(1..=255)
                    .any(|coverage| premultiplied_rgba(text_rgba(), coverage) == element.rgba)
        }),
        "the Menu label must not also be emitted as solid coverage rectangles"
    );
}

/// The device pixels one scene element covers on `grid`, which is how a
/// test reads back art the generation placed on the finer scene grid.
fn element_device_pixels(
    grid: OutputGrid,
    element: &SolidSceneElement,
) -> Vec<((i32, i32), [u8; 4])> {
    let origin_x = i64::from(grid.output.x) * i64::from(SCENE_UNITS_PER_PIXEL);
    let origin_y = i64::from(grid.output.y) * i64::from(SCENE_UNITS_PER_PIXEL);
    let device =
        |units: i64, origin: i64| scene_device_pixel(units - origin, grid.scale_percent) as i32;
    let left = device(i64::from(element.rectangle.x), origin_x);
    let right = device(element.rectangle.right(), origin_x);
    let top = device(i64::from(element.rectangle.y), origin_y);
    let bottom = device(element.rectangle.bottom(), origin_y);
    (left..right)
        .flat_map(|x| (top..bottom).map(move |y| ((x, y), element.rgba)))
        .collect()
}

/// The detail ladder can fall back from images to coverage runs mid-interaction when image budgets
/// fill; any rendering mismatch between the two modes would cause open labels to visibly shift or
/// change shade.
#[test]
fn a_label_draws_the_same_pixels_as_an_image_and_as_runs() {
    for scale_percent in [100, 175, 200] {
        let grid = scaled_grid(scale_percent);
        let (x, y) = (40, 40);
        let mut drawn = Vec::new();
        let mut placed = Vec::new();
        let mut alongside = Vec::new();
        push_label(
            &mut SceneLayers {
                solids: &mut drawn,
                rasters: &mut Vec::new(),
                images: false,
            },
            grid,
            body_font(),
            "Terminal",
            x,
            y,
            text_rgba(),
        );
        push_label(
            &mut SceneLayers {
                solids: &mut alongside,
                rasters: &mut placed,
                images: true,
            },
            grid,
            body_font(),
            "Terminal",
            x,
            y,
            text_rgba(),
        );
        assert!(
            alongside.is_empty(),
            "a label placed as an image lays down no rectangles beside it"
        );
        let [raster] = placed.as_slice() else {
            panic!("a label is one image");
        };
        assert!(
            !drawn.is_empty(),
            "the rung below images still draws the label out of runs"
        );

        let runs: HashMap<(i32, i32), [u8; 4]> = drawn
            .iter()
            .flat_map(|element| element_device_pixels(grid, element))
            .collect();
        let left = scene_device_pixel(i64::from(raster.rectangle.x), scale_percent) as i32;
        let top = scene_device_pixel(i64::from(raster.rectangle.y), scale_percent) as i32;
        let stride = usize::try_from(raster.image.width).expect("a raster width fits usize");
        for (index, pixel) in raster.image.pixels.as_chunks::<4>().0.iter().enumerate() {
            let column = left + i32::try_from(index % stride).expect("a column fits i32");
            let row = top + i32::try_from(index / stride).expect("a row fits i32");
            let expected = runs.get(&(column, row)).copied().unwrap_or([0; 4]);
            assert_eq!(
                *pixel, expected,
                "the image and the runs disagree at ({column}, {row}) at \
                 {scale_percent}%"
            );
        }
        let inside = |(column, row): (i32, i32)| {
            column >= left
                && row >= top
                && column - left
                    < i32::try_from(raster.image.width).expect("a raster width fits i32")
                && row - top < i32::try_from(raster.image.height).expect("a raster height fits i32")
        };
        assert!(
            runs.keys().copied().all(inside),
            "the runs draw a pixel the image never covers at {scale_percent}%"
        );
    }
}

#[test]
fn shell_text_blends_as_premultiplied_translucent_runs() {
    let state = open_menu(click_focus_state());
    assert!(
        state
            .scene
            .iter()
            .any(|element| element.rgba[3] != 0 && element.rgba[3] != 255),
        "anti-aliased label edges must produce translucent runs"
    );
    for element in &state.scene {
        assert!(
            element.rgba[..3]
                .iter()
                .all(|channel| *channel <= element.rgba[3]),
            "scene colors must stay premultiplied so the broker can blend them directly"
        );
    }
}

#[test]
fn the_lock_text_stands_only_on_the_pointer_output() {
    let mut state = open_menu(click_focus_state());
    state.outputs.push(rect(800, 0, 1024, 768));
    rehome_displays(&mut state);
    let position = menu_footer_center("Lock");
    let (state, _) = press_at(state, position.x, position.y);
    // The unlocking press left the pointer on the Lock row, inside the
    // first output, so that output carries the text.
    for element in &state.scene {
        if element.rgba == curtain_rgba() {
            continue;
        }
        assert!(
            element.rectangle.fits(state.outputs[0]),
            "lock text must stand only on the pointer's output"
        );
    }
    assert!(
        state
            .scene
            .iter()
            .any(|element| element.rgba != curtain_rgba()),
        "the pointer's output must carry the lock text"
    );
}

#[test]
fn a_see_through_night_curtain_is_drawn_opaque() {
    use seeddesk_ui::appearance::theme::daylight::{Phase, Step, Variant};
    let night_step = Step::at(23, 0);
    assert_eq!(night_step.from, Phase::Night);
    use seeddesk_ui::appearance::theme::{Color, Theme};
    let mut theme = Theme::original();
    theme.name = "see-through-night".to_owned();
    theme.keeps_own_accent = true;
    theme.daylight.night = Some(Variant {
        tint: None,
        palette: serde_json::from_value(serde_json::json!({
            "shell": { "curtain": "#35245840" }
        }))
        .expect("a palette a variant writes"),
    });
    let night = theme
        .at_daylight(night_step)
        .expect("the theme turns to night");
    assert_eq!(
        night.palette.shell.curtain,
        Color::rgba(0x35, 0x24, 0x58, 0x40),
        "the night curtain is see-through as written"
    );
    let _restore = AppearanceGuard::published(night, |_| {});

    let opaque = Color::rgb(0x35, 0x24, 0x58).premultiplied();
    assert_eq!(curtain_rgba(), opaque);
    let state = locked_state();
    let built_in = Theme::original().palette.shell.curtain.premultiplied();
    assert_ne!(built_in, opaque);
    for output in &state.outputs {
        assert!(
            state.scene.iter().any(|element| {
                element.rgba == built_in
                    && element.pointer_opaque
                    && element.rectangle == SceneRect::from_logical(*output)
            }),
            "the built-in curtain covers the whole output"
        );
    }
    let see_through = Color::rgba(0x35, 0x24, 0x58, 0x40).premultiplied();
    assert!(
        state
            .scene
            .iter()
            .all(|element| element.rgba != see_through),
        "no part of the curtain is drawn see-through"
    );
}

fn assert_lock_prompt_on(state: &mut DesktopState, output: usize) {
    refresh_scene(state);
    assert_eq!(lock_text_output(state), Some(output));
    let prompt: Vec<_> = state
        .scene
        .iter()
        .filter(|element| element.rgba != curtain_rgba())
        .collect();
    assert!(
        !prompt.is_empty(),
        "a fitting display carries the lock prompt"
    );
    assert!(prompt
        .iter()
        .all(|element| element.rectangle.fits(state.outputs[output])));
}

#[test]
fn the_lock_prompt_falls_back_from_a_short_pointer_display() {
    let mut state = locked_state();
    state.outputs = vec![
        rect(0, 0, 1024, 768),
        rect(1024, 0, 800, lock_prompt_height() - 1),
    ];
    rehome_displays(&mut state);
    state.pointer = center_of(state.outputs[1]);
    assert_lock_prompt_on(&mut state, 0);
    state.outputs[1].height = 768;
    state.outputs[1].width = lock_field_min_width() + lock_field_margin() * 2 - 1;
    state.pointer = center_of(state.outputs[1]);
    assert_lock_prompt_on(&mut state, 0);
    state.outputs[1].width = 800;
    state.displays[1].mirror_of = Some(state.displays[0].name.clone());
    assert_lock_prompt_on(&mut state, 0);
}

#[test]
fn the_lock_prompt_uses_a_fitting_secondary_and_preserves_the_no_fit_fallback() {
    let mut state = locked_state();
    state.outputs = vec![
        rect(0, 0, 800, lock_prompt_height() - 1),
        rect(800, 0, 1024, 768),
    ];
    rehome_displays(&mut state);
    state.pointer = center_of(state.outputs[0]);
    assert_lock_prompt_on(&mut state, 1);
    state.outputs[1].height = lock_prompt_height() - 1;
    state.pointer = center_of(state.outputs[1]);
    assert_eq!(
        lock_text_output(&state),
        Some(1),
        "no fitting screen retains the pointer screen"
    );
    state.pointer = Point { x: -10.0, y: -10.0 };
    assert_eq!(lock_text_output(&state), Some(0));
    state.outputs.clear();
    assert_eq!(lock_text_output(&state), None);
}

/// A desktop of `count` identical bars side by side, each with a running
/// clock and a frame-rate reading, which is the cheapest way to pile scene
/// elements onto a desktop without piling any of them onto one display.
fn crowded_desktop(count: i32) -> DesktopState {
    let mut state = click_focus_state();
    state.outputs = (0..count)
        .map(|index| Rect {
            x: index * 800,
            y: 0,
            width: 800,
            height: 600,
        })
        .collect();
    rehome_displays(&mut state);
    // A ticking clock and a frame-rate reading each multiply per-bar
    // raster labels; a fallback must shed both with every other label.
    let frame_rates = state
        .displays
        .iter()
        .map(|display| (display.name.clone(), 144))
        .collect();
    update_generation_state(&mut state, |generation| {
        generation.clock = Some(evening_time());
        generation.frame_rates = frame_rates;
    });
    state
}

/// One 3840x2160 display driven at `scale_percent`, with the logical
/// desktop that render scale produces. The mode is large enough that even
/// the largest supported scale leaves a usable desktop.
fn scaled_desktop(scale_percent: u32) -> DesktopState {
    let mode = mode(3840, 2160, 60_000);
    let (width, height) =
        display_logical_size(mode, scale_percent).expect("a supported render scale");
    let mut state = click_focus_state();
    state.outputs = vec![rect(0, 0, width, height)];
    state.displays = vec![DesktopDisplay {
        adaptive_sync: Default::default(),
        adaptive_sync_state: Default::default(),
        physical: None,
        output_color: None,
        orientation: Default::default(),
        mirror_of: None,
        name: "card0-DP-1".to_owned(),
        modes: vec![mode],
        mode,
        scale_percent,
        primary: true,
    }];
    state.pointer = pt(f64::from(width) / 2.0, f64::from(height) / 2.0);
    update_generation_state(&mut state, |generation| {
        generation.clock = Some(evening_time());
    });
    state
}

/// Mirrors `ShellArtState::adopt` by stripping matching prefix and suffix runs to yield the exact
/// span the broker repaints; returns both slices so tests can inspect contents as well as size.
fn repainted_span<'a, T: PartialEq>(before: &'a [T], after: &'a [T]) -> (&'a [T], &'a [T]) {
    let shared = before.len().min(after.len());
    let prefix = before
        .iter()
        .zip(after)
        .take_while(|(before, after)| before == after)
        .count();
    let suffix = before
        .iter()
        .rev()
        .zip(after.iter().rev())
        .take_while(|(before, after)| before == after)
        .count()
        .min(shared - prefix);
    (
        &before[prefix..before.len() - suffix],
        &after[prefix..after.len() - suffix],
    )
}

/// Because the broker strips matching scene ends front-to-back, moving the hover mark and
/// description must not shift surrounding items—otherwise walking N rows repaints everything
/// between them. Tested at both image and coverage-run detail rungs.
#[test]
fn walking_the_menu_repaints_its_mark_and_its_line_and_nothing_else() {
    let mut state = scaled_desktop(200);
    update_generation_state(&mut state, |generation| {
        generation.menu_output = Some(0);
    });
    reset_menu_session();
    let composed = |standing: usize, detail: SceneDetail| {
        update_menu_session(|session| session.selected = standing);
        compose_scene(&state, None, detail)
    };
    let layout = menu_layout(shell(state.outputs[0])).expect("the menu lays out on this display");
    let first = layout.rows.first().expect("the list shows a row").matched;
    let last = layout.rows.last().expect("the list shows a row").matched;
    assert!(
        last > first + 1,
        "this display must show enough rows to walk down: {first} to {last}"
    );

    // Matches the hover mark's two rectangles and the description line's coverage-scaled text runs,
    // identifying them by color rather than brittle scene indices.
    let is_step_art = |element: &SolidSceneElement| {
        element.rgba == menu_hover_rgba()
            || element.rgba == start_accent_rgba()
            || (1..=255)
                .any(|coverage| premultiplied_rgba(start_detail_rgba(), coverage) == element.rgba)
    };
    for detail in [SceneDetail::IMAGES, SceneDetail::FULL] {
        let resting = composed(first, detail).elements;
        let mut steps = Vec::new();
        for standing in [first + 1, last] {
            let walked = composed(standing, detail).elements;
            let (before, after) = repainted_span(&resting, &walked);
            let repainted = before.len().max(after.len());
            steps.push(repainted);

            // Verifies the hover mark actually moved to a new y-position with the same dimensions,
            // preventing a vacuous pass if hover updates repainted nothing.
            let marked = |span: &[SolidSceneElement]| {
                span.iter()
                    .find(|element| element.rgba == menu_hover_rgba())
                    .cloned()
            };
            let (resting_mark, walked_mark) = (
                marked(before).expect("a step repaints the mark it moved from"),
                marked(after).expect("a step repaints the mark it moved to"),
            );
            assert_eq!(
                (resting_mark.rectangle.width, resting_mark.rectangle.height),
                (walked_mark.rectangle.width, walked_mark.rectangle.height),
                "the mark is the same rectangle at another height"
            );
            assert_ne!(resting_mark.rectangle.y, walked_mark.rectangle.y);
            for element in before.iter().chain(after) {
                assert!(
                    is_step_art(element),
                    "walking the list repaints something that is neither its \
                 mark nor the line under it: {element:?}"
                );
            }
            assert!(
                repainted * 4 < resting.len(),
                "one step of the walk repaints {repainted} of {} elements: the \
             menu is being dragged into the stretch between the mark and \
             the line again",
                resting.len()
            );
        }

        let (near, far) = (steps[0], steps[1]);
        assert!(
            far < near * 2,
            "walking {} rows repaints {far} elements against {near} for one \
         row at {detail:?}: the cost of a step is growing with the length \
         of the walk",
            last - first
        );
    }

    // Checks that only the description raster changes in `IMAGES` mode; any row label or icon
    // raster in `repainted_span` would mean the menu list itself is being repainted on hover.
    let resting = composed(first, SceneDetail::IMAGES).rasters_as_protocol();
    for standing in [first + 1, last] {
        let walked = composed(standing, SceneDetail::IMAGES).rasters_as_protocol();
        let (before, after) = repainted_span(&resting, &walked);
        assert!(
            before.len() <= 1 && after.len() <= 1,
            "a step replaces {} images and places {}; only the line under \
             the list may change",
            before.len(),
            after.len()
        );
    }
}

/// Performance bug guard: at 200% scale a row's name and icon expand to ~1200 coverage runs (one
/// draw call each), tanking frame rate on hover. Drawing them as images reduces each row to two
/// textured quads.
#[test]
fn the_open_list_holds_next_to_no_coverage_runs_to_repaint() {
    let mut state = scaled_desktop(200);
    update_generation_state(&mut state, |generation| {
        generation.menu_output = Some(0);
    });
    reset_menu_session();
    refresh_scene(&mut state);
    let layout = menu_layout(shell(state.outputs[0])).expect("the menu lays out on this display");
    let within = |row: Rect, rectangle: SceneRect| {
        let standing = SceneRect::from_logical(row);
        rectangle.x >= standing.x
            && rectangle.y >= standing.y
            && rectangle.right() <= standing.right()
            && rectangle.bottom() <= standing.bottom()
    };
    let listed = |composed: &SceneComposition| {
        layout
            .rows
            .iter()
            .map(|row| {
                composed
                    .elements
                    .iter()
                    .filter(|element| within(row.rectangle, element.rectangle))
                    .count()
            })
            .sum::<usize>()
    };

    // The composition the desktop actually settled on is the images one:
    // this is the display the fix is for, and a desktop that quietly took
    // a lower rung here would pass every assertion below by drawing less.
    let images = compose_scene(&state, None, SceneDetail::IMAGES);
    assert_eq!(state.scene.len(), images.elements.len());
    for row in &layout.rows {
        let placed = images
            .rasters
            .iter()
            .filter(|raster| within(row.rectangle, raster.rectangle))
            .count();
        assert!(
            placed >= 1,
            "every row of the list draws its program's name as one image"
        );
    }

    // And the rung under it draws those same rows out of the runs it always
    // did, so a desktop whose images no longer fit loses nothing but speed.
    let runs = compose_scene(&state, None, SceneDetail::FULL);
    let (drawn, redrawn) = (listed(&images), listed(&runs));
    assert!(
        redrawn > 4_000,
        "this display must be one whose list really is thousands of runs, \
         not {redrawn}"
    );
    assert!(
        drawn * 20 < redrawn,
        "the list still holds {drawn} rectangles a step's own repaint would \
         draw one by one, against {redrawn} on the rung below it"
    );
    assert!(
        runs.elements.len() > images.elements.len() * 2,
        "images must be the cheaper composition: {} against {}",
        images.elements.len(),
        runs.elements.len()
    );
}

/// Advances past the BAR_SETTLE veil using the fixed keyboard clock. Without fixing/settling, a
/// slow machine crossing that half-second mid-test compares veiled vs. unveiled menus and emits a
/// full-menu redraw.
fn settle_open_menu(state: &mut DesktopState) {
    fix_keyboard_clock(fixed_keyboard_clock() + BAR_SETTLE);
    refresh_scene(state);
    assert!(
        !menu_catalog_layout_settling(),
        "the opened list must stand settled before answers are compared"
    );
}

/// Verifies the broker rebuilds the full composition element-for-element from a delta splice
/// without re-serializing unchanged runs.
#[test]
fn a_step_down_the_open_menu_travels_as_the_stretch_it_changed() {
    // Menu rows are raster images. At this scale its controls supply the
    // large solid composition whose unchanged size claim is checked below.
    let mut resting = scaled_desktop(300);
    update_generation_state(&mut resting, |generation| {
        generation.menu_output = Some(0);
    });
    reset_menu_session();
    refresh_scene(&mut resting);
    settle_open_menu(&mut resting);
    let layout = menu_layout(shell(resting.outputs[0])).expect("the menu lays out on this display");
    let mut rows = layout
        .rows
        .iter()
        .map(|row| center_of(row.rectangle))
        .take(2);
    let (first, next) = (
        rows.next().expect("the list shows a row"),
        rows.next().expect("the list shows a second row to step to"),
    );

    // Standing on the first row, so the step that follows moves the mark
    // rather than putting it there.
    let (_, held) = broker_round_trip(&resting, DesktopEvent::PointerMotion { position: first });
    assert!(
        held.scene.len() > 8_000,
        "an open menu on a 4K display must be the large composition this \
         is about, not {} elements",
        held.scene.len()
    );
    let (wire, applied) = broker_round_trip(&held, DesktopEvent::PointerMotion { position: next });

    assert_ne!(
        wire.scene_id, held.scene_id,
        "stepping onto another row must change what the shell composes"
    );
    assert!(
        wire.scene_splice.is_some(),
        "a step that changed a corner of the menu must travel as a splice"
    );
    assert!(
        wire.scene.len() * 4 < applied.scene.len(),
        "a step down the list put {} of the composition's {} elements on \
         the wire; the menu is travelling for a mark that moved",
        wire.scene.len(),
        applied.scene.len()
    );
    // What the broker ends up holding is the whole composition, and it is
    // the one the response named: a splice that rebuilt into anything else
    // would have been refused by the round trip above.
    assert_eq!(
        applied.scene_id,
        composition_identity(&applied.scene, &applied.scene_rasters)
    );
    // Inspects the broker-rebuilt composition for the moved hover mark rather than the wire delta,
    // since a splice with the right element count but wrong elements would pass the size
    // assertions.
    let mark = |scene: &[SolidSceneElement]| {
        scene
            .iter()
            .find(|element| element.rgba == menu_hover_rgba())
            .cloned()
            .expect("the standing row is marked")
    };
    assert_ne!(
        mark(&held.scene).rectangle.y,
        mark(&applied.scene).rectangle.y,
        "the mark must have stepped to the row the pointer moved to"
    );
}

/// Guards against a ~1 MB/s wire regression: the clock tick holds its reading back until frame
/// stats arrive, so it must still compose the standing scene to give the second answer a
/// delta-splice baseline.
#[test]
fn the_answer_that_follows_a_clock_tick_still_travels_as_a_splice() {
    let mut resting = scaled_desktop(300);
    let display = resting.displays[0].name.clone();
    update_generation_state(&mut resting, |generation| {
        generation.menu_output = Some(0);
    });
    reset_menu_session();
    refresh_scene(&mut resting);
    settle_open_menu(&mut resting);

    // One ordinary answer first, so the generation has composed the very
    // scene the broker is now showing and knows it by name.
    let (_, held) = broker_round_trip(
        &resting,
        DesktopEvent::PointerMotion {
            position: center_of(menu_panel_rect(shell(resting.outputs[0]))),
        },
    );
    assert!(
        held.scene.len() > 8_000,
        "an open menu on a 4K display must be the large composition this \
         is about, not {} elements",
        held.scene.len()
    );

    let (clock_wire, after_clock) = broker_round_trip(
        &held,
        DesktopEvent::Clock {
            time: WallClockTime {
                second: evening_time().second + 1,
                ..evening_time()
            },
        },
    );
    assert!(
        clock_wire.scene.is_empty()
            && clock_wire.scene_rasters.is_empty()
            && clock_wire.scene_splice.is_none()
            && clock_wire.scene_raster_splice.is_none(),
        "the clock's answer leaves the standing composition alone"
    );
    assert_eq!(
        after_clock.scene, held.scene,
        "so the broker is still showing the composition it had"
    );

    let (frames_wire, applied) = broker_round_trip(
        &after_clock,
        DesktopEvent::Frames {
            interval_micros: 1_000_000,
            displays: vec![DisplayFrameCount {
                display,
                presented: 144,
            }],
        },
    );
    assert_ne!(
        frames_wire.scene_id, after_clock.scene_id,
        "the paired bar readings must reach the shell"
    );
    assert!(
        frames_wire.scene_splice.is_some(),
        "the unchanged solid list must travel as an empty splice"
    );
    assert!(
        frames_wire.scene_raster_splice.is_some() && !frames_wire.scene_rasters.is_empty(),
        "the changed readings must travel as a raster-list splice"
    );
    assert!(
        frames_wire.scene.len() * 4 < applied.scene.len(),
        "a wall second put {} of the composition's {} elements on the \
         wire; the menu is travelling for two bar readings",
        frames_wire.scene.len(),
        applied.scene.len()
    );
    assert_eq!(
        applied.scene_id,
        composition_identity(&applied.scene, &applied.scene_rasters)
    );
}

/// Guards against variable-length bar text (1s clock, frame-rate readouts) dragging an open Start
/// menu into the repainted splice stretch.
#[test]
fn a_bar_reading_that_changes_repaints_the_bar_and_not_the_menu() {
    let mut resting = scaled_desktop(200);
    let display = resting.displays[0].name.clone();
    update_generation_state(&mut resting, |generation| {
        generation.menu_output = Some(0);
        generation.frame_rates = [(display.clone(), 144)].into_iter().collect();
    });
    reset_menu_session();
    refresh_scene(&mut resting);
    settle_open_menu(&mut resting);

    for (what, change) in [
        (
            "the clock reading a second later",
            Box::new(|generation: &mut GenerationState| {
                generation.clock = Some(WallClockTime {
                    second: evening_time().second + 1,
                    ..evening_time()
                });
            }) as Box<dyn Fn(&mut GenerationState)>,
        ),
        (
            "the frame-rate readout losing a digit",
            Box::new(|generation: &mut GenerationState| {
                generation.frame_rates = [("card0-DP-1".to_owned(), 99)].into_iter().collect();
            }),
        ),
    ] {
        let mut changed = resting.clone();
        update_generation_state(&mut changed, |generation| change(generation));
        refresh_scene(&mut changed);
        let (solid_before, solid_after) = repainted_span(&resting.scene, &changed.scene);
        let (raster_before, raster_after) =
            repainted_span(&resting.scene_rasters, &changed.scene_rasters);
        let repainted =
            solid_before.len().max(solid_after.len()) + raster_before.len().max(raster_after.len());
        assert!(repainted > 0, "{what} must repaint the reading it changed");
        assert!(
            repainted * 10 < resting.scene.len() + resting.scene_rasters.len(),
            "{what} repaints {repainted} of {} elements, which is the menu \
             rather than the bar",
            resting.scene.len() + resting.scene_rasters.len()
        );
    }
}

/// Guards against scale-dependent geometry clipping past an output edge or exceeding the element
/// cap, which causes the broker to reject the whole scene and leave the desktop without a shell.
#[test]
fn the_shell_scene_passes_broker_validation_at_every_render_scale() {
    for scale_percent in scale_steps() {
        let before = scaled_desktop(scale_percent);
        let mut bare = 0;
        for open in [false, true] {
            let mut state = before.clone();
            if open {
                // The menu and the display settings panel are the two
                // busiest surfaces, and both carry labels to their edges.
                update_generation_state(&mut state, |generation| {
                    generation.menu_output = Some(0);
                });
                state.generation_state = serde_json::to_value(GenerationState {
                    settings: open_settings(&state, 0),
                    ..owned_generation_state(&state)
                })
                .expect("generation state serializes")
                .into();
            }
            refresh_scene(&mut state);
            validate_migration(&before, &state).unwrap_or_else(|error| {
                panic!("scale {scale_percent} produced a scene the broker refuses: {error:#}")
            });
            assert!(
                state.scene.iter().any(|element| element.rgba[3] != 255),
                "scale {scale_percent} drew no anti-aliased shell art at all"
            );
            if open {
                // Compares at SceneDetail::FULL against the closed desktop because the detail
                // ladder may legitimately shed panels at high scales; this ensures the panels
                // actually produce art to validate.
                let drawn = compose_scene(&state, None, SceneDetail::FULL).len();
                assert!(
                    drawn > bare,
                    "the open menu and settings panel must add art to validate, \
                     not {drawn} elements against {bare} at scale {scale_percent}"
                );
                // Invariant: the Start menu alone must never fall past the rung that drops app
                // icons and names, keeping the search field, headings, rows, and session buttons
                // intact at every supported scale.
                let mut menu = before.clone();
                update_generation_state(&mut menu, |generation| {
                    generation.menu_output = Some(0);
                });
                let cost = compose_scene(&menu, None, SceneDetail::ENTRIES).len()
                    + compose_background(&menu, SceneDetail::ENTRIES)
                        .elements
                        .len();
                assert!(
                    cost <= SCENE_ELEMENT_BUDGET,
                    "an open menu costs {cost} elements at scale {scale_percent}, \
                     above the {SCENE_ELEMENT_BUDGET} the broker accepts"
                );
            } else {
                bare = compose_scene(&state, None, SceneDetail::FULL).len();
            }
        }
        // The lock screen draws the shell's largest text (a clock hundreds of device pixels tall
        // when scaled), whose anti-aliased coverage runs must still pass broker validation.
        let mut locked = before.clone();
        clear_lock_secret();
        lock_desktop(&mut locked);
        for character in "passphrase".chars() {
            push_lock_secret(character);
        }
        settle_lock(&mut locked);
        update_generation_state(&mut locked, |generation| {
            generation.clock = Some(WallClockTime {
                year: 2026,
                month: 8,
                day: 12,
                hour: 23,
                minute: 58,
                second: 30,
            });
        });
        refresh_scene(&mut locked);
        validate_migration(&before, &locked).unwrap_or_else(|error| {
            panic!("scale {scale_percent} produced a lock screen the broker refuses: {error:#}")
        });
        assert!(
            locked.scene.iter().any(|element| element.rgba[3] != 255),
            "scale {scale_percent} drew a lock screen with no anti-aliased art at all"
        );
        clear_lock_secret();
    }
}

fn scene_walk(state: &DesktopState) -> Vec<(SceneDetail, SceneCost)> {
    let mut walk = Vec::new();
    let mut rungs = SceneRungs::TOP;
    loop {
        let detail = rungs.standing;
        let scene = compose_scene(state, None, detail);
        let background = compose_background(state, detail);
        let cost = SceneCost::of(&scene, &scene, &background.elements, &state.outputs);
        walk.push((detail, cost));
        match rungs.below(cost, Moving::default()) {
            Some(lower) if !cost.fits() => rungs = lower,
            _ => return walk,
        }
    }
}

fn assert_walk_lightens(label: &str, walk: &[(SceneDetail, SceneCost)], strictly: bool) {
    for pair in walk.windows(2) {
        let [(above, refused), (below, cost)] = pair else {
            unreachable!()
        };
        if !refused.elements_fit() {
            assert!(
                cost.busiest <= refused.busiest
                    && cost.elements <= refused.elements
                    && (!strictly || cost.busiest < refused.busiest),
                "{label}: {below:?} is not lighter in elements than {above:?}, \
                 which they refused: {walk:?}"
            );
        }
        if !refused.rasters_fit() {
            assert!(
                cost.rasters <= refused.rasters
                    && cost.raster_bytes <= refused.raster_bytes
                    && (!strictly || cost.raster_bytes < refused.raster_bytes),
                "{label}: {below:?} is not lighter in raster bytes than {above:?}, \
                 which they refused: {walk:?}"
            );
        }
    }
}

fn busiest_display_at(state: &DesktopState, detail: SceneDetail) -> usize {
    let scene = compose_scene(state, None, detail);
    busiest_display_primitives(
        &scene.elements,
        &scene.rasters_as_protocol(),
        &compose_background(state, detail).elements,
        &[],
        &state.outputs,
    )
}

fn composition_fits_at(state: &DesktopState, detail: SceneDetail) -> bool {
    composition_fits(
        &compose_scene(state, None, detail),
        &compose_scene(state, None, detail),
        &compose_background(state, detail).elements,
        &state.outputs,
    )
}

/// Tiles (never stacks) windows with long titles at a raised scale so occluded title bars aren't
/// culled, deterministically overflowing the display with text coverage runs.
fn overloaded_display(count: usize) -> DesktopState {
    const WINDOW_WIDTH: i32 = 320;
    const WINDOW_HEIGHT: i32 = 260;
    let mode = mode(7680, 4320, 60_000);
    let scale_percent = 200;
    let (width, height) =
        display_logical_size(mode, scale_percent).expect("a supported render scale");
    let mut state = click_focus_state();
    state.outputs = vec![rect(0, 0, width, height)];
    state.displays = vec![DesktopDisplay {
        adaptive_sync: Default::default(),
        adaptive_sync_state: Default::default(),
        physical: None,
        output_color: None,
        orientation: Default::default(),
        mirror_of: None,
        name: "card0-DP-1".to_owned(),
        modes: vec![mode],
        mode,
        scale_percent,
        primary: true,
    }];
    state.pointer = Point { x: 0.0, y: 0.0 };
    let columns = width / (WINDOW_WIDTH + 20);
    let template = state.windows[0].clone();
    state.windows.clear();
    for index in 0..count {
        let index = i32::try_from(index).expect("a bounded window count fits i32");
        state.windows.push(DesktopWindow {
            launch_context: 0,
            id: u64::try_from(index).expect("a bounded window index fits u64") + 1,
            rectangle: rect(
                10 + (index % columns) * (WINDOW_WIDTH + 20),
                10 + (index / columns) * (WINDOW_HEIGHT + 20),
                WINDOW_WIDTH,
                WINDOW_HEIGHT,
            ),
            title: format!("A window with a name long enough to rasterize, number {index}"),
            decoration: WindowDecoration::Server,
            application_id: Some(format!("program-{index}")),
            ..template.clone()
        });
    }
    state.focused_window = Some(1);
    update_generation_state(&mut state, |generation| {
        generation.clock = Some(evening_time());
    });
    // Composing alone does not settle a frame, and a window without one
    // wears no title bar at all.
    settle_window_frames(&mut state);
    state
}

/// Dynamically finds the fewest windows that overflow one display at `detail`, because font face or
/// scale changes alter per-title run counts and would break a hardcoded constant.
fn windows_overflowing(detail: SceneDetail) -> usize {
    let mut count = 2;
    loop {
        let state = overloaded_display(count);
        if busiest_display_at(&state, detail) > SCENE_ELEMENT_BUDGET {
            return count;
        }
        assert!(
            count < 256,
            "titled windows must eventually overflow one display"
        );
        count *= 2;
    }
}

#[test]
fn an_oversized_display_recomposes_at_the_highest_rung_that_fits() {
    let mut state = overloaded_display(windows_overflowing(SceneDetail::FULL));
    let walk = scene_walk(&state);
    let &(expected, cost) = walk.last().expect("the walk composes the top");
    assert!(
        cost.fits(),
        "some rung of the walk fits one display: {walk:?}"
    );
    assert_ne!(
        expected,
        SceneDetail::IMAGES,
        "this display is meant to be over its budget at full detail: {walk:?}"
    );
    // Window titles are all this display carries, so the levels shedding
    // the Start menu's pictures and notification bodies shed nothing here.
    assert_walk_lightens("titled windows", &walk, false);
    refresh_scene(&mut state);
    assert_eq!(
        composed_rungs().map(|rungs| rungs.standing),
        Some(expected),
        "the desktop must stop at {expected:?}, the highest rung that fits, out of {walk:?}"
    );
    let composed = busiest_display_primitives(
        &state.scene,
        &state.scene_rasters,
        &state.background,
        &state.background_rasters,
        &state.outputs,
    );
    assert!(
        composed <= SCENE_ELEMENT_BUDGET,
        "the composed desktop hands one display {composed} elements, above the \
         {SCENE_ELEMENT_BUDGET} the broker draws there"
    );
    assert_eq!(
        composed, cost.busiest,
        "the desktop must stop at {expected:?}, the highest rung that fits, out of {walk:?}"
    );
}

#[test]
fn appearance_settling_preserves_releases_of_keys_already_delivered_to_clients() {
    use seeddesk_ui::appearance;
    let _restore = AppearanceGuard::capture().with_cleanup(|| appearance::settle_targets(None));
    let key = key_press(TYPING_EVDEV_CODE).with_text('a');
    let (state, _, consumed) = key_event(click_focus_state(), key);
    assert!(!consumed, "the ordinary client received the original press");
    appearance::settle_targets(Some(
        seeddesk_core::clock::behaviour() + std::time::Duration::from_secs(30),
    ));
    let (state, _, consumed) = key_event(
        state,
        KeyPress {
            other_modifiers: false,
            keysym: 0,
            state: ShortcutKeyState::Released,
            text: None,
            ..key
        },
    );
    assert!(!consumed, "the same client's held key must be released");
    let (state, _, consumed) = key_event(state, key);
    assert!(consumed, "new input waits for the moved targets to settle");
    appearance::settle_targets(None);
    let (_, _, consumed) = key_event(state, key);
    assert!(!consumed, "ordinary typing resumes after settling");
}

#[test]
fn appearance_settling_keeps_dense_scenes_bounded_and_claims_the_pointer() {
    use seeddesk_ui::appearance::{self, InterfaceFont, Snapshot, TextSize};
    let _restore = AppearanceGuard::capture().with_cleanup(|| appearance::settle_targets(None));
    let mut selected = Snapshot::default();
    selected.preferences.interface_font = InterfaceFont::Serif;
    selected.preferences.text_size = TextSize::LARGEST;
    appearance::adopt(selected);
    let mut state = overloaded_display(windows_overflowing(SceneDetail::FULL));
    appearance::settle_targets(Some(
        seeddesk_core::clock::behaviour() + std::time::Duration::from_secs(30),
    ));
    refresh_scene(&mut state);
    for scene in [&state.scene, &state.capture_scene] {
        let guard = &scene[0];
        assert_eq!(guard.rectangle, SceneRect::from_logical(state.outputs[0]));
        assert_eq!(guard.rgba, appearance_settling_veil_rgba());
        assert!(guard.pointer_opaque);
    }
    for (scene, rasters) in [
        (&state.scene, &state.scene_rasters),
        (&state.capture_scene, &state.capture_scene_rasters),
    ] {
        assert!(
            busiest_display_primitives(
                scene,
                rasters,
                &state.background,
                &state.background_rasters,
                &state.outputs
            ) <= SCENE_ELEMENT_BUDGET
        );
    }
    assert!(!appearance::pointer_input(Some(false)));
    appearance::settle_targets(None);
    assert!(!appearance::pointer_input(Some(false)));
    assert!(appearance::pointer_input(Some(true)));
}

/// Composes directly at the lowest rungs (reached naturally only when solid art alone nears budget)
/// to verify bars stay intact when text is dropped.
#[test]
fn the_foot_of_the_ladder_keeps_every_bar_and_gives_up_its_text() {
    let state = crowded_desktop(3);
    let textless = compose_scene(&state, None, SceneDetail::MARK);
    let solid = compose_scene(&state, None, SceneDetail::SOLIDS);
    for output in state.outputs.iter().copied() {
        for (composed, level) in [(&textless, "textless"), (&solid, "solid")] {
            assert!(
                composed.elements.iter().any(|element| element.rectangle
                    == SceneRect::from_logical(bar_rect(shell(output)))
                    && element.rgba == bar_rgba()),
                "output {output:?} must keep its bar in the {level} fallback"
            );
        }
        assert!(
            textless
                .elements
                .iter()
                .any(|element| is_sprout_run(element.rgba)
                    && element.rectangle.fits(seed_icon_rect(shell(output)))),
            "output {output:?} must keep the sprout that names its Menu button"
        );
    }
    assert!(
        !textless
            .elements
            .iter()
            .any(|element| element.rgba[3] != 255 && !is_sprout_run(element.rgba)),
        "the textless fallback holds no anti-aliased run but the sprouts"
    );
    assert!(
        !solid.elements.iter().any(|element| element.rgba[3] != 255),
        "the solid fallback holds no anti-aliased run at all"
    );
}

/// Verifies per-display budgets stay independent as screens are added, walking up to the separate
/// whole-state wire bound across visible and privacy-filtered capture variants.
#[test]
fn several_displays_keep_their_readings_until_the_whole_state_bound() {
    let mut count = 2;
    let mut last_fitting = None;
    let first_rejected = loop {
        let candidate = crowded_desktop(count);
        if !composition_fits_at(&candidate, SceneDetail::FULL) {
            break candidate;
        }
        last_fitting = Some(candidate);
        assert!(
            count < 2048,
            "a row of bars must eventually reach the whole-state bound"
        );
        count *= 2;
    };
    assert!(
        busiest_display_at(&first_rejected, SceneDetail::FULL) <= SCENE_ELEMENT_BUDGET,
        "the first limit reached must belong to the whole state, not one display"
    );
    let mut state = last_fitting.expect("two ordinary bars fit one desktop state");
    let aggregate = compose_scene(&state, None, SceneDetail::FULL).len();
    let busiest = busiest_display_at(&state, SceneDetail::FULL);
    assert!(
        aggregate > busiest,
        "several displays must carry more total art than any one of them draws"
    );
    refresh_scene(&mut state);
    for output in state.outputs.iter().copied() {
        let status = bar_status(shell(output));
        for reading in [
            status.clock.expect("a full width bar reserves a clock box"),
            status
                .frame_rate
                .expect("a full width bar reserves a frame-rate box"),
        ] {
            assert!(
                state
                    .scene_rasters
                    .iter()
                    .any(|element| element.rectangle.fits(reading)),
                "output {output:?} must still draw the reading in {reading:?}: no display \
                 is over its own budget"
            );
        }
    }
}

#[test]
fn the_menu_button_wears_the_sprout_left_of_its_label() {
    assert_eq!(
        SEED_ICON_ROWS.len(),
        usize::try_from(seed_icon_height()).expect("the sprout's height fits usize"),
        "the sprout's row count must match its declared height"
    );
    for row in SEED_ICON_ROWS {
        assert_eq!(
            row.len(),
            usize::try_from(seed_icon_width()).expect("the sprout's width fits usize"),
            "sprout row {row:?} must match the declared width"
        );
        assert!(
            row.bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)),
            "sprout row {row:?} must hold lowercase hex coverage nibbles"
        );
    }
    let mut state = click_focus_state();
    refresh_scene(&mut state);
    let icon = seed_icon_rect(shell(output()));
    let mark = state
        .scene
        .iter()
        .filter(|element| is_sprout_run(element.rgba))
        .collect::<Vec<_>>();
    assert!(
        mark.iter().any(|element| element.rgba == seed_rgba()),
        "the sprout must reach full coverage somewhere"
    );
    assert!(
        mark.iter().any(|element| element.rgba != seed_rgba()),
        "the sprout must carry anti-aliased edges, not blocks alone"
    );
    for element in &mark {
        assert!(
            element.rectangle.fits(icon),
            "sprout run {:?} must stay inside its icon box",
            element.rectangle
        );
        assert!(
            !element.pointer_opaque,
            "the sprout decorates the Menu button without claiming its clicks"
        );
    }
    assert!(
        state.scene_rasters.iter().any(|element| {
            element.rectangle.x >= units(icon.right())
                && element.rectangle.fits(menu_button_rect(shell(output())))
                && element.image.pixels.as_chunks::<4>().0.iter().any(|pixel| {
                    (1..=255).any(|coverage| premultiplied_rgba(text_rgba(), coverage) == *pixel)
                })
        }),
        "the label must stand right of the sprout, inside the button"
    );
}

#[test]
fn pam_multiple_steps_keep_input_private_and_require_the_current_attempt() {
    let mut state = password_prompt_state(locked_state());
    state = type_passphrase(state, "first-factor");
    let (mut state, action, _) = press_key(state, MOD_NONE, RETURN_EVDEV_CODE);
    assert!(matches!(
        action,
        DesktopAction::RespondSession {
            attempt: 0,
            prompt: 1,
            ..
        }
    ));
    assert!(!format!("{action:?}").contains("first-factor"));
    assert_eq!(lock_secret_length(), 0);
    assert!(owned_generation_state(&state).locked());
    let info = instruction(2, "Touch the test device", SessionPromptStyle::Information);
    assert_eq!(
        receive_lock_prompt(&mut state, 0, info),
        respond_session(0, 2, "")
    );
    let action = receive_lock_prompt(
        &mut state,
        0,
        instruction(3, "Second factor:", SessionPromptStyle::Visible),
    );
    assert_eq!(action, DesktopAction::None);
    state = type_passphrase(state, "visible-factor");
    let serialized = serde_json::to_string(&state).unwrap();
    assert!(!serialized.contains("visible-factor"));
    assert!(!serialized.contains("Second factor"));
    assert!(!serialized.contains("Touch the test device"));
    let (state, action, _) = press_key(state, MOD_NONE, RETURN_EVDEV_CODE);
    assert_eq!(action, respond_session(0, 3, "visible-factor"));
    assert!(owned_generation_state(&answer_attempt(
        state.clone(),
        99,
        AuthenticationOutcome::Accepted
    ))
    .locked());
    assert!(
        !owned_generation_state(&answer_attempt(state, 0, AuthenticationOutcome::Accepted))
            .locked()
    );
}

#[test]
fn pam_cancel_and_reload_drop_prompts_responses_and_late_success() {
    for reload in [false, true] {
        let state = type_passphrase(locked_state(), "never-migrate-this");
        let state = if reload {
            restore_state(state)
        } else {
            let (state, action, consumed) = press_key(state, MOD_NONE, ESCAPE_EVDEV_CODE);
            assert!(consumed);
            assert_eq!(
                action,
                DesktopAction::CancelSessionAuthentication { attempt: 0 }
            );
            state
        };
        assert_eq!(lock_secret_length(), 0);
        assert!(with_lock_conversation(|conversation| conversation
            .prompt
            .is_none()
            && conversation.notes.is_empty()));
        let state = answer_attempt(state, 0, AuthenticationOutcome::Accepted);
        assert!(owned_generation_state(&state).locked());
        assert_eq!(state.focused_window, None);
    }
}

#[test]
fn pam_faults_preserve_windows_and_allow_no_protected_input_to_escape() {
    for fault in [
        CredentialFault::AccountRefused,
        CredentialFault::TokenExpired,
        CredentialFault::AttemptsExceeded,
        CredentialFault::Cancelled,
        CredentialFault::TimedOut,
        CredentialFault::Unreadable,
        CredentialFault::HelperFailed,
    ] {
        let state = type_passphrase(locked_state(), "transient-response");
        let windows = state.windows.clone();
        let state = answer_attempt(state, 0, AuthenticationOutcome::Faulted { fault });
        assert!(owned_generation_state(&state).locked());
        assert_eq!(state.windows, windows);
        assert_eq!(state.focused_window, None);
        assert_eq!(lock_secret_length(), 0);
        // The fault ended the conversation, so the next character opens the
        // next attempt and is the first character of its answer — never a
        // continuation of the response the faulted attempt was holding.
        let (state, action, consumed) = type_character(state, 'x');
        assert_eq!(
            action,
            DesktopAction::AuthenticateSession {
                attempt: 1,
                credential: SessionCredential::Password,
            }
        );
        assert!(consumed);
        assert_eq!(lock_of(&state).typed, 1);
        assert_eq!(lock_secret_length(), 1);
    }
}

#[test]
fn pam_visible_and_masked_prompts_render_different_fields_without_inspection_text() {
    let mut state = password_prompt_state(locked_state());
    state = type_passphrase(state, "test-factor");
    let masked = state.scene.clone();
    receive_lock_prompt(
        &mut state,
        0,
        instruction(2, "Visible factor", SessionPromptStyle::Visible),
    );
    state = type_passphrase(state, "test-factor");
    assert_ne!(masked, state.scene);
    assert_eq!(lock_dots(&state), 0);
    TEXT_RASTERS.with(|cache| {
        assert!(cache
            .borrow()
            .entries
            .values()
            .all(|entries| !entries.contains_key("test-factor")))
    });
    TEXT_WIDTHS.with(|cache| {
        assert!(
            cache
                .borrow()
                .entries
                .values()
                .all(|entries| !entries.contains_key("test-factor")),
            "visible authentication responses never enter source-keyed layout caches"
        );
    });
    let migration = state.for_generation();
    assert!(migration.scene.is_empty());
    assert!(migration.scene_rasters.is_empty());
    // The same locked inventory path names only the field's purpose, never
    // process-local response text or module messages.
    assert!(!serde_json::to_string(&state)
        .unwrap()
        .contains("test-factor"));
}

#[test]
fn authentication_inventory_observes_resets_without_observing_secret_edits() {
    let state = locked_state();
    let first = shell_ui_inventory(&state).authentication.unwrap();
    assert_eq!(first.phase, WidgetAuthenticationPhase::Idle);
    assert!(first.input_ready && first.can_begin);
    let state = type_passphrase(state, "PrivateBeforeReset43");
    let entered = shell_ui_inventory(&state).authentication.unwrap();
    assert_eq!(entered.scope, first.scope);
    assert_eq!(entered.reset_sequence, first.reset_sequence);
    assert_eq!(entered.phase, WidgetAuthenticationPhase::Prompt);
    assert!(entered.input_ready);
    let (state, _, _) = type_character(state, 'x');
    assert_eq!(shell_ui_inventory(&state).authentication.unwrap(), entered);
    let (state, _, _) = press_key(state, MOD_CTRL, CLEAR_LINE_EVDEV_CODE);
    let cleared = shell_ui_inventory(&state).authentication.unwrap();
    assert_eq!(cleared.reset_sequence, first.reset_sequence + 1);
    assert_eq!(cleared.prompt, entered.prompt);
    assert_eq!(lock_secret_length(), 0);
    let (state, _, _) = press_key(state, MOD_NONE, ESCAPE_EVDEV_CODE);
    let reset = shell_ui_inventory(&state).authentication.unwrap();
    assert_eq!(reset.reset_sequence, first.reset_sequence + 2);
    assert_eq!(reset.phase, WidgetAuthenticationPhase::Idle);
    assert_eq!(reset.attempt, None);
    assert_eq!(reset.prompt, None);
    let wire = serde_json::to_string(&shell_ui_inventory(&state)).unwrap();
    assert!(!wire.contains("PrivateBeforeReset43"));
    assert!(!wire.contains("typed"));
    assert_eq!(lock_secret_length(), 0);
}

#[test]
fn authentication_completion_keeps_its_actual_answer_and_curtain_identity() {
    let state = locked_state();
    let first = shell_ui_inventory(&state).authentication.unwrap();
    let (mut state, action, _) = press_key(state, MOD_NONE, RETURN_EVDEV_CODE);
    let DesktopAction::AuthenticateSession { attempt, .. } = action else {
        panic!("the actual Enter must begin authentication");
    };
    let waiting = shell_ui_inventory(&state).authentication.unwrap();
    assert_eq!(waiting.phase, WidgetAuthenticationPhase::Waiting);
    assert_eq!(waiting.attempt, Some(attempt));
    assert!(waiting.input_ready);
    assert!(!waiting.can_begin);
    receive_lock_prompt(
        &mut state,
        attempt,
        instruction(
            1,
            "PrivateModuleInstruction29",
            SessionPromptStyle::Information,
        ),
    );
    assert_eq!(shell_ui_inventory(&state).authentication.unwrap(), waiting);
    receive_lock_prompt(
        &mut state,
        attempt,
        instruction(2, "PrivateModuleQuestion29", SessionPromptStyle::Masked),
    );
    let state = type_passphrase(state, "PrivateAnswer29");
    let ready = shell_ui_inventory(&state).authentication.unwrap();
    assert_eq!(ready.prompt.unwrap().serial, 2);
    assert!(ready.prompt.unwrap().masked && ready.input_ready);
    let wire = serde_json::to_string(&shell_ui_inventory(&state)).unwrap();
    for secret in [
        "PrivateModuleInstruction29",
        "PrivateModuleQuestion29",
        "PrivateAnswer29",
    ] {
        assert!(!wire.contains(secret));
    }
    let (state, action, _) = press_key(state, MOD_NONE, RETURN_EVDEV_CODE);
    assert!(matches!(
        action,
        DesktopAction::RespondSession { attempt: sent, prompt: 2, .. } if sent == attempt
    ));
    let pending = shell_ui_inventory(&state).authentication.unwrap();
    assert_eq!(pending.phase, WidgetAuthenticationPhase::Waiting);
    assert!(!pending.input_ready);
    let (state, _, _) = type_character(state, 'x');
    assert_eq!(shell_ui_inventory(&state).authentication.unwrap(), pending);
    assert_eq!(lock_secret_length(), 0);
    let state = answer_attempt(state, attempt + 1, AuthenticationOutcome::Accepted);
    assert_eq!(shell_ui_inventory(&state).authentication.unwrap(), pending);
    let mut state = answer_attempt(state, attempt, AuthenticationOutcome::Accepted);
    let accepted = shell_ui_inventory(&state).authentication.unwrap();
    assert_eq!(accepted.scope, first.scope);
    assert_eq!(accepted.phase, WidgetAuthenticationPhase::Inactive);
    assert_eq!(
        accepted.completion,
        Some(WidgetAuthenticationCompletion {
            attempt,
            prompt: Some(2),
            result: WidgetAuthenticationResult::Accepted,
        })
    );
    assert!(!accepted.input_ready && !accepted.can_begin);
    establish_lock_curtain(&mut state);
    let again = shell_ui_inventory(&state).authentication.unwrap();
    assert_ne!(again.scope, accepted.scope);
    assert_eq!(again.completion, None);
}

fn power_changed(state: DesktopState) -> (DesktopState, DesktopAction) {
    let response = answered_event(state, DesktopEvent::PowerChanged);
    let (state, action) = expect_updated(response);
    (state, action)
}

/// A locked screen on a login a display manager opened, which can show its
/// greeter, with the forecast card out of the way so the screen has room.
fn locked_with_switch_user() -> DesktopState {
    release_lock_forecast();
    let mut state = locked_state();
    state.power.switch_user_available = true;
    let (state, action) = power_changed(state);
    assert_eq!(action, DesktopAction::None);
    state
}

fn switch_user_button(state: &DesktopState) -> Point {
    center_of(lock_switch_user_button_at(state).expect("the screen must hold the button"))
}

#[test]
fn the_desktop_tells_the_machine_exactly_when_its_lock_screen_stands() {
    let state = click_focus_state();
    assert!(
        !state.appearance.lock_screen,
        "an unlocked desktop is not a lock screen"
    );
    let state = locked_state();
    assert!(
        state.appearance.lock_screen,
        "the machine marks the login locked from this"
    );
    let state = type_passphrase(state, "seed");
    let (state, _, _) = press_key(state, MOD_NONE, RETURN_EVDEV_CODE);
    let unlocked = answer_attempt(state, 0, AuthenticationOutcome::Accepted);
    assert!(!unlocked.appearance.lock_screen);
}

#[test]
fn the_machine_unlocking_the_login_lifts_the_lock_screen_and_ends_its_conversation() {
    // The display manager checked a password of its own, or somebody ran
    // `loginctl unlock-session`: either way the login is the person's again,
    // and a PAM conversation standing at the screen has nothing left to do.
    let state = password_prompt_state(locked_state());
    assert_eq!(lock_of(&state).checking, Some(0));
    let windows = state.windows.clone();
    let mut state = state;
    state.power.unlock_requested = true;
    let (state, action) = power_changed(state);
    assert_eq!(
        action,
        DesktopAction::CancelSessionAuthentication { attempt: 0 },
        "the broker is told which transaction ends"
    );
    assert!(!owned_generation_state(&state).locked());
    assert!(!state.appearance.lock_screen);
    assert_eq!(state.appearance.scene_plane, ScenePlane::Chrome);
    assert_eq!(
        state.focused_window,
        Some(1),
        "the window that had the keyboard gets it back, as after a passphrase"
    );
    assert_eq!(state.windows, windows);
    assert_eq!(lock_secret_length(), 0);
    assert!(with_lock_conversation(|conversation| conversation
        .prompt
        .is_none()));
}

#[test]
fn an_unlock_with_no_conversation_running_asks_the_broker_for_nothing() {
    let mut state = locked_state();
    assert_eq!(lock_of(&state).checking, None);
    state.power.unlock_requested = true;
    let (state, action) = power_changed(state);
    assert_eq!(action, DesktopAction::None);
    assert!(!owned_generation_state(&state).locked());
}

#[test]
fn a_power_change_without_an_unlock_leaves_the_lock_screen_standing() {
    let mut state = locked_state();
    state.power.switch_user_available = true;
    let (state, action) = power_changed(state);
    assert_eq!(action, DesktopAction::None);
    assert!(owned_generation_state(&state).locked());
    assert!(state.appearance.lock_screen);
}

#[test]
fn switch_user_is_offered_only_where_a_display_manager_can_show_its_greeter() {
    release_lock_forecast();
    let state = locked_state();
    assert_eq!(
        lock_switch_user_button_at(&state),
        None,
        "a login nobody's greeter can be shown over offers no way to it"
    );
    let state = locked_with_switch_user();
    let button = lock_switch_user_button_at(&state).expect("the screen must hold the button");
    let layout = lock_layout(state.outputs[0]).expect("the prompt must fit");
    assert!(
        button.y >= layout.messages.bottom(),
        "the button stands apart from the prompt column, which does not move for it"
    );
    let unlocked = click_focus_state();
    assert_eq!(
        lock_switch_user_button_at(&unlocked),
        None,
        "and only from behind the lock screen"
    );
}

#[test]
fn switch_user_takes_a_press_only_once_it_has_stood_still() {
    let state = locked_with_switch_user();
    assert!(
        state
            .wake_after_micros
            .is_some_and(|wake| wake <= SWITCH_USER_SETTLE_MICROS),
        "the desktop wakes itself to make the button usable"
    );
    let at = switch_user_button(&state);
    let (state, action) = press_at(state, at.x, at.y);
    assert_eq!(
        action,
        DesktopAction::None,
        "a press landing as the screen comes up is not a request for the greeter"
    );
    let (state, action) = wake_with_action(state, SWITCH_USER_SETTLE_MICROS);
    assert_eq!(action, DesktopAction::None);
    assert_eq!(lock_of(&state).switch_user_settle_micros, 0);

    let layout = lock_layout(state.outputs[0]).expect("the prompt must fit");
    let beside = center_of(layout.field);
    let (state, action) = press_at(state, beside.x, beside.y);
    assert_eq!(action, DesktopAction::None);

    let (state, action) = press_at(state, at.x, at.y);
    assert_eq!(action, DesktopAction::SwitchUser);
    assert!(
        owned_generation_state(&state).locked(),
        "the login stays locked behind the greeter"
    );
    assert!(state.appearance.lock_screen);
}

#[test]
fn an_inspector_is_told_what_the_switch_user_button_is_and_whether_it_takes_a_press() {
    let mut state = locked_with_switch_user();
    state.pointer = switch_user_button(&state);
    let node = |state: &DesktopState| {
        shell_widget_inspection(state)
            .and_then(|inspection| inspection.nodes.last().cloned())
            .expect("the shell owns a locked screen")
    };
    let settling = node(&state);
    assert_eq!(settling.label, "Switch user");
    assert!(!settling.interactive);
    let (mut state, _) = wake_with_action(state, SWITCH_USER_SETTLE_MICROS);
    state.pointer = switch_user_button(&state);
    let settled = node(&state);
    assert_eq!(settled.label, "Switch user");
    assert!(settled.interactive);
}

#[test]
fn lock_keyboard_recovery_schedules_its_wake_without_switch_user() {
    release_lock_forecast();
    let mut state = locked_state();
    assert!(!state.power.switch_user_available);
    let settle = lock_of(&state).keyboard_settle_micros;
    assert!(settle > 0);
    state.wake_after_micros = None;
    let state = migrate_state(state);
    assert!(state
        .wake_after_micros
        .is_some_and(|wake| wake <= settle.max(MIN_DESKTOP_WAKE_MICROS)));
    let (state, action) = wake_with_action(state, settle);
    assert_eq!(action, DesktopAction::None);
    assert_eq!(lock_of(&state).keyboard_settle_micros, 0);
    assert!(!state.power.switch_user_available);
}

fn locked_state_with_devices() -> DesktopState {
    let state = locked_state();
    LOCK_DEVICES_IN_TESTS.with(|enabled| enabled.set(true));
    state
}

fn answered_actions(action: DesktopAction) -> Vec<DesktopAction> {
    match action {
        DesktopAction::None => Vec::new(),
        DesktopAction::Batch { actions } => actions,
        action => vec![action],
    }
}

fn event_actions(state: DesktopState, event: DesktopEvent) -> (DesktopState, Vec<DesktopAction>) {
    let (state, action) = expect_updated(answered_event(state, event));
    (state, answered_actions(action))
}

fn device_starts(actions: &[DesktopAction]) -> Vec<(SessionCredential, u64)> {
    actions
        .iter()
        .flat_map(|action| match action {
            DesktopAction::AuthenticateSession {
                attempt,
                credential,
            } if credential.is_device() => vec![(*credential, *attempt)],
            DesktopAction::Batch { actions } => device_starts(actions),
            _ => Vec::new(),
        })
        .collect()
}

fn instruction(serial: u64, text: &str, style: SessionPromptStyle) -> SessionPrompt {
    SessionPrompt {
        serial,
        style,
        text: text.to_owned(),
    }
}

fn listening_devices() -> (DesktopState, u64, u64) {
    let state = locked_state_with_devices();
    let (state, actions) = event_actions(state, DesktopEvent::Wake { elapsed_micros: 0 });
    let starts = device_starts(&actions);
    assert_eq!(
        starts.iter().map(|start| start.0).collect::<Vec<_>>(),
        [
            SessionCredential::Fingerprint,
            SessionCredential::SecurityKey
        ],
        "both devices are asked as soon as the curtain is up"
    );
    let (fingerprint, key) = (starts[0].1, starts[1].1);
    assert!(fingerprint != key && fingerprint > 1 << 62 && key > 1 << 62);
    let (state, actions) = event_actions(
        state,
        DesktopEvent::SessionAuthenticationPrompt {
            attempt: fingerprint,
            prompt: instruction(
                1,
                "Place your right index finger on the fingerprint reader",
                SessionPromptStyle::Information,
            ),
        },
    );
    assert_eq!(actions, [respond_session(fingerprint, 1, "")]);
    (state, fingerprint, key)
}

#[test]
fn a_finger_touched_beside_the_field_unlocks_and_says_so_while_it_waits() {
    let (state, fingerprint, key) = listening_devices();
    assert_eq!(
        answer_line(&state),
        "Type your password, or touch the fingerprint reader"
    );
    // The key's module ended without a word: no key, so it is not mentioned.
    let state = answer_attempt(
        state,
        key,
        AuthenticationOutcome::Faulted {
            fault: CredentialFault::Unreadable,
        },
    );
    assert!(lock_of(&state).devices.security_key.absent);
    let state = answer_attempt(state, fingerprint, AuthenticationOutcome::Accepted);
    assert!(
        !owned_generation_state(&state).locked(),
        "a matched finger unlocks exactly as the password does"
    );
}

#[test]
fn a_device_unlock_withdraws_the_password_conversation_and_the_other_device() {
    let (state, fingerprint, key) = listening_devices();
    let (state, action, _) = type_character(state, 'p');
    let DesktopAction::AuthenticateSession {
        attempt: password,
        credential: SessionCredential::Password,
    } = action
    else {
        panic!("typing still opens the password's own transaction: {action:?}");
    };
    let (state, actions) = event_actions(
        state,
        DesktopEvent::SessionAuthenticated {
            attempt: fingerprint,
            outcome: AuthenticationOutcome::Accepted,
        },
    );
    assert!(!owned_generation_state(&state).locked());
    assert_eq!(
        actions,
        [
            DesktopAction::CancelSessionAuthentication { attempt: password },
            DesktopAction::CancelSessionAuthentication { attempt: key },
        ]
    );
    assert_eq!(lock_secret_length(), 0, "the half-typed password is erased");
}

#[test]
fn a_refused_finger_retires_only_the_reader_until_the_next_lock() {
    let (state, fingerprint, _) = listening_devices();
    let (state, actions) = event_actions(
        state,
        DesktopEvent::SessionAuthenticationPrompt {
            attempt: fingerprint,
            prompt: instruction(2, "Failed to match fingerprint", SessionPromptStyle::Error),
        },
    );
    assert_eq!(
        actions.len(),
        1,
        "an error is acknowledged like an instruction"
    );
    assert_eq!(
        lock_device_messages(lock_of(&state)),
        ["Failed to match fingerprint"]
    );
    let state = answer_attempt(
        state,
        fingerprint,
        AuthenticationOutcome::Rejected {
            retry_after_micros: 1_000_000,
        },
    );
    assert!(lock_of(&state).devices.fingerprint.retired);
    assert_eq!(
        lock_device_messages(lock_of(&state)),
        ["Fingerprint not recognized. Fingerprints are not accepted until the next lock."]
    );
    // Somebody at the screen does not wear the reader down a scan at a time.
    let (mut state, action, _) = type_character(state, 'p');
    assert!(device_starts(&answered_actions(action)).is_empty());
    // Nor does a sleep raising the curtain once more: the same lock stands.
    establish_lock_curtain(&mut state);
    let (state, actions) = event_actions(state, DesktopEvent::Wake { elapsed_micros: 0 });
    let starts = device_starts(&actions);
    assert_eq!(
        starts.iter().map(|start| start.0).collect::<Vec<_>>(),
        [SessionCredential::SecurityKey]
    );
    let (state, actions) = event_actions(
        state,
        DesktopEvent::SessionAuthenticationPrompt {
            attempt: starts[0].1,
            prompt: instruction(
                1,
                "Please touch the device.",
                SessionPromptStyle::Information,
            ),
        },
    );
    assert_eq!(actions, [respond_session(starts[0].1, 1, "")]);
    assert_eq!(
        lock_device_invitation(lock_of(&state)),
        Some("Type your password, or touch your security key")
    );
    assert!(lock_of(&state).devices.fingerprint.retired);
    assert_eq!(
        lock_device_messages(lock_of(&state)),
        ["Fingerprint not recognized. Fingerprints are not accepted until the next lock."]
    );
    let (state, _) = event_actions(
        state,
        DesktopEvent::SessionAuthenticated {
            attempt: starts[0].1,
            outcome: AuthenticationOutcome::Accepted,
        },
    );
    let (state, actions) = lock_again(state);
    assert_eq!(
        device_start_kinds(&actions),
        [
            SessionCredential::Fingerprint,
            SessionCredential::SecurityKey
        ]
    );
    assert_eq!(lock_of(&state).devices.fingerprint.failed_scans, 0);
}

#[test]
fn three_failed_scans_across_a_timeout_and_a_sleep_retire_the_reader() {
    let says = |state, attempt, serial, text, style| {
        event_actions(
            state,
            DesktopEvent::SessionAuthenticationPrompt {
                attempt,
                prompt: instruction(serial, text, style),
            },
        )
    };
    let waits = |state, attempt| {
        says(
            state,
            attempt,
            1,
            "Place your right index finger on the fingerprint reader",
            SessionPromptStyle::Information,
        )
    };
    let misses = |state, attempt| {
        says(
            state,
            attempt,
            2,
            "Failed to match fingerprint",
            SessionPromptStyle::Error,
        )
    };
    let acknowledged = |attempt| [respond_session(attempt, 2, "")];
    let failed_scans = |state: &DesktopState| lock_of(state).devices.fingerprint.failed_scans;

    let (state, first, _) = listening_devices();
    let (state, actions) = misses(state, first);
    assert_eq!(actions, acknowledged(first));
    assert_eq!(failed_scans(&state), 1);
    // The reader's own timeout rests it and keeps the count.
    let state = answer_attempt(
        state,
        first,
        AuthenticationOutcome::Faulted {
            fault: CredentialFault::Unreadable,
        },
    );
    let device = lock_of(&state).devices.fingerprint;
    assert!(device.checking.is_none() && !device.absent && !device.retired);
    assert_eq!(failed_scans(&state), 1);

    let (state, action, _) = type_character(state, 'p');
    let starts = device_starts(&answered_actions(action));
    assert_eq!(starts[0].0, SessionCredential::Fingerprint);
    let second = starts[0].1;
    let (state, _) = waits(state, second);
    assert_eq!(failed_scans(&state), 1, "an instruction counts nothing");
    let (mut state, actions) = misses(state, second);
    assert_eq!(actions, acknowledged(second));
    assert_eq!(failed_scans(&state), 2);

    // A sleep raising the curtain over the standing lock keeps the count too.
    establish_lock_curtain(&mut state);
    let (state, actions) = event_actions(state, DesktopEvent::Wake { elapsed_micros: 0 });
    let starts = device_starts(&actions);
    assert_eq!(starts[0].0, SessionCredential::Fingerprint);
    let third = starts[0].1;
    assert_eq!(failed_scans(&state), 2);
    let (state, _) = waits(state, third);
    let (state, actions) = misses(state, third);
    assert_eq!(
        actions,
        [DesktopAction::CancelSessionAuthentication { attempt: third }]
    );
    let retired = lock_of(&state).devices.fingerprint;
    assert!(retired.retired && retired.checking.is_none() && !retired.listening);
    let message =
        ["Fingerprint not recognized. Fingerprints are not accepted until the next lock."];
    assert_eq!(lock_device_messages(lock_of(&state)), message);

    // The cancelled attempt's own answer changes nothing, and somebody at the
    // screen is not offered the reader again.
    let state = answer_attempt(
        state,
        third,
        AuthenticationOutcome::Faulted {
            fault: CredentialFault::Cancelled,
        },
    );
    assert_eq!(lock_of(&state).devices.fingerprint, retired);
    assert_eq!(lock_device_messages(lock_of(&state)), message);
    let (state, action, _) = type_character(state, 'p');
    assert!(device_starts(&answered_actions(action))
        .iter()
        .all(|start| start.0 != SessionCredential::Fingerprint));
    assert!(owned_generation_state(&state).locked());
}

#[test]
fn a_refused_key_stays_refused_across_sleep() {
    let (state, _, key) = listening_devices();
    let mut state = answer_attempt(
        state,
        key,
        AuthenticationOutcome::Rejected {
            retry_after_micros: 1_000_000,
        },
    );
    assert!(lock_of(&state).devices.security_key.retired);
    assert_eq!(
        lock_device_messages(lock_of(&state)),
        ["The security key was not accepted. Security keys are not accepted until the next lock."]
    );
    establish_lock_curtain(&mut state);
    let (state, actions) = event_actions(state, DesktopEvent::Wake { elapsed_micros: 0 });
    let starts = device_starts(&actions);
    assert_eq!(
        starts.iter().map(|start| start.0).collect::<Vec<_>>(),
        [SessionCredential::Fingerprint]
    );
    assert!(lock_of(&state).devices.security_key.retired);
    let state = answer_attempt(state, starts[0].1, AuthenticationOutcome::Accepted);
    assert!(
        !owned_generation_state(&state).locked(),
        "a matched finger unlocks although the key was refused"
    );
}

#[test]
fn a_reader_that_timed_out_is_asked_again_only_when_somebody_is_at_the_screen() {
    let (state, fingerprint, key) = listening_devices();
    let state = answer_attempt(
        state,
        key,
        AuthenticationOutcome::Faulted {
            fault: CredentialFault::Unreadable,
        },
    );
    let state = answer_attempt(
        state,
        fingerprint,
        AuthenticationOutcome::Faulted {
            fault: CredentialFault::Unreadable,
        },
    );
    let device = lock_of(&state).devices.fingerprint;
    assert!(device.checking.is_none() && !device.absent && !device.retired);
    assert_eq!(
        device.failed_scans, 0,
        "neither an instruction nor a timeout is a failed scan"
    );
    // Time alone asks nothing: a screen nobody is at stays quiet all night.
    let (state, actions) = event_actions(
        state,
        DesktopEvent::Wake {
            elapsed_micros: 3_600_000_000,
        },
    );
    assert!(device_starts(&actions).is_empty());
    let (state, action, _) = type_character(state, 'p');
    let starts = device_starts(&answered_actions(action));
    assert_eq!(
        starts.iter().map(|start| start.0).collect::<Vec<_>>(),
        [SessionCredential::Fingerprint],
        "the resting reader is asked again; the absent key is not"
    );
    assert!(starts[0].1 > fingerprint, "a new attempt gets a new name");
    // A keyboard-class device arriving may be a security key.
    let (_, actions) = event_actions(state, DesktopEvent::KeyboardChanged);
    assert_eq!(
        device_start_kinds(&actions),
        [SessionCredential::SecurityKey]
    );
}

#[test]
fn a_device_asking_a_question_is_withdrawn_rather_than_sharing_the_field() {
    let (state, _, key) = listening_devices();
    let (state, actions) = event_actions(
        state,
        DesktopEvent::SessionAuthenticationPrompt {
            attempt: key,
            prompt: instruction(1, "Enter PIN for your key:", SessionPromptStyle::Masked),
        },
    );
    assert_eq!(
        actions,
        [DesktopAction::CancelSessionAuthentication { attempt: key }]
    );
    let device = lock_of(&state).devices.security_key;
    assert!(device.checking.is_none() && device.absent);
    assert!(
        with_lock_conversation(|conversation| conversation.prompt.is_none()),
        "the field never takes a device's question"
    );
}

#[test]
fn a_deferred_device_waits_out_the_brokers_floor_and_then_asks_again() {
    let state = locked_state_with_devices();
    let (state, actions) = event_actions(state, DesktopEvent::Wake { elapsed_micros: 0 });
    let starts = device_starts(&actions);
    let state = answer_attempt(
        state,
        starts[0].1,
        AuthenticationOutcome::Deferred {
            retry_after_micros: 2_000_000,
        },
    );
    assert_eq!(
        lock_of(&state).devices.fingerprint.cooldown_micros,
        2_000_000
    );
    let (state, actions) = event_actions(
        state,
        DesktopEvent::Wake {
            elapsed_micros: 1_000_000,
        },
    );
    assert!(device_starts(&actions).is_empty());
    let (_, actions) = event_actions(
        state,
        DesktopEvent::Wake {
            elapsed_micros: 1_000_000,
        },
    );
    assert_eq!(device_starts(&actions)[0].0, SessionCredential::Fingerprint);
}

#[test]
fn a_device_attempt_inherited_from_a_replaced_generation_is_forgotten_and_asked_again() {
    let (state, fingerprint, _) = listening_devices();
    // A replacement process holds none of the conversation its state names.
    forget_lock_device_talk();
    let mut state = state;
    settle_lock(&mut state);
    let lock = lock_of(&state);
    assert!(lock.devices.fingerprint.checking.is_none());
    assert!(lock.devices.armed);
    // Nor does it hold the watch over USB arrivals that began with the
    // curtain, so it cannot say whether the reader was swapped before it
    // started: the reader is left out of this lock, without a word.
    assert!(lock.devices.fingerprint.absent);
    assert!(lock_device_messages(lock).is_empty());
    // Its late answer, when the broker gives one, unlocks nothing; the same
    // request asks the key afresh, under a new name.
    let (state, actions) = event_actions(
        state,
        DesktopEvent::SessionAuthenticated {
            attempt: fingerprint,
            outcome: AuthenticationOutcome::Accepted,
        },
    );
    assert!(owned_generation_state(&state).locked());
    let starts = device_starts(&actions);
    assert_eq!(starts.len(), actions.len());
    assert_eq!(
        starts.iter().map(|start| start.0).collect::<Vec<_>>(),
        [SessionCredential::SecurityKey]
    );
    assert!(starts.iter().all(|(_, attempt)| *attempt > fingerprint));
}

/// What a restore makes of a lock the broker requires but the restored state
/// does not carry, answered by the broker's adoption of the curtain.
fn restored_over_required_lock(mut state: DesktopState) -> DesktopState {
    LOCK_DEVICES_IN_TESTS.with(|enabled| enabled.set(true));
    forget_lock_device_talk();
    state.generation_state = PrivateState::default();
    state.power.lock_required = true;
    let mut state = restore_state(state);
    assert!(owned_generation_state(&state).locked());
    // The broker stops requiring the lock once it adopts the curtain.
    state.power.lock_required = false;
    state
}

#[test]
fn a_lock_restored_without_its_state_is_taken_over_and_never_asks_the_reader() {
    // Covers both crash recovery while locked and SeedDesk restart while locked: neither saw the
    // curtain rise or holds the USB watch, so neither trusts the fingerprint reader.
    for after_failure in [true, false] {
        let before = if after_failure {
            locked_state_with_devices()
        } else {
            click_focus_state()
        };
        let state = restored_over_required_lock(before);
        let lock = lock_of(&state);
        assert!(lock.devices.fingerprint.absent);
        assert!(
            lock_device_messages(lock).is_empty(),
            "nothing is said about it"
        );
        let (state, actions) = event_actions(state, DesktopEvent::Wake { elapsed_micros: 0 });
        assert_eq!(
            device_start_kinds(&actions),
            [SessionCredential::SecurityKey],
            "only the security key is asked beside the password"
        );
        let (_, action, _) = type_character(state, 'p');
        assert!(device_starts(&answered_actions(action))
            .iter()
            .all(|start| start.0 != SessionCredential::Fingerprint));
    }
}

#[test]
fn a_lock_the_broker_requires_of_a_running_desktop_watches_and_asks_the_reader() {
    // The same request in a process that was already the desktop is a lock
    // it raises itself, and it watches from the moment the curtain is up.
    let mut state = click_focus_state();
    LOCK_DEVICES_IN_TESTS.with(|enabled| enabled.set(true));
    state.power.lock_required = true;
    let (state, actions) = event_actions(state, DesktopEvent::Wake { elapsed_micros: 0 });
    assert!(owned_generation_state(&state).locked());
    assert!(device_starts(&actions)
        .iter()
        .any(|start| start.0 == SessionCredential::Fingerprint));
    assert!(!lock_of(&state).devices.fingerprint.absent);
}

const USB_ARRIVAL_MESSAGE: &str = "A USB device was connected while the screen was locked, so fingerprints are not accepted until the next lock.";

fn usb_device_arrives() {
    TEST_USB_ARRIVED.with(|arrived| arrived.set(true));
}

fn lock_again(state: DesktopState) -> (DesktopState, Vec<DesktopAction>) {
    assert!(!owned_generation_state(&state).locked());
    let state = open_menu(state);
    let position = menu_footer_center("Lock");
    let (state, action) = press_at(state, position.x, position.y);
    assert!(owned_generation_state(&state).locked());
    (state, answered_actions(action))
}

#[test]
fn a_usb_device_arriving_while_locked_withdraws_the_reader_until_the_next_lock() {
    let (state, fingerprint, _) = listening_devices();
    usb_device_arrives();
    let (state, actions) = event_actions(state, DesktopEvent::Wake { elapsed_micros: 0 });
    assert_eq!(
        actions,
        [DesktopAction::CancelSessionAuthentication {
            attempt: fingerprint
        }],
        "the running reader attempt is withdrawn at once"
    );
    let lock = lock_of(&state);
    assert!(lock.devices.fingerprint.distrusted);
    assert!(lock.devices.fingerprint.checking.is_none());
    assert_eq!(lock_device_invitation(lock), None);
    assert_eq!(lock_device_messages(lock), [USB_ARRIVAL_MESSAGE]);
    // The withdrawn attempt's own answer changes nothing.
    let state = answer_attempt(
        state,
        fingerprint,
        AuthenticationOutcome::Faulted {
            fault: CredentialFault::Cancelled,
        },
    );
    assert!(owned_generation_state(&state).locked());
    // Somebody at the screen is not offered the reader again, and a
    // sleep raising the curtain once more does not forget what arrived.
    let (mut state, action, _) = type_character(state, 'p');
    assert!(device_starts(&answered_actions(action)).is_empty());
    establish_lock_curtain(&mut state);
    let (state, actions) = event_actions(state, DesktopEvent::Wake { elapsed_micros: 0 });
    assert!(lock_of(&state).devices.fingerprint.distrusted);
    assert_eq!(
        device_start_kinds(&actions),
        [SessionCredential::SecurityKey]
    );
    let key = device_starts(&actions)[0].1;
    assert!(key > fingerprint);
    let (state, _) = event_actions(
        state,
        DesktopEvent::SessionAuthenticated {
            attempt: key,
            outcome: AuthenticationOutcome::Accepted,
        },
    );
    let (_, actions) = lock_again(state);
    assert_eq!(
        device_start_kinds(&actions),
        [
            SessionCredential::Fingerprint,
            SessionCredential::SecurityKey
        ]
    );
}

#[test]
fn a_match_answered_after_a_usb_arrival_does_not_unlock() {
    let (state, fingerprint, _) = listening_devices();
    // The device arrived, and its match came back, before any request read
    // the arrival: the verdict reads every announcement before believing it.
    usb_device_arrives();
    let state = answer_attempt(state, fingerprint, AuthenticationOutcome::Accepted);
    assert!(
        owned_generation_state(&state).locked(),
        "a match from a reader that may have been swapped unlocks nothing"
    );
    let lock = lock_of(&state);
    assert!(lock.devices.fingerprint.distrusted);
    assert_eq!(lock_device_messages(lock), [USB_ARRIVAL_MESSAGE]);
}

#[test]
fn a_quiet_watch_keeps_the_reader_and_is_read_at_least_once_a_minute() {
    let (state, ..) = listening_devices();
    let (state, actions) = event_actions(state, DesktopEvent::Wake { elapsed_micros: 0 });
    assert!(actions.is_empty(), "nothing arrived: {actions:?}");
    assert!(
        state
            .wake_after_micros
            .is_some_and(|wake| wake <= 60_000_000),
        "an unread watch would overflow into a false arrival overnight"
    );
    // A sleep raising the curtain again keeps the lock's own watch rather than
    // starting a new one after whatever arrived in between.
    TEST_USB_WATCH_OPENS.with(|opens| opens.set(false));
    let mut state = state;
    establish_lock_curtain(&mut state);
    let (state, actions) = event_actions(state, DesktopEvent::Wake { elapsed_micros: 0 });
    assert_eq!(device_starts(&actions)[0].0, SessionCredential::Fingerprint);
    let (state, _) = event_actions(
        state,
        DesktopEvent::SessionAuthenticated {
            attempt: device_starts(&actions)[0].1,
            outcome: AuthenticationOutcome::Accepted,
        },
    );
    assert!(!owned_generation_state(&state).locked());
}

#[test]
fn a_lock_that_cannot_watch_for_usb_arrivals_never_asks_the_reader() {
    TEST_USB_WATCH_OPENS.with(|opens| opens.set(false));
    let state = locked_state_with_devices();
    let (state, actions) = event_actions(state, DesktopEvent::Wake { elapsed_micros: 0 });
    assert_eq!(
        device_start_kinds(&actions),
        [SessionCredential::SecurityKey]
    );
    let lock = lock_of(&state);
    assert!(lock.devices.fingerprint.absent);
    assert!(lock_device_messages(lock).is_empty());
}
