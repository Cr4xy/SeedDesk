fn type_ahead_terminal() -> HeldCatalog {
    let mut terminal = catalog_app(SEEDTERM_APPLICATION_ID, 940, 620);
    terminal.type_ahead = true;
    hold_catalog(vec![terminal])
}

#[track_caller]
fn launched_terminal(catalog: &HeldCatalog) -> (DesktopState, u64, Rect) {
    let (state, action, consumed) = catalog_super_key(catalog, TERMINAL_EVDEV_CODE);
    assert!(consumed);
    let launch = expect_launch(&action);
    (state, launch.launch_context, launch.rectangle)
}

#[track_caller]
fn launched_terminal_beside_a_window(catalog: &HeldCatalog) -> (DesktopState, u64, Rect, u64) {
    let mut state = migrate_state(click_focus_state());
    state.repository_catalog_id.clone_from(&catalog.identity);
    let focused = state
        .focused_window
        .expect("the fixture desktop has a window holding the keyboard");
    let (state, action, consumed) =
        press_key(state, desktop_shortcut_modifiers(), TERMINAL_EVDEV_CODE);
    assert!(consumed);
    let launch = expect_launch(&action);
    (state, launch.launch_context, launch.rectangle, focused)
}

fn window_of_launch(id: u64, context: u64, rectangle: Rect, mapped: bool) -> DesktopWindow {
    DesktopWindow {
        launch_context: context,
        rectangle,
        mapped,
        ..arriving_window(id, WindowArrival::Launched, None)
    }
}

fn arrive(mut state: DesktopState, window: DesktopWindow) -> DesktopState {
    let id = window.id;
    state.windows.push(window);
    window_arrived(state, id, true)
}

fn exited_event(
    launch_context: u64,
    outcome: seeddesk_core::application_crash::ApplicationExitOutcome,
) -> DesktopEvent {
    DesktopEvent::ApplicationExited {
        application_id: SEEDTERM_APPLICATION_ID.to_owned(),
        application_instance: DesktopApplicationInstance::Launch { serial: 9 },
        launch_context,
        outcome,
        process_role: seeddesk_core::application_crash::ApplicationProcessRole::Window,
        build_id: None,
        incident_id: None,
        occurred_unix_ms: 1_790_000_000_123,
        lifetime_millis: 3,
    }
}

fn placeholder_elements(state: &DesktopState, rectangle: Rect) -> usize {
    state
        .scene
        .iter()
        .filter(|element| {
            element.rgba == launch_placeholder_body_rgba()
                && element.pointer_opaque
                && element.rectangle == SceneRect::from_logical(rectangle)
        })
        .count()
}

#[test]
fn a_launch_is_answered_with_a_frame_where_its_window_will_open() {
    let catalog = type_ahead_terminal();
    let (state, context, rectangle) = launched_terminal(&catalog);
    let launches = &generation_state(&state).launches;
    assert_eq!(launches.waiting.len(), 1);
    let frame = &launches.waiting[0];
    assert_eq!(frame.context, context);
    assert_eq!(
        frame.rectangle, rectangle,
        "a program that declared its size gets a frame of exactly that size"
    );
    assert_eq!(frame.title, "seedterm");
    assert_eq!(
        placeholder_elements(&state, rectangle),
        1,
        "the frame is drawn in the very scene that carries the launch, and claims the pointer"
    );
    assert_eq!(
        state.focused_window, None,
        "typing meant for the new window must not reach the old one"
    );
}

#[test]
fn every_launch_has_a_context_of_its_own_on_the_desktop_it_came_from() {
    let catalog = type_ahead_terminal();
    let (state, first, _) = launched_terminal(&catalog);
    // A second launch requires a fresh physical press, rather than a repeated
    // down for the first one which is still held.
    let state = let_go(state, TERMINAL_EVDEV_CODE);
    let (_, action, _) = press_key(state, desktop_shortcut_modifiers(), TERMINAL_EVDEV_CODE);
    let second = expect_launch(&action).launch_context;
    assert_ne!(first, second);
    assert_eq!(virtual_desktop_from_launch_context(first), Some(0));
    assert_eq!(virtual_desktop_from_launch_context(second), Some(0));
}

