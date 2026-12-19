/// One key held down, reported the way the broker reports one: a press,
/// with nothing arriving at all for as long as it stays down.
fn hold(state: DesktopState, evdev_code: u32, text: Option<char>) -> DesktopState {
    let mut press = key_press(evdev_code);
    press.text = text;
    let (state, action, consumed) = key_event(state, press);
    assert_eq!(action, DesktopAction::None, "a field starts nothing itself");
    assert!(
        consumed,
        "a key a field of this shell's took is the shell's"
    );
    state
}

/// That same key let go — which the broker reports even though it kept the
/// release from every client, because it is the whole of what says the key
/// is no longer being held.
fn let_go(state: DesktopState, evdev_code: u32) -> DesktopState {
    key_event(state, key_press(evdev_code).released()).0
}

fn wake_as_asked(state: DesktopState) -> DesktopState {
    let asked = state
        .wake_after_micros
        .expect("a held key must be asking to be woken");
    wake(state, asked)
}

fn repeat_delay_micros() -> u64 {
    desktop_key_repeat_schedule()
        .expect("this desktop enables key repeat")
        .delay_micros
}

fn repeat_interval_micros() -> u64 {
    desktop_key_repeat_schedule()
        .expect("this desktop enables key repeat")
        .interval_micros
}

/// Shell-drawn fields must repeat on the broker's announced schedule—the same schedule clients
/// use—so key repeat is indistinguishable across processes.
#[test]
fn a_held_key_repeats_on_the_schedule_the_broker_announces() {
    let schedule = desktop_key_repeat_schedule().expect("this desktop enables key repeat");
    assert!(
        (MIN_DESKTOP_WAKE_MICROS..=MAX_DESKTOP_WAKE_MICROS).contains(&schedule.delay_micros)
            && (MIN_DESKTOP_WAKE_MICROS..=MAX_DESKTOP_WAKE_MICROS)
                .contains(&schedule.interval_micros),
        "the repeat schedule must be one the broker honours"
    );
    assert_eq!(desktop_policy().keyboard.repeat, DESKTOP_KEY_REPEAT_POLICY);
    assert_eq!(schedule.delay_micros, 600_000);
    assert_eq!(schedule.interval_micros, 40_000);
}

/// Guards against host-load flakiness: if the keyboard clock followed machine time instead of the
/// deterministic harness clock, a busy machine could cross a half-second boundary between steps.
#[test]
fn the_keyboard_clock_stands_still_however_long_a_test_takes() {
    let start = seeddesk_core::clock::behaviour();
    let later = start + Duration::from_secs(5);

    let held = Cell::new(None);
    assert_eq!(held_keyboard_reading(&held, start, true), start);
    assert_eq!(
        held_keyboard_reading(&held, later, true),
        start,
        "the machine's clock moving on must not move the keyboard's"
    );
    held.set(Some(start + BAR_SETTLE));
    assert_eq!(
        held_keyboard_reading(&held, later, true),
        start + BAR_SETTLE
    );

    let harness = Cell::new(None);
    assert_eq!(held_keyboard_reading(&harness, start, false), start);
    assert_eq!(
        held_keyboard_reading(&harness, later, false),
        later,
        "a harness clock the test advanced moves the keyboard with it"
    );
}

#[test]
fn a_disabled_repeat_policy_starts_no_shell_repeat() {
    let state = tap_super(click_focus_state());
    let mut state = type_query(state, "ab");
    update_persistent_state(&mut state, |persistent| {
        persistent.key_repeat = Some(KeyRepeatPolicy::Disabled);
    });
    // The session already types on that choice: the broker was told when it
    // was made, so the key below asks it for nothing.
    forget_keyboard_asked_for();
    assert!(matches!(
        settle_keyboard(&state),
        DesktopAction::ConfigureKeyboard { .. }
    ));
    let (state, action, consumed) = key_event(state, key_press(BACKSPACE_EVDEV_CODE));
    assert!(consumed, "the menu still answers the press itself");
    assert_eq!(action, DesktopAction::None);
    assert_eq!(menu_session().query(), "a");
    assert_eq!(
        state.wake_after_micros, None,
        "a disabled declaration must start no generation wake-up"
    );
    reset_menu_session();
}

#[test]
fn only_a_key_worth_holding_down_repeats() {
    let key = |evdev_code, text| {
        let mut press = key_press(evdev_code);
        press.text = text;
        press
    };
    assert!(key_repeats(key(BACKSPACE_EVDEV_CODE, None)));
    assert!(key_repeats(key(UP_EVDEV_CODE, None)));
    assert!(key_repeats(key(DOWN_EVDEV_CODE, None)));
    assert!(key_repeats(key(PAGE_UP_EVDEV_CODE, None)));
    assert!(key_repeats(key(PAGE_DOWN_EVDEV_CODE, None)));
    assert!(key_repeats(key(30, Some('a'))));
    assert!(key_repeats(key(SPACE_EVDEV_CODE, Some(' '))));
    assert!(!key_repeats(key(RETURN_EVDEV_CODE, None)));
    assert!(!key_repeats(key(KEYPAD_ENTER_EVDEV_CODE, None)));
    assert!(!key_repeats(key(ESCAPE_EVDEV_CODE, None)));
    assert!(!key_repeats(key(TAB_EVDEV_CODE, None)));
    assert!(!key_repeats(key(LEFT_SUPER_EVDEV_CODE, None)));
    assert!(
        !key_repeats(key(HOME_EVDEV_CODE, None)) && !key_repeats(key(END_EVDEV_CODE, None)),
        "a key that goes to an end has nowhere left to go the second time"
    );
}