/// Whether `track` runs for `micros`: its samples divide the way into steps
/// of whole microseconds, so it may run a few microseconds longer.
fn lasts(track: &seeddesk_core::desktop_protocol::PresentationTrack, micros: u64) -> bool {
    (micros..micros + seeddesk_core::desktop_protocol::MAX_TRACK_SAMPLES as u64)
        .contains(&track.duration_micros())
}

fn frame_run(
    state: &DesktopState,
    rectangle: Rect,
) -> Option<seeddesk_core::desktop_protocol::ScenePresentation> {
    let body = SceneRect::from_logical(rectangle);
    state
        .appearance
        .gpu_scene
        .scene_presentations
        .iter()
        .find(|presentation| {
            let [start, end] = presentation.solid_elements.map(|value| value as usize);
            state.scene[start..end].iter().any(|element| {
                element.rgba == launch_placeholder_body_rgba() && element.rectangle == body
            })
        })
        .cloned()
}

fn only_run(state: &DesktopState) -> Option<seeddesk_core::desktop_protocol::ScenePresentation> {
    let runs = &state.appearance.gpu_scene.scene_presentations;
    assert!(runs.len() <= 1, "one run at the most: {runs:?}");
    runs.first().cloned()
}

/// Under Original, whose windows appear at once, a window standing where its
/// frame stood replaces it at once: nothing fades and nothing travels.
#[test]
fn the_frame_stands_until_its_window_has_something_to_show() {
    let catalog = type_ahead_terminal();
    let (state, context, rectangle) = launched_terminal(&catalog);
    // The broker reports a toplevel, and gives it the keyboard, before its
    // client has committed a buffer. There is nothing to swap the frame for.
    let state = arrive(state, window_of_launch(40, context, rectangle, false));
    assert_eq!(state.focused_window, Some(40));
    assert_eq!(generation_state(&state).launches.waiting.len(), 1);
    assert_eq!(placeholder_elements(&state, rectangle), 1);

    let mut state = state;
    state
        .windows
        .iter_mut()
        .find(|window| window.id == 40)
        .unwrap()
        .mapped = true;
    let state = wake(state, 1);
    assert!(generation_state(&state).launches.waiting.is_empty());
    assert_eq!(placeholder_elements(&state, rectangle), 0);
    assert_eq!(
        frame_run(&state, rectangle),
        None,
        "a window standing exactly where its frame stood is shown as it is"
    );
    assert_eq!(only_run(&state), None, "and needs no outline to find it");
}

/// Under Original a window of another size is shown at once, and only the
/// frame's outline travels onto it — on a track the broker follows, at full
/// strength, ending the window's size where the window stands.
#[test]
fn a_window_of_another_size_is_shown_at_once_and_an_outline_travels_to_it() {
    let catalog = type_ahead_terminal();
    let (state, context, rectangle) = launched_terminal(&catalog);
    let arrived = rect(
        rectangle.x + 40,
        rectangle.y + 30,
        rectangle.width - 80,
        rectangle.height - 60,
    );
    let state = arrive(state, window_of_launch(41, context, arrived, true));
    let launches = generation_state(&state).launches.clone();
    assert!(launches.waiting.is_empty(), "content is never held back");
    assert_eq!(
        frame_run(&state, rectangle),
        None,
        "nothing of the frame's body stands over the window"
    );
    let outline = only_run(&state).expect("the outline travels as a run");
    let unit = SCENE_UNITS_PER_PIXEL;
    assert_eq!(
        outline.pivot,
        [rectangle.x * unit, rectangle.y * unit],
        "sized about the frame's corner"
    );
    let track = outline.track.expect("on a track the broker follows");
    assert!(
        lasts(&track, LAUNCH_HANDOVER_MICROS),
        "for as long as the theme says: {}",
        track.duration_micros()
    );
    let last = *track.samples.last().expect("a track has samples");
    assert!(
        track.samples.iter().all(|sample| sample.opacity == 1_000),
        "the outline does not fade"
    );
    assert_eq!(
        last.scale,
        [
            (f64::from(arrived.width) / f64::from(rectangle.width) * 1_000.0).round() as u32,
            (f64::from(arrived.height) / f64::from(rectangle.height) * 1_000.0).round() as u32,
        ],
        "it ends the size of the window"
    );
    assert_eq!(
        last.translation,
        [40 * unit, 30 * unit],
        "and where the window stands"
    );
    assert!(state.wake_after_micros.is_some());
    let state = wake(state, LAUNCH_HANDOVER_MICROS);
    assert_eq!(only_run(&state), None);
}