#[test]
fn a_held_backspace_keeps_erasing_the_menu_s_query() {
    // Open via Super rather than clicking Menu so pointer hover over Menu does not request its own
    // wake-up.
    let state = tap_super(click_focus_state());
    let everything = listed_names();
    let state = type_query(state, "terminal");
    assert_ne!(
        listed_names(),
        everything,
        "the fixture must be one where the query really narrows the list"
    );
    assert_eq!(
        state.wake_after_micros, None,
        "a key typed and let go asks for nothing; only a key still down does"
    );

    let mut state = hold(state, BACKSPACE_EVDEV_CODE, None);
    assert_eq!(
        menu_session().query(),
        "termina",
        "the press itself erases exactly one character, as it always did"
    );
    assert_eq!(
        state.wake_after_micros,
        Some(repeat_delay_micros()),
        "a key still held down asks to be woken when its first repetition falls due"
    );

    state = wake_as_asked(state);
    assert_eq!(menu_session().query(), "termin", "the delay is over");
    assert_eq!(
        state.wake_after_micros,
        Some(repeat_interval_micros()),
        "and the ones after it come at the announced rate"
    );
    while !menu_session().query().is_empty() {
        state = wake_as_asked(state);
    }

    assert_eq!(
        listed_names(),
        everything,
        "erasing the query by holding Backspace must leave the menu it opened on"
    );
    reset_menu_session();
}

/// A key let go stops repeating, and stops costing the broker a round trip.
/// The release is the only thing that says so — the broker keeps it from
/// every client, and reports it here for exactly this reason.
#[test]
fn letting_the_key_go_ends_the_repeat() {
    let state = tap_super(click_focus_state());
    let state = type_query(state, "terminal");
    let state = hold(state, BACKSPACE_EVDEV_CODE, None);
    let state = wake_as_asked(state);
    let state = wake_as_asked(state);
    let erased = menu_session().query().to_owned();

    let state = let_go(state, BACKSPACE_EVDEV_CODE);
    assert_eq!(
        state.wake_after_micros, None,
        "a key nobody is holding must cost the broker's event loop nothing"
    );
    let state = wake(state, repeat_interval_micros() * 4);
    assert_eq!(
        menu_session().query(),
        erased,
        "a key that was let go must erase nothing more"
    );
    assert_eq!(state.wake_after_micros, None);
    reset_menu_session();
}

/// One key repeats at a time, and it is the last one pressed. Letting go of
/// something else — the Shift a capital was typed with, a key pressed
/// before this one — leaves the key being held repeating.
#[test]
fn the_key_being_held_is_the_last_one_pressed() {
    let state = tap_super(click_focus_state());
    let state = hold(state, TYPING_EVDEV_CODE, Some('a'));
    let state = hold(state, BACKSPACE_EVDEV_CODE, None);
    assert_eq!(menu_session().query(), "", "the press itself erased the a");
    let state = let_go(state, TYPING_EVDEV_CODE);
    assert_eq!(
        state.wake_after_micros,
        Some(repeat_delay_micros()),
        "letting some other key go leaves this one held"
    );
    // Tab steps the menu's rail and is held down here rather than let go,
    // so the only thing that can have stopped the wake-ups is the repeat
    // the key before it started.
    let state = hold(state, TAB_EVDEV_CODE, None);
    assert_eq!(
        state.wake_after_micros, None,
        "pressing another key ends the repeat the one before it started"
    );
    reset_menu_session();
}

#[test]
fn a_menu_closed_under_a_held_key_stops_repeating() {
    let state = tap_super(click_focus_state());
    let state = type_query(state, "terminal");
    let state = hold(state, BACKSPACE_EVDEV_CODE, None);
    // Put away with the pointer, well clear of both the panel and the Menu
    // button, so nothing at all is left holding the keyboard's key but the
    // finger on it.
    let (state, action) = press_at(state, 700.0, 40.0);
    assert_eq!(action, DesktopAction::None);
    assert!(
        open_menu_output(&state).is_none(),
        "the menu must be closed"
    );

    let state = wake(state, repeat_delay_micros());
    assert_eq!(
        state.wake_after_micros, None,
        "a key with nothing left to repeat in must stop asking to be woken"
    );
    reset_menu_session();
}