#[test]
fn a_launch_that_ends_without_a_window_takes_its_frame_with_it() {
    let catalog = type_ahead_terminal();
    let (state, context, rectangle, had_keyboard) = launched_terminal_beside_a_window(&catalog);
    assert_eq!(state.focused_window, None);
    let (state, _) = pointer_event(
        state,
        exited_event(
            context,
            seeddesk_core::application_crash::ApplicationExitOutcome::ExitCode { code: 1 },
        ),
    );
    assert!(generation_state(&state).launches.waiting.is_empty());
    assert_eq!(placeholder_elements(&state, rectangle), 0);
    assert_eq!(state.keyboard_hold, None);
    assert_eq!(
        state.focused_window,
        Some(had_keyboard),
        "the keyboard goes back where this desktop last held it"
    );
}

#[test]
fn another_launchs_exit_leaves_a_frame_alone() {
    let catalog = type_ahead_terminal();
    let (state, context, _) = launched_terminal(&catalog);
    let (state, _) = pointer_event(
        state,
        exited_event(
            context + (1 << 8),
            seeddesk_core::application_crash::ApplicationExitOutcome::Success {},
        ),
    );
    assert_eq!(generation_state(&state).launches.waiting.len(), 1);
}

#[test]
fn a_frame_that_waited_too_long_gives_up() {
    let catalog = type_ahead_terminal();
    let (mut state, _, rectangle) = launched_terminal(&catalog);
    advance_launches(&mut state, LAUNCH_PLACEHOLDER_PATIENCE_MICROS + 1);
    let state = wake(state, 1);
    assert!(generation_state(&state).launches.waiting.is_empty());
    assert_eq!(placeholder_elements(&state, rectangle), 0);
    assert_eq!(state.keyboard_hold, None);
    assert_eq!(
        state.wake_after_micros, None,
        "and stops costing the broker a round trip"
    );
}

#[test]
fn a_press_on_a_frame_reaches_nothing_behind_it() {
    let catalog = type_ahead_terminal();
    let (state, _, rectangle) = launched_terminal(&catalog);
    let before = state.clone();
    let (state, action) = press_at(
        state,
        f64::from(rectangle.x + rectangle.width / 2),
        f64::from(rectangle.y + rectangle.height / 2),
    );
    assert_eq!(action, DesktopAction::None);
    assert_eq!(state.focused_window, before.focused_window);
    assert_eq!(state.windows, before.windows);
    assert_eq!(
        generation_state(&state).launches.waiting.len(),
        1,
        "and the frame is not something a press dismisses"
    );
}

#[test]
fn only_a_program_that_declared_it_has_its_typing_kept() {
    let (state, context, _) = launched_terminal(&type_ahead_terminal());
    assert_eq!(
        state.keyboard_hold,
        Some(KeyboardHold {
            launch_context: context
        })
    );

    let plain = hold_catalog(vec![catalog_app(SEEDTERM_APPLICATION_ID, 940, 620)]);
    let (state, _, _) = launched_terminal(&plain);
    assert_eq!(
        state.keyboard_hold, None,
        "a program that said nothing about its first window is kept nothing for"
    );
    assert_eq!(
        state.focused_window, None,
        "its frame still takes the keyboard away from the window that had it"
    );
}