/// Isolation guard: locking the session while holding a key in the menu search field must not
/// repeat characters into the lock-screen passphrase.
#[test]
fn a_repeat_never_follows_the_keyboard_into_another_field() {
    let state = tap_super(click_focus_state());
    let state = hold(state, TYPING_EVDEV_CODE, Some('a'));
    assert_eq!(menu_session().query(), "a");
    clear_lock_secret();
    let position = menu_footer_center("Lock");
    let (state, action) = press_at(state, position.x, position.y);
    assert_eq!(action, DesktopAction::None);
    assert!(
        owned_generation_state(&state).locked(),
        "the session must lock"
    );

    let state = wake(state, repeat_delay_micros() * 4);
    assert_eq!(
        owned_generation_state(&state)
            .lock
            .expect("the screen must stand")
            .typed,
        0,
        "a key held before the screen went up must type nothing into its field"
    );
    assert_eq!(
        state.wake_after_micros, None,
        "and must stop costing the broker a round trip"
    );
    clear_lock_secret();
    reset_menu_session();
}

/// Holding a shortcut is not holding a key down at a field. A held Super+Q
/// that repeated would open a terminal every fortieth of a second.
#[test]
fn a_shortcut_never_repeats() {
    let catalog = hold_catalog(vec![catalog_app(SEEDTERM_APPLICATION_ID, 940, 620)]);
    let (state, action, consumed) = catalog_super_key(&catalog, TERMINAL_EVDEV_CODE);
    assert!(consumed, "Super+Q is the desktop's");
    assert!(
        matches!(action, DesktopAction::LaunchApplication { .. }),
        "Super+Q starts a terminal: {action:?}"
    );
    // The one wake-up standing is the waiting frame's own slow one. A repeat
    // would be asking at the repeat schedule's pace instead.
    assert_eq!(
        state.wake_after_micros,
        Some(LAUNCH_PLACEHOLDER_FRAME_MICROS),
        "a shortcut is not something anybody holds down"
    );
    let state = wake(state, repeat_delay_micros() * 4);
    assert_eq!(
        state.wake_after_micros,
        Some(LAUNCH_PLACEHOLDER_FRAME_MICROS)
    );
    assert_eq!(
        generation_state(&state).launches.waiting.len(),
        1,
        "and no second terminal was asked for while the key stayed down"
    );
}

#[test]
fn a_held_backspace_keeps_erasing_the_passphrase() {
    let state = locked_state();
    let keyboard_settle = lock_of(&state).keyboard_settle_micros;
    let state = wake(state, keyboard_settle);
    let state = type_passphrase(state, "passphrase");
    let typed = |state: &DesktopState| {
        generation_state(state)
            .lock
            .expect("the screen must still stand")
            .typed
    };
    assert_eq!(typed(&state), 10);

    let mut state = hold(state, BACKSPACE_EVDEV_CODE, None);
    assert_eq!(typed(&state), 9, "the press itself erases one character");
    assert_eq!(state.wake_after_micros, Some(repeat_delay_micros()));
    while typed(&state) > 0 {
        state = wake_as_asked(state);
    }
    assert_eq!(
        state.wake_after_micros,
        Some(repeat_interval_micros()),
        "an emptied field is still being typed into: the key is still down"
    );
    let state = let_go(state, BACKSPACE_EVDEV_CODE);
    assert_eq!(
        state.wake_after_micros, None,
        "and letting it go stops costing the broker anything"
    );
    assert!(
        owned_generation_state(&state).locked(),
        "erasing a passphrase must not unlock anything"
    );
    clear_lock_secret();
    reset_menu_session();
}

/// Models aim_desktop_wake/deliver_desktop_wake without catch_up_desktop_wake, separating run-start
/// elapsed time from key-hold duration to expose worst-case wake stretches.
struct BrokerWakes {
    /// Where the clock stands, in microseconds from the first keystroke.
    now: u64,
    /// Where the run of wake-ups is measured from, while one is pending.
    measured_from: Option<u64>,
    deadline: Option<u64>,
    /// What this desktop's monotonic clock read when `now` was zero.
    began: Instant,
    /// The longest stretch any wake-up delivered here stated, which is
    /// what says a test really did drive the case it means to.
    longest_stated: u64,
}

impl BrokerWakes {
    fn new() -> Self {
        Self {
            now: 0,
            measured_from: None,
            deadline: None,
            began: fixed_keyboard_clock(),
            longest_stated: 0,
        }
    }

    fn key(&mut self, state: DesktopState, at: u64, key: KeyPress) -> DesktopState {
        let state = self.run_to(state, at);
        let (state, action, consumed) = key_event(state, key);
        assert_eq!(action, DesktopAction::None, "a field starts nothing itself");
        assert_eq!(
            consumed,
            key.state == ShortcutKeyState::Pressed,
            "the lock screen takes every press and lets every release travel \
             on, so that nothing behind it is left holding a key"
        );
        self.aim(&state);
        state
    }