#[test]
fn the_hold_stands_through_the_answer_that_focuses_its_window_and_ends_after_it() {
    let catalog = type_ahead_terminal();
    let (state, context, rectangle) = launched_terminal(&catalog);
    let hold = Some(KeyboardHold {
        launch_context: context,
    });
    // The broker delivers when it applies the state that focuses the window,
    // so that state must still declare the hold.
    let state = arrive(state, window_of_launch(42, context, rectangle, true));
    assert_eq!(state.focused_window, Some(42));
    assert_eq!(state.keyboard_hold, hold);

    // The broker has applied it: the next state it hands over is a later one.
    let mut state = state;
    state.revision += 1;
    let state = wake(state, 1);
    assert_eq!(state.keyboard_hold, None);
    assert_eq!(generation_state(&state).launches.hold, None);
}

#[test]
fn turning_to_another_window_ends_the_frame_and_the_hold() {
    let catalog = type_ahead_terminal();
    let (mut state, _, _, other) = launched_terminal_beside_a_window(&catalog);
    assert!(state.keyboard_hold.is_some());
    state.focused_window = Some(other);
    let state = wake(state, 1);
    assert!(generation_state(&state).launches.waiting.is_empty());
    assert_eq!(state.keyboard_hold, None);
    assert_eq!(state.focused_window, Some(other));
}

#[test]
fn a_launch_another_program_asked_for_is_framed_without_moving_the_keyboard() {
    let mut state = migrate_state(click_focus_state());
    let focused = state.focused_window;
    assert!(focused.is_some());
    let mut action = launch_application_with_activation_source(
        TERMINAL_APPLICATION_ID,
        rect(100, 100, 600, 400),
        LaunchSize::Desktop,
        BTreeMap::new(),
        LaunchActivationTarget::RegisteredApplication,
        LaunchActivationSource::DesktopServiceRequest { request: 5 },
    );
    tag_application_launches(&mut state, &mut action);
    assert_eq!(generation_state(&state).launches.waiting.len(), 1);
    assert_eq!(
        state.focused_window, focused,
        "a program's request proves its intent by activation, as it always has"
    );
    assert_eq!(state.keyboard_hold, None);
}

#[test]
fn a_protected_session_is_never_answered_with_a_hold() {
    let catalog = type_ahead_terminal();
    let (mut state, _, _) = launched_terminal(&catalog);
    assert!(state.keyboard_hold.is_some());
    state.power.lock_required = true;
    settle_desktop(&mut state);
    assert_eq!(
        state.keyboard_hold, None,
        "the broker refuses such a state outright, on whichever path it was answered"
    );
}

#[test]
fn a_background_launch_is_given_no_frame() {
    let mut state = migrate_state(click_focus_state());
    let focused = state.focused_window;
    let mut action = launch_application_with_activation_source(
        TERMINAL_APPLICATION_ID,
        rect(100, 100, 600, 400),
        LaunchSize::Program,
        BTreeMap::new(),
        LaunchActivationTarget::RegisteredApplication,
        LaunchActivationSource::Background,
    );
    tag_application_launches(&mut state, &mut action);
    assert!(generation_state(&state).launches.waiting.is_empty());
    assert_eq!(state.focused_window, focused);
    let launch_context = expect_launch(&action).launch_context;
    assert_ne!(
        launch_context >> 8,
        0,
        "it still has a context of its own, so its exit can be told apart"
    );
}

#[test]
fn a_program_nobody_here_wrote_is_framed_at_the_size_it_last_had() {
    let mut state = migrate_state(click_focus_state());
    let launch = |state: &mut DesktopState| {
        let mut action = launch_application_with_activation_source(
            DESKTOP_ENTRY_APPLICATION_ID,
            centered_in_work_area(
                shell_outputs(state)[0],
                OPENED_WINDOW_WIDTH,
                OPENED_WINDOW_HEIGHT,
            ),
            LaunchSize::Program,
            BTreeMap::new(),
            LaunchActivationTarget::ApplicationId {
                app_id: "org.example.Viewer".to_owned(),
            },
            LaunchActivationSource::Desktop,
        );
        tag_application_launches(state, &mut action);
        expect_launch(&action).launch_context
    };

    let had_keyboard = state.focused_window;
    assert!(had_keyboard.is_some());
    let context = launch(&mut state);
    assert_eq!(
        state.focused_window, had_keyboard,
        "a program this desktop knows nothing about may open no window, so its frame \
         leaves the keyboard where it was"
    );
    let guessed = generation_state(&state).launches.waiting[0].rectangle;
    assert_eq!(
        guessed,
        centered_in_work_area(
            shell_outputs(&state)[0],
            OPENED_WINDOW_WIDTH,
            OPENED_WINDOW_HEIGHT
        ),
        "with nothing remembered the frame is the rectangle the launch itself named"
    );

    let chosen = centered_in_work_area(shell_outputs(&state)[0], 520, 380);
    let state = arrive(state, window_of_launch(50, context, chosen, true));
    assert_eq!(
        generation_state(&state).launches.tracked.get(&50),
        Some(&TrackedLaunch {
            program: "org.example.Viewer".to_owned(),
            width: 520,
            height: 380
        })
    );
    let mut state = state;
    state.windows.retain(|window| window.id != 50);
    state.focused_window = None;
    let (mut state, action) = pointer_event(state, DesktopEvent::Wake { elapsed_micros: 1 });
    assert_eq!(
        action,
        DesktopAction::SavePersistentState { request: None },
        "what was learned about the program is saved when its window goes"
    );
    assert_eq!(
        persistent_state(&state)
            .launch_memory
            .sizes
            .get("org.example.Viewer"),
        Some(&(520, 380))
    );

    state.focused_window = had_keyboard;
    launch(&mut state);
    assert_eq!(
        state.focused_window, None,
        "a program whose window has been seen is a program whose window is coming"
    );
    let remembered = generation_state(&state)
        .launches
        .waiting
        .last()
        .unwrap()
        .rectangle;
    assert_eq!(
        remembered, chosen,
        "the next frame stands exactly where that size is placed"
    );
}

#[test]
fn a_program_that_outwaited_its_frame_is_not_framed_again() {
    let mut state = migrate_state(click_focus_state());
    let launch = |state: &mut DesktopState| {
        let mut action = launch_application_with_activation_source(
            DESKTOP_ENTRY_APPLICATION_ID,
            centered_in_work_area(
                shell_outputs(state)[0],
                OPENED_WINDOW_WIDTH,
                OPENED_WINDOW_HEIGHT,
            ),
            LaunchSize::Program,
            BTreeMap::new(),
            LaunchActivationTarget::ApplicationId {
                app_id: "org.example.TrayOnly".to_owned(),
            },
            LaunchActivationSource::Desktop,
        );
        tag_application_launches(state, &mut action);
    };
    launch(&mut state);
    assert_eq!(generation_state(&state).launches.waiting.len(), 1);
    advance_launches(&mut state, LAUNCH_PLACEHOLDER_PATIENCE_MICROS + 1);
    let (mut state, action) = pointer_event(state, DesktopEvent::Wake { elapsed_micros: 1 });
    assert_eq!(action, DesktopAction::SavePersistentState { request: None });
    assert!(persistent_state(&state)
        .launch_memory
        .windowless
        .contains("org.example.TrayOnly"));

    launch(&mut state);
    assert!(
        generation_state(&state).launches.waiting.is_empty(),
        "a frame for a program that opens no window would be a lie"
    );
}

/// Simulates File Explorer launching a chosen program for a file: uses its .desktop entry, lets the
/// app choose its size, and marks the activation source as program-initiated.
fn launch_installed_program(state: &mut DesktopState, program: &str) -> DesktopAction {
    let mut action = launch_application_with_activation_source(
        DESKTOP_ENTRY_APPLICATION_ID,
        centered_in_work_area(
            shell_outputs(state)[0],
            OPENED_WINDOW_WIDTH,
            OPENED_WINDOW_HEIGHT,
        ),
        LaunchSize::Program,
        BTreeMap::new(),
        LaunchActivationTarget::ApplicationId {
            app_id: program.to_owned(),
        },
        LaunchActivationSource::DesktopServiceRequest { request: 7 },
    );
    tag_application_launches(state, &mut action);
    action
}