    /// Advances to `at` and delivers due wake-ups reporting time elapsed in the wake-up run
    /// (matching the broker timer), not how long the latest caller waited.
    fn run_to(&mut self, state: DesktopState, at: u64) -> DesktopState {
        let mut state = state;
        while let Some(deadline) = self.deadline.filter(|deadline| *deadline <= at) {
            let measured_from = self
                .measured_from
                .expect("a pending wake-up belongs to a run of them");
            let stated = deadline - measured_from;
            self.longest_stated = self.longest_stated.max(stated);
            self.stand_at(deadline);
            self.deadline = None;
            self.measured_from = Some(deadline);
            state = send_event(
                state,
                DesktopEvent::Wake {
                    elapsed_micros: stated,
                },
            )
            .0;
            self.aim(&state);
        }
        self.stand_at(at);
        state
    }

    fn stand_at(&mut self, at: u64) {
        self.now = at;
        fix_keyboard_clock(self.began + Duration::from_micros(at));
    }

    fn aim(&mut self, state: &DesktopState) {
        let Some(micros) = state.wake_after_micros else {
            // Nothing is waiting on time any more, so the run ends here
            // and the next one is measured from wherever it begins.
            self.deadline = None;
            self.measured_from = None;
            return;
        };
        let deadline = self.now + micros;
        if self.deadline.is_none_or(|pending| pending > deadline) {
            self.deadline = Some(deadline);
        }
        self.measured_from.get_or_insert(self.now);
    }
}

/// Overlapping keystrokes keep one broker wake-up run alive from the first keystroke, so its fired
/// timestamp must not be read as the current key's hold duration (which produces phantom duplicate
/// passphrase characters).
#[test]
fn a_passphrase_typed_quickly_holds_each_character_once() {
    /// How long apart the letters go down: about ten a second, which is
    /// ordinary typing and far short of the repeat delay.
    const PRESS_INTERVAL: u64 = 90_000;
    /// How long each is held. Longer than the interval above, so the next
    /// letter is down before the last comes up and the keyboard is never
    /// empty — the case where nothing ends the run of wake-ups.
    const HOLD: u64 = 110_000;
    /// Two keys struck in turn, because consecutive letters of anything
    /// are different keys, and one key cannot go down twice without coming
    /// up in between.
    const KEYS: [(u32, char); 2] = [(TYPING_EVDEV_CODE, 'a'), (48, 'b')];

    let state = locked_state();
    let keyboard_settle = lock_of(&state).keyboard_settle_micros;
    let state = password_prompt_state(wake(state, keyboard_settle));
    let mut wakes = BrokerWakes::new();
    let mut typed = String::new();
    let mut struck: Vec<(u64, u32, Option<char>, ShortcutKeyState)> = Vec::new();
    for index in 0..12u64 {
        let (evdev_code, character) = KEYS[usize::try_from(index % 2).expect("0 or 1 fits")];
        typed.push(character);
        let at = index * PRESS_INTERVAL;
        struck.push((at, evdev_code, Some(character), ShortcutKeyState::Pressed));
        struck.push((at + HOLD, evdev_code, None, ShortcutKeyState::Released));
    }
    struck.sort_by_key(|(at, ..)| *at);

    let mut state = state;
    let mut first = true;
    for (at, evdev_code, text, key_state) in struck {
        let mut press = key_press(evdev_code).key_state(key_state);
        press.text = text;
        state = wakes.key(state, at, press);
        if std::mem::take(&mut first) {
            assert_eq!(
                state.wake_after_micros,
                Some(repeat_delay_micros()),
                "the first letter's own repeat must be the only thing waiting \
                 on time, or this is not the case being driven"
            );
        }
    }
    // Well past the last release, so a repetition that was merely late
    // rather than never coming would still land here.
    let state = wakes.run_to(state, PRESS_INTERVAL * 12 + repeat_delay_micros() * 4);

    assert!(
        wakes.longest_stated >= repeat_delay_micros(),
        "the run of wake-ups must really have outlived a repeat delay, or \
         nothing was proved: the longest one stated {} us",
        wakes.longest_stated
    );
    assert_eq!(
        owned_generation_state(&state)
            .lock
            .expect("the screen must still stand")
            .typed,
        typed.chars().count(),
        "the field must stand at one dot for each letter that was typed"
    );
    assert_eq!(
        take_lock_secret().unwrap().as_str(),
        typed,
        "and hold exactly those letters, each of them once"
    );
    clear_lock_secret();
    reset_menu_session();
}

#[test]
fn the_menu_opens_on_everything_however_the_last_one_was_left() {
    let state = open_menu(click_focus_state());
    let state = type_query(state, "term");
    update_menu_session(|session| session.filter = MenuFilter::Own);
    let button = menu_button_rect(shell(output()));
    let (state, _) = press_at(state, f64::from(button.x) + 2.0, f64::from(button.y) + 2.0);
    assert!(open_menu_output(&state).is_none());
    let state = open_menu(state);
    assert_eq!(menu_session(), MenuSession::default());
    assert!(open_menu_output(&state).is_some());
}