fn window_calling_itself(id: u64, client_app_id: &str) -> DesktopWindow {
    DesktopWindow {
        client_app_id: client_app_id.to_owned(),
        ..window_at(id, DESKTOP_ENTRY_APPLICATION_ID)
    }
}

/// An already-running program (e.g. a browser) opens the file in its existing window and exits, so
/// standing a placeholder frame for it would leave an empty window that vanishes seconds later.
#[test]
fn a_program_already_running_is_given_no_frame() {
    let _catalog = program::hold_test_catalog();
    let mut state = migrate_state(click_focus_state());
    update_persistent_state(&mut state, |persistent| {
        persistent
            .launch_memory
            .sizes
            .insert("org.example.Browser".to_owned(), (520, 380));
    });
    state
        .windows
        .push(window_calling_itself(60, "org.example.Browser"));
    let focused = state.focused_window;

    let action = launch_installed_program(&mut state, "org.example.Browser");
    assert!(
        generation_state(&state).launches.waiting.is_empty(),
        "nothing of this launch would ever replace a frame"
    );
    assert_eq!(state.focused_window, focused);
    let launch_context = expect_launch(&action).launch_context;
    assert_ne!(
        launch_context >> 8,
        0,
        "with a context of its own, so its exit can be told apart"
    );

    state.windows.retain(|window| window.id != 60);
    launch_installed_program(&mut state, "org.example.Browser");
    let waiting = &generation_state(&state).launches.waiting;
    assert_eq!(waiting.len(), 1);
    assert_eq!(
        waiting[0].rectangle,
        centered_in_work_area(shell_outputs(&state)[0], 520, 380)
    );
}

#[test]
fn a_running_program_is_found_by_every_name_its_windows_go_by() {
    let catalog = program::hold_test_catalog();
    let entries = tempfile::tempdir().unwrap();
    for (name, text) in [
        // One browser installed under two entries, as some are, each saying
        // its windows call themselves `example-browser`. A window of that name
        // resolves to the entry that is named so, never to the other one.
        (
            "example-browser.desktop",
            "[Desktop Entry]\nType=Application\nName=Example Browser\nExec=/bin/sh %U\nStartupWMClass=example-browser\n",
        ),
        (
            "org.example.Browser.desktop",
            "[Desktop Entry]\nType=Application\nName=Example Browser\nExec=/bin/sh %U\nStartupWMClass=example-browser\n",
        ),
        // A program whose windows are drawn by a server process named after it.
        (
            "example-terminal.desktop",
            "[Desktop Entry]\nType=Application\nName=Example Terminal\nExec=/bin/sh\n",
        ),
    ] {
        seeddesk_atomic_file::write(entries.path().join(name), text).unwrap();
    }
    catalog.publish(entries.path());

    for (window, program) in [
        ("example-browser", "example-browser"),
        // The entry's name, as an association file records it.
        ("example-browser", "example-browser.desktop"),
        // An X11 client's class, capitalized.
        ("Example-browser", "example-browser"),
        // What the other entry declares its windows are called.
        ("example-browser", "org.example.Browser"),
        ("Example-browser", "org.example.Browser"),
        ("example-terminal-server", "example-terminal"),
    ] {
        let mut state = migrate_state(click_focus_state());
        state.windows.push(window_calling_itself(60, window));
        launch_installed_program(&mut state, program);
        assert!(
            generation_state(&state).launches.waiting.is_empty(),
            "a window calling itself {window} is one of {program}'s"
        );
    }

    let mut state = migrate_state(click_focus_state());
    state
        .windows
        .push(window_calling_itself(60, "example-terminal-server"));
    launch_installed_program(&mut state, "org.example.Browser");
    assert_eq!(
        generation_state(&state).launches.waiting.len(),
        1,
        "another program's window says nothing about this one"
    );
}

#[test]
fn a_program_still_starting_or_whose_launch_opened_a_window_is_running() {
    let _catalog = program::hold_test_catalog();
    let mut state = migrate_state(click_focus_state());
    let launch_context =
        expect_launch(&launch_installed_program(&mut state, "org.example.Viewer")).launch_context;
    launch_installed_program(&mut state, "org.example.Viewer");
    assert_eq!(
        generation_state(&state).launches.waiting.len(),
        1,
        "a second launch of a program still starting reaches the instance that is starting"
    );

    // Its window calls itself nothing its entry names; the launch it came out
    // of says which program it is.
    let chosen = centered_in_work_area(shell_outputs(&state)[0], 520, 380);
    let mut state = arrive(state, window_of_launch(61, launch_context, chosen, true));
    assert!(generation_state(&state).launches.waiting.is_empty());
    assert!(generation_state(&state).launches.tracked.contains_key(&61));
    launch_installed_program(&mut state, "org.example.Viewer");
    assert!(generation_state(&state).launches.waiting.is_empty());

    launch_installed_program(&mut state, "org.example.Other");
    assert_eq!(
        generation_state(&state).launches.waiting.len(),
        1,
        "a program that is not running is framed as it always was"
    );
}

fn open_web_address_for_the_mutator(state: &mut DesktopState, address: &str) -> DesktopAction {
    let body = serde_json::to_vec(&serde_json::json!({
        "service": "open_web_address",
        "version": 1,
        "address": address,
        "activation_token": null,
    }))
    .unwrap();
    let mut action = opening_services::handle_mutator_web_address_request(state, 7, &body, false);
    tag_application_launches(state, &mut action);
    action
}

/// An open-web-address opener exits after forwarding the URL to a running browser, so standing a
/// placeholder frame for it would leave an empty window that vanishes seconds later.
#[test]
fn a_web_address_opened_while_a_browser_runs_is_given_no_frame() {
    let catalog = program::hold_test_catalog();
    let entries = tempfile::tempdir().unwrap();
    for (name, text) in [
        (
            "example-browser.desktop",
            "[Desktop Entry]\nType=Application\nName=Example Browser\nExec=/bin/sh %U\nStartupWMClass=example-browser\nMimeType=text/html;x-scheme-handler/http;x-scheme-handler/https;\n",
        ),
        (
            "example-terminal.desktop",
            "[Desktop Entry]\nType=Application\nName=Example Terminal\nExec=/bin/sh\n",
        ),
    ] {
        seeddesk_atomic_file::write(entries.path().join(name), text).unwrap();
    }
    catalog.publish(entries.path());
    let address = "HTTPS://example.test/sign-in?code=1";

    let mut state = migrate_state(click_focus_state());
    state
        .windows
        .push(window_calling_itself(60, "example-terminal"));
    let launch_context =
        expect_launch_and_reply(&open_web_address_for_the_mutator(&mut state, address))
            .0
            .launch_context;
    let waiting = &generation_state(&state).launches.waiting;
    assert_eq!(
        waiting.len(),
        1,
        "a window of a program that takes no web address says nothing about a browser"
    );
    assert!(waiting[0].web_address);
    open_web_address_for_the_mutator(&mut state, address);
    assert_eq!(
        generation_state(&state).launches.waiting.len(),
        1,
        "a second address reaches the browser that is still starting"
    );
    let rectangle = generation_state(&state).launches.waiting[0].rectangle;
    let mut state = arrive(
        state,
        DesktopWindow {
            client_app_id: "example-browser".to_owned(),
            ..window_of_launch(61, launch_context, rectangle, true)
        },
    );
    assert!(generation_state(&state).launches.waiting.is_empty());
    open_web_address_for_the_mutator(&mut state, address);
    assert!(generation_state(&state).launches.waiting.is_empty());

    // A browser that was started some other way is found by what its windows
    // call themselves, X11's capitalized class included.
    for window in ["example-browser", "Example-browser"] {
        let mut state = migrate_state(click_focus_state());
        state.windows.push(window_calling_itself(60, window));
        let focused = state.focused_window;
        let action = open_web_address_for_the_mutator(&mut state, address);
        assert_eq!(
            expect_launch_and_reply(&action).0.application_id,
            FILE_OPENER_APPLICATION_ID,
            "the address is still opened, only without a frame"
        );
        assert!(
            generation_state(&state).launches.waiting.is_empty(),
            "a window calling itself {window} is a browser's"
        );
        assert_eq!(state.focused_window, focused);
    }
}