/// One installed program is started through the single registry entry the
/// broker holds for all of them, carrying the command line its own desktop
/// entry states.
#[test]
fn an_installed_program_is_started_with_the_command_line_its_entry_states() {
    let mut application = test_installed_app(
        "Reader",
        "org.example.Reader",
        &["/usr/bin/reader", "--open", "a file with spaces"],
    );
    application.detail = "Read documents".to_owned();
    application.icon = "reader".to_owned();
    application.categories = vec!["Office".to_owned()];
    application.search = "reader read documents".to_owned();
    let action = launch_desktop_entry(&mut desk_state(), &application, shell(output()));
    let launch = expect_launch(&action);
    assert_eq!(launch.image_declaration, None);
    assert_eq!(launch.required_executable, None);
    assert_eq!(launch.launch_context, 0);
    assert!(!launch.clipboard_without_focus);
    assert!(!launch.desktop_tools);
    assert_eq!(launch.application_id, DESKTOP_ENTRY_APPLICATION_ID);
    assert_eq!(
        launch.activation_target,
        LaunchActivationTarget::ApplicationId {
            app_id: "org.example.Reader".to_owned()
        }
    );
    assert_eq!(launch.activation_source, LaunchActivationSource::Desktop);
    // The rectangle is where the window goes and what it falls back to;
    // how large the program wants to be is the program's own answer.
    assert_eq!(
        launch.rectangle,
        centered_in_work_area(shell(output()), OPENED_WINDOW_WIDTH, OPENED_WINDOW_HEIGHT)
    );
    assert_eq!(
        launch.size,
        LaunchSize::Program,
        "this desktop has no opinion about how large an installed program is"
    );
    assert_eq!(
        String::from_utf8(launch.parameters[DESKTOP_ENTRY_COMMAND_PARAMETER].clone()).unwrap(),
        "exec '/usr/bin/reader' '--open' 'a file with spaces'"
    );
    let spec = application_spec(DESKTOP_ENTRY_APPLICATION_ID)
        .expect("the registry declares the launch every installed program uses");
    validate_launch_parameters(&spec, launch.parameters)
        .expect("the broker must accept the launch this desktop offers");
}

/// Desktop actions launch from the installed entry via the generic installed-program registry (not
/// via an open window), using the same argument quoting as the main launch.
#[test]
fn an_installed_program_action_starts_the_command_its_entry_declares() {
    let action = program::ApplicationAction {
        identifier: "new-window".to_owned(),
        name: "New Window".to_owned(),
        command: vec![
            "/usr/bin/reader".to_owned(),
            "--new-window".to_owned(),
            "a file with spaces".to_owned(),
        ],
        desktop_id: "org.example.Reader".to_owned(),
        dbus_name: None,
        terminal: false,
        directory: None,
    };
    let launched = launch_desktop_entry_action(&action, shell(output()));
    let launch = expect_launch(&launched);
    assert_eq!(launch.launch_context, 0);
    assert_eq!(launch.application_id, DESKTOP_ENTRY_APPLICATION_ID);
    assert_eq!(launch.size, LaunchSize::Program);
    assert_eq!(
        String::from_utf8(launch.parameters[DESKTOP_ENTRY_COMMAND_PARAMETER].clone()).unwrap(),
        "exec '/usr/bin/reader' '--new-window' 'a file with spaces'"
    );
}

#[test]
fn a_dbus_activatable_entry_uses_the_standard_application_call_route() {
    let mut application = test_installed_app("Reader", "org.example.Reader", &[]);
    application.detail = "Read documents".to_owned();
    application.icon = "reader".to_owned();
    application.categories = vec!["Office".to_owned()];
    application.search = "reader read documents".to_owned();
    application.dbus_name = Some("org.example.Reader".to_owned());
    let launched = launch_desktop_entry(&mut desk_state(), &application, shell(output()));
    let launch = expect_launch(&launched);
    assert_eq!(launch.application_id, DESKTOP_ENTRY_DBUS_APPLICATION_ID);
    assert_eq!(
        *launch.parameters,
        expected_launch_parameters(BTreeMap::from([(
            DESKTOP_ENTRY_DBUS_NAME_PARAMETER.to_owned(),
            b"org.example.Reader".to_vec(),
        )]))
    );
    validate_launch_parameters(
        &application_spec(DESKTOP_ENTRY_DBUS_APPLICATION_ID).unwrap(),
        launch.parameters,
    )
    .unwrap();
}

#[test]
fn a_dbus_desktop_action_uses_activate_action_with_its_declared_identity() {
    let action = program::ApplicationAction {
        identifier: "new-window".to_owned(),
        name: "New Window".to_owned(),
        command: Vec::new(),
        desktop_id: "org.example.Reader".to_owned(),
        dbus_name: Some("org.example.Reader".to_owned()),
        terminal: false,
        directory: None,
    };
    let launched = launch_desktop_entry_action(&action, shell(output()));
    let launch = expect_launch(&launched);
    assert_eq!(launch.application_id, DESKTOP_ENTRY_DBUS_APPLICATION_ID);
    assert_eq!(
        *launch.parameters,
        expected_launch_parameters(BTreeMap::from([
            (
                DESKTOP_ENTRY_DBUS_NAME_PARAMETER.to_owned(),
                b"org.example.Reader".to_vec(),
            ),
            (
                DESKTOP_ENTRY_DBUS_ACTION_PARAMETER.to_owned(),
                b"new-window".to_vec(),
            ),
        ]))
    );
}

/// A standard action asking for a terminal takes the same structured route as
/// an entry's main command; a client-supplied program identity never selects a
/// hidden compatibility recipe.
#[test]
fn a_terminal_desktop_action_uses_seedterms_structured_argv() {
    let mut seedterm = catalog_app(SEEDTERM_APPLICATION_ID, 940, 620);
    seedterm.command_argv = true;
    seedterm.xwayland = true;
    let _catalog = hold_catalog(vec![seedterm]);
    let action = program::ApplicationAction {
        identifier: "new-window".to_owned(),
        name: "New Window".to_owned(),
        command: vec!["/usr/bin/tool".to_owned(), "one argument".to_owned()],
        desktop_id: "terminal-tool".to_owned(),
        dbus_name: None,
        terminal: true,
        directory: None,
    };
    let launched = launch_program_action(
        &PinnedProgram::Declared("old-terminal".to_owned()),
        &action,
        shell(output()),
    );
    let launch = expect_launch(&launched);
    assert_eq!(launch.launch_context, 0);
    assert_eq!(launch.application_id, SEEDTERM_APPLICATION_ID);
    assert_eq!(
        serde_json::from_slice::<Vec<String>>(
            &launch.parameters[REPOSITORY_APP_COMMAND_ARGV_PARAMETER]
        )
        .unwrap(),
        action.command
    );
}

fn focus_timer_catalog_app() -> CatalogApplication {
    CatalogApplication {
        repository: Some("garden".to_owned()),
        title: "Focus Timer".to_owned(),
        description: "Count down one work block".to_owned(),
        keywords: vec!["pomodoro".to_owned()],
        ..catalog_app("focus-timer", 640, 480)
    }
}

#[test]
fn a_repository_app_is_started_directly_by_its_catalog_identity() {
    let application = focus_timer_catalog_app();
    let launched = launch_catalog_application(&application, shell(output()));
    let launch = expect_launch(&launched);
    assert_eq!(launch.launch_context, 0);
    assert_eq!(launch.application_id, "focus-timer");
    assert_eq!(
        launch.rectangle,
        centered_in_work_area(shell(output()), 640, 480)
    );
    assert_eq!(
        launch.size,
        LaunchSize::Desktop,
        "an app that declared its own size in its manifest is started at it"
    );
    assert_eq!(
        launch
            .parameters
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        vec!["locale-preferences"]
    );
}

#[test]
fn a_restored_repository_catalog_drives_later_requests_without_repeating_its_bytes() {
    let catalog = RepositoryCatalog {
        schema: seeddesk_core::desktop_protocol::REPOSITORY_CATALOG_SCHEMA,
        build_id: "catalog-build".to_owned(),
        applications: vec![focus_timer_catalog_app()],
    };
    let identity = repository_catalog_identity(&catalog);
    let mut state = click_focus_state();
    state.repository_catalog_id.clone_from(&identity);
    let state = expect_restored(handle_request(
        BrokerRequest::Restore {
            state,
            repository_catalog: Some(catalog),
        },
        &DesktopPolicy::default(),
    ));
    assert_eq!(catalog_applications()[0].id, "focus-timer");
    assert_eq!(
        catalog_applications()[0].repository.as_deref(),
        Some("garden")
    );

    let _ = send_event(
        state,
        DesktopEvent::Clock {
            time: WallClockTime {
                year: 2026,
                month: 8,
                day: 15,
                hour: 17,
                minute: 0,
                second: 0,
            },
        },
    );
}

#[test]
fn an_unknown_repository_catalog_identity_is_rejected() {
    let mut state = click_focus_state();
    state.repository_catalog_id = "unknown-catalog".to_owned();
    let response = handle_request(
        BrokerRequest::Restore {
            state,
            repository_catalog: None,
        },
        &DesktopPolicy::default(),
    );
    assert!(matches!(
        response,
        DesktopResponse::Rejected { reason }
            if reason.contains("catalog identity is unknown")
    ));
}

#[test]
fn an_entry_that_asks_for_a_terminal_is_started_inside_the_one_this_desktop_has() {
    let mut seedterm = catalog_app(SEEDTERM_APPLICATION_ID, 940, 620);
    seedterm.command_argv = true;
    seedterm.xwayland = true;
    let _catalog = hold_catalog(vec![seedterm]);
    let mut application = test_installed_app("Editor", "editor", &["/usr/bin/editor"]);
    application.terminal = true;
    let launched = launch_desktop_entry(&mut desk_state(), &application, shell(output()));
    let launch = expect_launch(&launched);
    assert_eq!(launch.launch_context, 0);
    assert_eq!(launch.application_id, SEEDTERM_APPLICATION_ID);
    assert_eq!(
        launch.service_context.get("desktop_application"),
        Some(&application.desktop_id)
    );
    assert_eq!(
        serde_json::from_slice::<Vec<String>>(
            &launch.parameters[REPOSITORY_APP_COMMAND_ARGV_PARAMETER]
        )
        .unwrap(),
        application.command
    );
}