#[test]
fn a_locked_desktop_stands_no_frame_and_keeps_no_typing() {
    let catalog = type_ahead_terminal();
    let (state, _, _) = launched_terminal(&catalog);
    let (state, _, _) = press_key(state, desktop_shortcut_modifiers(), LOCK_EVDEV_CODE);
    assert!(generation_state(&state).locked());
    assert!(generation_state(&state).launches.waiting.is_empty());
    assert_eq!(state.keyboard_hold, None);
}

#[test]
fn frames_waiting_across_a_reload_go_on_waiting() {
    let catalog = type_ahead_terminal();
    let (state, context, _) = launched_terminal(&catalog);
    let encoded = serde_json::to_value(GenerationState::clone(&generation_state(&state))).unwrap();
    let restored: GenerationState = serde_json::from_value(encoded).unwrap();
    assert_eq!(restored.launches.waiting[0].context, context);
    assert_eq!(
        restored.launches.hold.map(|hold| hold.context),
        Some(context)
    );
}

/// Mirrors the desktop/application-shortcuts VM case: pointer hit-testing must hit a launch's
/// placeholder frame rather than the window behind it.
#[test]
fn pointing_into_a_frame_finds_the_frame_rather_than_the_window_behind_it() {
    let mut state = migrate_state(click_focus_state());
    // A program asked for this launch, so the window underneath keeps the
    // keyboard and nothing but the frame says it is covered.
    let mut action = launch_application_with_activation_source(
        TERMINAL_APPLICATION_ID,
        rect(100, 100, 600, 400),
        LaunchSize::Desktop,
        BTreeMap::new(),
        LaunchActivationTarget::RegisteredApplication,
        LaunchActivationSource::DesktopServiceRequest { request: 5 },
    );
    tag_application_launches(&mut state, &mut action);
    let launch_context = expect_launch(&action).launch_context;
    state.pointer = pt(250.0, 250.0);
    let mut uncovered = migrate_state(click_focus_state());
    uncovered.pointer = state.pointer;
    let behind = pointer_widget_context(&uncovered).1;
    assert!(behind.is_some(), "without a frame the point is a window's");

    let (inspection, window) = pointer_widget_context(&state);
    assert_eq!(
        window, None,
        "a pick must not reach into the covered window"
    );
    assert_eq!(inspection.application_id, "seeddesk-desktop");
    let frame = inspection.nodes.last().unwrap();
    assert_eq!(frame.role, "launch_frame");
    assert!(frame.label.starts_with("Opening "), "{}", frame.label);
    assert!(!frame.interactive, "a press on the frame does nothing");
    validate_widget_inspection(&inspection).unwrap();
    assert_eq!(
        pointer_window_process_context(&state).1,
        None,
        "nor may a window-process pick select what the frame covers"
    );
    assert!(shell_button_at(&state).is_none());
    refresh_scene(&mut state);
    assert!(
        shell_ui_inventory(&state)
            .nodes
            .iter()
            .any(|node| node.role == "launch_frame"),
        "the desktop's inventory reports the frame while it stands"
    );

    launch_exited(&mut state, launch_context);
    assert_eq!(
        pointer_widget_context(&state).1,
        behind,
        "once the frame is gone, pointing finds the window again"
    );
}

#[test]
fn a_launch_that_waits_for_an_answer_takes_its_frame_with_it() {
    let catalog = type_ahead_terminal();
    let (state, context, rectangle) = launched_terminal(&catalog);
    let (state, _) = pointer_event(
        state,
        DesktopEvent::LaunchWaitsForAnswer {
            application_id: SEEDTERM_APPLICATION_ID.to_owned(),
            launch_context: context,
        },
    );
    assert!(generation_state(&state).launches.waiting.is_empty());
    assert_eq!(placeholder_elements(&state, rectangle), 0);
}