/// The generation carries no fallback terminal recipe: the accepted catalog
/// is the sole terminal executable and no system path can become a hidden
/// runtime dependency again.
#[test]
fn the_static_registry_contains_no_legacy_terminal_recipe() {
    let manifest = generation_manifest(desktop_policy());
    assert!(manifest
        .applications
        .iter()
        .all(|application| !matches!(application.id.as_str(), "terminal" | "terminal-at")));
    assert!(
        serde_json::to_string(&manifest).is_ok_and(|manifest| !manifest.contains("gnome-terminal"))
    );
}

/// Every argument reaches the program exactly as its entry spelled it. The
/// shell that reads the line back does no splitting, no globbing, and no
/// expansion of its own, whatever the entry contains.
#[test]
fn a_command_line_reaches_the_program_exactly_as_the_entry_spelled_it() {
    for argument in [
        "plain",
        "with spaces",
        "it's quoted",
        "$HOME",
        "`backtick`",
        "a;b|c&d",
        "*",
        "\"double\"",
        "back\\slash",
    ] {
        let quoted = shell_quoted(argument);
        let read_back = std::process::Command::new(SHELL_PATH)
            .arg("-c")
            .arg(format!("printf %s {quoted}"))
            .output()
            .expect("the shell that reads a launch back must run");
        assert_eq!(
            String::from_utf8(read_back.stdout).unwrap(),
            argument,
            "the shell read {quoted} back as something else"
        );
    }
}

#[test]
fn desktop_entry_directory_reaches_ordinary_action_and_file_children_with_exact_argv() {
    use std::os::unix::{ffi::OsStrExt, fs::PermissionsExt};
    let fixture = tempfile::tempdir().unwrap();
    let directory = fixture.path().join("it's $HOME");
    std::fs::create_dir(&directory).unwrap();
    let helper = fixture.path().join("capture-argv");
    seeddesk_atomic_file::write(&helper, "#!/bin/sh\nprintf '%s\\000' \"$PWD\" \"$@\"\n").unwrap();
    std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o700)).unwrap();
    let entries = fixture.path().join("applications");
    std::fs::create_dir(&entries).unwrap();
    seeddesk_atomic_file::write(entries.join("recipe.desktop"), format!(
        "[Desktop Entry]\nName=Recipe\nExec={} \"literal $HOME ' quoted\" %f\nPath={}\nActions=New;\n[Desktop Action New]\nName=New\nExec={} \"action $HOME ' quoted\"\n",
        helper.display(), directory.display(), helper.display())).unwrap();
    let held = program::hold_test_catalog();
    held.publish(&entries);
    let application = program::entry_launch("recipe").unwrap();
    let run = |launch: DesktopAction, expected: &[&[u8]]| {
        let launch = expect_launch(&launch);
        assert_eq!(launch.application_id, DESKTOP_ENTRY_APPLICATION_ID);
        let output = std::process::Command::new(SHELL_PATH)
            .arg("-c")
            .arg(std::ffi::OsStr::from_bytes(
                &launch.parameters[DESKTOP_ENTRY_COMMAND_PARAMETER],
            ))
            .current_dir(fixture.path())
            .output()
            .unwrap();
        assert!(output.status.success(), "{:?}", output.stderr);
        let bytes = output.stdout.strip_suffix(&[0]).unwrap();
        let argv = bytes.split(|byte| *byte == 0).collect::<Vec<_>>();
        let mut wanted = vec![directory.as_os_str().as_bytes()];
        wanted.extend_from_slice(expected);
        assert_eq!(argv, wanted);
    };
    run(
        launch_desktop_entry(&mut desk_state(), &application, shell(output())),
        &[b"literal $HOME ' quoted"],
    );
    run(
        launch_desktop_entry_action(&application.actions[0], shell(output())),
        &[b"action $HOME ' quoted"],
    );
    let file = b"/a file/it's $HOME \xff";
    let (launch, took_file) = entry_launch_action(
        &application,
        OpenWithResource::File(file),
        shell(output()),
        7,
    )
    .unwrap();
    assert!(took_file);
    run(launch, &[b"literal $HOME ' quoted", file]);
    std::fs::remove_dir(&directory).unwrap();
    let launched = launch_desktop_entry(&mut desk_state(), &application, shell(output()));
    let launch = expect_launch(&launched);
    let result = std::process::Command::new(SHELL_PATH)
        .arg("-c")
        .arg(std::ffi::OsStr::from_bytes(
            &launch.parameters[DESKTOP_ENTRY_COMMAND_PARAMETER],
        ))
        .current_dir(fixture.path())
        .output()
        .unwrap();
    assert!(
        !result.status.success(),
        "a missing cwd must not execute from home"
    );
    assert!(result.stdout.is_empty(), "the helper never ran");
}

/// A command line the broker would refuse is never offered: a launch that
/// cannot be passed whole stays a press that started nothing rather than a
/// generation the broker takes for broken.
#[test]
fn a_command_line_too_long_to_pass_whole_starts_nothing() {
    let long = "x".repeat(8192);
    let application = test_installed_app("Enormous", "enormous", &["/usr/bin/enormous", &long]);
    assert_eq!(
        launch_desktop_entry(&mut desk_state(), &application, shell(output())),
        DesktopAction::None
    );
}

#[test]
fn every_session_end_button_opens_the_shared_confirmation_without_a_directive() {
    for (label, directive) in [
        ("Log out", SessionDirective::EndSession),
        ("Restart", SessionDirective::Reboot),
        ("Shut down", SessionDirective::PowerOff),
    ] {
        let before = click_focus_state();
        let state = open_menu(before.clone());
        let position = menu_footer_center(label);
        let (state, action) = press_at(state, position.x, position.y);
        assert_eq!(action, DesktopAction::None);
        assert!(open_menu_output(&state).is_none());
        let generation = owned_generation_state(&state);
        assert!(matches!(
            generation.shutdown,
            Some(ShutdownState::Confirmation(_))
        ));
        assert_eq!(generation.session_end_directive, Some(directive));
        assert_eq!(state.focused_window, None);
        assert_eq!(state.windows, before.windows);
    }
}

#[test]
fn an_outside_press_closes_the_menu_and_still_raises_the_target() {
    let state = open_menu(click_focus_state());
    let (state, action) = send_event(
        state,
        pointer_button_on(
            272,
            pt(700.0, 150.0),
            DesktopPointerButtonState::Pressed,
            Some(2),
        ),
    );
    assert_eq!(apply_test_text_input(&state, action), DesktopAction::None);
    assert!(open_menu_output(&state).is_none());
    assert_eq!(state.focused_window, Some(2));
    assert_eq!(window_order(&state), vec![1, 3, 2]);
}

#[test]
fn a_press_on_panel_padding_keeps_the_menu_open() {
    let state = open_menu(click_focus_state());
    let panel = menu_panel_rect(shell(output()));
    let (state, action) = press_at(state, f64::from(panel.x) + 2.0, f64::from(panel.y) + 1.0);
    assert_eq!(action, DesktopAction::None);
    assert!(open_menu_output(&state).is_some());
}

#[test]
fn the_menu_scene_passes_broker_migration_validation() {
    let before = click_focus_state();
    let mut state = open_menu(before.clone());
    state.pointer = menu_footer_center("Shut down");
    let state = drag_event(
        state,
        DesktopEvent::PointerMotion {
            position: menu_footer_center("Shut down"),
        },
    );
    assert!(state
        .scene
        .iter()
        .any(|element| element.rgba == menu_hover_rgba()));
    validate_migration(&before, &state)
        .expect("the open menu scene must pass broker migration validation");
}

#[test]
fn lock_curtains_every_output_and_clears_focus() {
    let mut state = open_menu(click_focus_state());
    state.outputs.push(rect(800, 0, 1024, 768));
    rehome_displays(&mut state);
    let position = menu_footer_center("Lock");
    let (state, action) = press_at(state, position.x, position.y);
    assert_eq!(action, DesktopAction::None);
    assert!(owned_generation_state(&state).locked());
    assert_eq!(state.focused_window, None);
    for output in state.outputs.iter().copied() {
        assert!(
            state.scene.iter().any(|element| {
                element.rectangle == SceneRect::from_logical(output)
                    && element.rgba == curtain_rgba()
                    && element.pointer_opaque
            }),
            "output {output:?} must be curtained"
        );
    }
    assert!(
        !state.scene.iter().any(|element| element.rgba == bar_rgba()),
        "the bar disappears behind the curtain"
    );
}

#[test]
fn no_press_lifts_the_lock_screen() {
    let state = open_menu(click_focus_state());
    let position = menu_footer_center("Lock");
    let (state, _) = press_at(state, position.x, position.y);
    let mut state = state;
    for (x, y) in [(400.0, 300.0), (0.0, 0.0), (12.0, 748.0)] {
        for button in [DESKTOP_OPEN_BUTTON, CONTEXT_MENU_BUTTON] {
            let (pressed, action) = press_button_at(state, x, y, button);
            assert_eq!(action, DesktopAction::None);
            state = pressed;
            assert!(
                owned_generation_state(&state).locked(),
                "a press at ({x}, {y}) must leave the session locked"
            );
        }
    }
    assert!(
        !state.scene.iter().any(|element| element.rgba == bar_rgba()),
        "and the bar stays behind the lock screen"
    );
}

#[test]
fn restore_preserves_the_lock() {
    let state = open_menu(click_focus_state());
    let position = menu_footer_center("Lock");
    let (mut state, _) = press_at(state, position.x, position.y);
    state.focused_window = Some(1);
    let state = restore_state(state);
    assert!(owned_generation_state(&state).locked());
    assert_eq!(
        state.focused_window, None,
        "a focus acquired while locked is dropped again"
    );
}
