fn ring_key(
    state: DesktopState,
    modifiers: ShortcutModifiers,
    evdev_code: u32,
) -> (DesktopState, DesktopAction, bool) {
    ring_key_as(state, modifiers, evdev_code, ShortcutKeyState::Pressed)
}

fn ring_release(state: DesktopState, evdev_code: u32) -> (DesktopState, DesktopAction, bool) {
    ring_key_as(state, MOD_NONE, evdev_code, ShortcutKeyState::Released)
}

/// A wake-up through the same path, which is where a filled hold presses.
fn ring_wake(state: DesktopState, elapsed_micros: u64) -> (DesktopState, DesktopAction) {
    let (mut state, action) = expect_updated(answer_with_reader(
        BrokerRequest::Event {
            state,
            event: DesktopEvent::Wake { elapsed_micros },
        },
        &desktop_policy(),
    ));
    refresh_scene(&mut state);
    (state, action)
}

fn walk_to(mut state: DesktopState, wanted: impl Fn(&WidgetInventoryNode) -> bool) -> DesktopState {
    let stops = ring_stops(&state);
    let target = stops
        .iter()
        .position(wanted)
        .unwrap_or_else(|| panic!("the ring reaches the control: {stops:#?}"));
    for _ in 0..stops.len() {
        if ring_index(&state) == Some(target) {
            return state;
        }
        state = ring_key(state, MOD_NONE, TAB_EVDEV_CODE).0;
    }
    assert_eq!(
        ring_index(&state),
        Some(target),
        "Tab reaches every control"
    );
    state
}

fn ring_key_as(
    state: DesktopState,
    modifiers: ShortcutModifiers,
    evdev_code: u32,
    key_state: ShortcutKeyState,
) -> (DesktopState, DesktopAction, bool) {
    let key = key_press(evdev_code).mods(modifiers).key_state(key_state);
    let (mut state, action, consumed) = expect_key(answer_with_reader(
        BrokerRequest::Key {
            state,
            key,
            source: KeyInputSource::Physical,
        },
        &desktop_policy(),
    ));
    refresh_scene(&mut state);
    (state, action, consumed)
}

fn super_b() -> ShortcutModifiers {
    MOD_SUPER
}

fn shift() -> ShortcutModifiers {
    MOD_SHIFT
}

fn ring_index(state: &DesktopState) -> Option<usize> {
    generation_state(state)
        .shell_focus
        .as_ref()
        .map(|focus| focus.index)
}

#[test]
fn super_b_gives_the_bar_the_keyboard_and_tab_walks_its_controls() {
    let mut state = desk_state();
    refresh_scene(&mut state);
    let stops = ring_stops(&state);
    assert!(stops.len() >= 2, "the bar has controls to walk: {stops:#?}");
    let (state, action, consumed) = ring_key(state, super_b(), FOCUS_BAR_EVDEV_CODE);
    assert!(consumed);
    assert_eq!(action, DesktopAction::None);
    assert_eq!(ring_index(&state), Some(0));
    let heard = heard(&state);
    let focus = focused(&heard);
    assert_eq!(focus.len(), 1, "{heard:#?}");
    assert_eq!(
        focus[0].name, stops[0].label,
        "a reader names where the ring stands"
    );

    let (state, _, consumed) = ring_key(state, MOD_NONE, TAB_EVDEV_CODE);
    assert!(consumed, "the ring's walk reaches no application");
    assert_eq!(ring_index(&state), Some(1));
    let (state, _, _) = ring_key(state, shift(), TAB_EVDEV_CODE);
    assert_eq!(ring_index(&state), Some(0));
    let (state, _, _) = ring_key(state, MOD_NONE, LEFT_EVDEV_CODE);
    assert_eq!(ring_index(&state), Some(stops.len() - 1), "the walk wraps");
}

#[test]
fn running_session_choices_use_the_named_ring_without_taking_application_keys() {
    let mut initial = click_focus_state();
    initial.windows.truncate(1); // A live app keeps its close/save question pending.
    let (mut state, _) = confirm_shutdown_with_pointer(session_end_confirmation(
        initial,
        "Log out",
        SessionDirective::EndSession,
    ));
    for _ in 0..4 {
        state = shutdown_wake(state, MIN_DESKTOP_WAKE_MICROS).0;
    }
    state = shutdown_wake(state, SHUTDOWN_GRACE_MICROS).0;
    let transaction = running_shutdown(&state).transaction;
    assert_eq!(
        shell_focus::front(&state),
        Some((SHUTDOWN_PROGRESS_DRAW, false))
    );
    let (state, _, consumed) = ring_key(state, MOD_NONE, 30);
    assert!(
        !consumed,
        "the save question still receives ordinary application input"
    );
    let (state, _, consumed) = ring_key(state, super_b(), FOCUS_BAR_EVDEV_CODE);
    assert!(consumed);
    let stops = ring_stops(&state);
    assert!(
        stops.iter().any(|stop| stop.label == "Cancel log out"),
        "{stops:#?}"
    );
    assert!(stops.iter().any(|stop| stop.label == "Wait"), "{stops:#?}");
    assert!(
        stops.iter().any(|stop| stop.label == "Log out anyway"),
        "{stops:#?}"
    );
    for (label, expected) in [("Cancel log out", 0), ("Wait", 1), ("Log out anyway", 2)] {
        let selected = walk_to(state.clone(), |node| node.label == label);
        let (after, action, consumed) = ring_key(selected, MOD_NONE, RETURN_EVDEV_CODE);
        assert!(consumed);
        match expected {
            0 => {
                assert!(running_shutdown_option(&after).is_none());
                assert_eq!(
                    action,
                    DesktopAction::SetEndSessionPhase {
                        transaction,
                        phase: EndSessionPhase::Cancel
                    }
                );
            }
            1 => {
                assert_eq!(running_shutdown(&after).transaction, transaction);
                assert_eq!(running_shutdown(&after).stage, ShutdownProgressStage::Grace);
                assert_eq!(action, DesktopAction::None);
            }
            _ => {
                assert!(running_shutdown_option(&after).is_none());
                assert_eq!(
                    action,
                    DesktopAction::SessionDirective {
                        directive: SessionDirective::EndSession
                    }
                );
            }
        }
    }
    let (state, _, _) = ring_key(state, MOD_NONE, ESCAPE_EVDEV_CODE);
    let (_, _, consumed) = ring_key(state, MOD_NONE, RETURN_EVDEV_CODE);
    assert!(
        !consumed,
        "leaving the ring returns Enter to the application's save question"
    );
}

#[test]
fn enter_presses_the_control_and_a_panel_with_keys_of_its_own_takes_the_keyboard() {
    let mut state = desk_state();
    refresh_scene(&mut state);
    let menu = ring_stops(&state)
        .iter()
        .position(|stop| stop.label == "Menu")
        .expect("the bar's Menu button is on the ring");
    let (mut state, _, _) = ring_key(state, super_b(), FOCUS_BAR_EVDEV_CODE);
    for _ in 0..menu {
        state = ring_key(state, MOD_NONE, TAB_EVDEV_CODE).0;
    }
    let (state, _, consumed) = ring_key(state, MOD_NONE, RETURN_EVDEV_CODE);
    assert!(consumed);
    assert!(
        open_menu_output(&state).is_some(),
        "Enter pressed the Menu button"
    );
    assert_eq!(
        ring_index(&state),
        None,
        "the Start menu has keys of its own"
    );
}

#[test]
fn escape_or_typing_gives_the_keyboard_back() {
    let mut state = desk_state();
    refresh_scene(&mut state);
    let (state, _, _) = ring_key(state, super_b(), FOCUS_BAR_EVDEV_CODE);
    let (state, _, consumed) = ring_key(state, MOD_NONE, ESCAPE_EVDEV_CODE);
    assert!(consumed);
    assert_eq!(ring_index(&state), None);

    let (state, _, _) = ring_key(state, super_b(), FOCUS_BAR_EVDEV_CODE);
    let (state, _, consumed) = ring_key(state, MOD_NONE, 30);
    assert!(
        !consumed,
        "a typed key reaches the program that had the keyboard"
    );
    assert_eq!(ring_index(&state), None);
}

#[test]
fn the_ring_is_drawn_around_the_control_it_stands_on() {
    let mut state = desk_state();
    refresh_scene(&mut state);
    let count = ring_stops(&state).len();
    let (mut state, _, _) = ring_key(state, super_b(), FOCUS_BAR_EVDEV_CODE);
    // A control clear of every display edge has its whole ring drawn; one
    // flush with an edge has the part past it cut away
    // (`the_ring_walk_stays_on_the_displays_round_controls_at_their_edges`).
    for _ in 0..count {
        if ring_fits_one_display(&state, ring_outline(&state)) {
            break;
        }
        state = ring_key(state, MOD_NONE, TAB_EVDEV_CODE).0;
    }
    let outline = ring_outline(&state);
    assert!(
        ring_fits_one_display(&state, outline),
        "the bar has a control clear of the display's edges"
    );
    let edge = window_button_focus_edge_rgba();
    let reach = 2 * SCENE_UNITS_PER_PIXEL;
    let drawn = state
        .scene
        .iter()
        .filter(|element| {
            element.rgba == edge
                && element.rectangle.x >= outline.x - reach
                && element.rectangle.x <= outline.x + outline.width
                && element.rectangle.y >= outline.y - reach
                && element.rectangle.y <= outline.y + outline.height
        })
        .count();
    assert!(drawn >= 4, "four edges outline the control");
}

#[test]
fn the_ring_walks_the_lock_screen_and_typing_still_reaches_the_passphrase() {
    let mut state = locked_state();
    refresh_scene(&mut state);
    let stops = ring_stops(&state);
    let (state, _, consumed) = ring_key(state, super_b(), FOCUS_BAR_EVDEV_CODE);
    assert!(consumed);
    if stops.is_empty() {
        assert_eq!(ring_index(&state), None);
        return;
    }
    assert_eq!(
        ring_index(&state),
        Some(0),
        "the lock screen's own controls: {stops:#?}"
    );
    assert!(
        stops
            .iter()
            .all(|stop| stop.sources.first() == Some(&LOCK_DRAW.source())
                || (stop.sources.first() == Some(&ONSCREEN_KEYBOARD_DRAW.source())
                    && stop.label == keyboard_presentation(&state).access_label())),
        "the ring walks only lock controls and the lock's keyboard access button"
    );
    let (state, _, _) = ring_key(state, MOD_NONE, 30);
    assert_eq!(
        ring_index(&state),
        None,
        "typing gives the keyboard back to the lock screen"
    );
    assert!(owned_generation_state(&state).locked());
}

#[test]
fn the_ring_walks_the_sharing_prompt_and_only_enter_held_a_whole_second_grants_it() {
    let plain = MOD_NONE;
    let picker_stands = |state: &DesktopState| generation_state(state).portal_picker.is_some();
    let state = interaction_underlay("consent");
    let began = fixed_keyboard_clock();
    let (state, _, consumed) = ring_key(state, super_b(), FOCUS_BAR_EVDEV_CODE);
    assert!(consumed);
    let stops = ring_stops(&state);
    assert_eq!(
        ring_index(&state),
        Some(0),
        "the prompt's own controls: {stops:#?}"
    );
    assert!(
        stops
            .iter()
            .all(|stop| stop.sources.first() == Some(&PORTAL_PICKER_DRAW.source())),
        "the ring walks only the prompt"
    );
    assert!(
        !stops.iter().any(grants_permission),
        "nothing can be granted before a source is chosen"
    );

    // Choosing a source is an ordinary press.
    let state = walk_to(state, |stop| stop.role == "list_item");
    let (state, _, _) = ring_key(state, plain, RETURN_EVDEV_CODE);
    let (state, _, _) = ring_release(state, RETURN_EVDEV_CODE);
    assert!(
        generation_state(&state)
            .portal_picker
            .as_ref()
            .is_some_and(|picker| picker.selected.is_some()),
        "Enter chose the source"
    );

    // A quick Enter on the granting button presses nothing, however long
    // the desktop waits after it; neither does Space.
    let state = walk_to(state, grants_permission);
    let (state, _, _) = ring_key(state, plain, RETURN_EVDEV_CODE);
    fix_keyboard_clock(began + Duration::from_millis(400));
    let (state, _, _) = ring_release(state, RETURN_EVDEV_CODE);
    fix_keyboard_clock(began + Duration::from_millis(2_000));
    let (state, _) = ring_wake(state, 1_600_000);
    assert!(picker_stands(&state), "a quick Enter grants nothing");
    let (state, _, consumed) = ring_key(state, plain, SPACE_EVDEV_CODE);
    assert!(consumed);
    let (state, _, _) = ring_release(state, SPACE_EVDEV_CODE);
    let (state, _) = ring_wake(state, 100_000);
    assert!(picker_stands(&state), "Space grants nothing");

    let (state, _, _) = ring_key(state, plain, RETURN_EVDEV_CODE);
    fix_keyboard_clock(began + Duration::from_millis(2_500));
    let (state, _) = ring_wake(state, 500_000);
    assert!(picker_stands(&state), "half a second is not a second");
    let outline = generation_state(&state)
        .shell_focus
        .as_ref()
        .and_then(|focus| focus.outline)
        .expect("the ring stands on the button");
    let edge = window_button_focus_edge_rgba();
    assert!(
        state.scene.iter().any(|element| element.rgba == edge
            && element.rectangle.y > outline.y + outline.height
            && element.rectangle.width > 0
            && element.rectangle.width < outline.width),
        "the bar is half full"
    );
    fix_keyboard_clock(began + Duration::from_millis(3_000));
    let (state, action) = ring_wake(state, 500_000);
    assert!(!picker_stands(&state), "a whole second grants");
    assert_ne!(action, DesktopAction::None, "the program is answered");
}

#[test]
fn the_shortcut_prompts_granting_buttons_need_a_held_enter_and_its_capture_takes_the_keys() {
    let began = fixed_keyboard_clock();
    let plain = MOD_NONE;
    let prompt = |state: &DesktopState| {
        generation_state(state)
            .application_shortcuts
            .prompt
            .clone()
            .expect("the prompt stands")
    };
    let state = interaction_underlay("shortcut");
    let (state, _, consumed) = ring_key(state, super_b(), FOCUS_BAR_EVDEV_CODE);
    assert!(consumed);
    assert_eq!(ring_index(&state), Some(0), "{:#?}", ring_stops(&state));

    let state = walk_to(state, |stop| stop.label == PROMPT_BUTTONS[2]);
    let before = prompt(&state).message;
    let (state, _, _) = ring_key(state, plain, RETURN_EVDEV_CODE);
    let (state, _, _) = ring_release(state, RETURN_EVDEV_CODE);
    fix_keyboard_clock(began + Duration::from_secs(2));
    let (state, _) = ring_wake(state, 2_000_000);
    assert_eq!(
        prompt(&state).message,
        before,
        "a quick Enter presses nothing"
    );
    let (state, _, _) = ring_key(state, plain, RETURN_EVDEV_CODE);
    fix_keyboard_clock(began + Duration::from_secs(3));
    let (state, _) = ring_wake(state, 1_000_000);
    assert_ne!(prompt(&state).message, before, "a held Enter pressed it");
    assert!(ring_index(&state).is_some(), "the ring stays on the prompt");

    let state = walk_to(state, |stop| stop.label == PROMPT_BUTTONS[3]);
    let (state, _, _) = ring_key(state, plain, RETURN_EVDEV_CODE);
    assert!(prompt(&state).capture);
    assert_eq!(ring_index(&state), None, "the capture has the keyboard");
}

#[test]
fn unavailable_pins_ignore_enter_but_keep_pointer_and_keyboard_unpin_menus() {
    let _clock = StableTargetClock::new();
    let _programs = program::hold_test_catalog();
    let _catalog = hold_catalog(Vec::new());
    let pin = PinnedProgram::Declared("org.example.UnavailablePin".to_owned());
    for menu in 0..3 {
        let mut state = pinned_state(std::slice::from_ref(&pin));
        refresh_scene(&mut state);
        assert!(pinned_program_look(&pin).launch.is_none());
        state = ring_key(state, super_b(), FOCUS_BAR_EVDEV_CODE).0;
        state = ring_release(state, FOCUS_BAR_EVDEV_CODE).0;
        state = walk_to(state, |node| node.role == "pinned_program_button");
        let stop = &ring_stops(&state)[ring_index(&state).unwrap()];
        assert!(
            !stop.interaction.enabled,
            "the ring states that launch is unavailable"
        );
        let (after, action, consumed) = ring_key(state, MOD_NONE, RETURN_EVDEV_CODE);
        assert!(consumed);
        assert!(flattened(action)
            .iter()
            .all(|action| !matches!(action, DesktopAction::LaunchApplication { .. })));
        state = ring_release(after, RETURN_EVDEV_CODE).0;
        assert!(window_menu_state(&state).is_none());
        assert_eq!(pinned_programs(&state), std::slice::from_ref(&pin));
        state = match menu {
            0 => {
                let rectangle = pinned_button(&state, &pin);
                let (after, action) = right_press_in(state, rectangle);
                assert!(flattened(action)
                    .iter()
                    .all(|action| !matches!(action, DesktopAction::LaunchApplication { .. })));
                after
            }
            _ => {
                let (modifiers, code) = if menu == 1 {
                    (MOD_NONE, 127) // Menu
                } else {
                    (shift(), 68) // Shift+F10
                };
                let (after, action, consumed) = ring_key(state, modifiers, code);
                assert!(consumed);
                assert!(flattened(action)
                    .iter()
                    .all(|action| !matches!(action, DesktopAction::LaunchApplication { .. })));
                ring_release(after, code).0
            }
        };
        assert_eq!(
            window_menu_state(&state).unwrap().target,
            BarTarget::Pinned(pin.clone())
        );
        let layout = shown_menu(&state);
        assert_eq!(menu_labels(&layout), [UNPIN_LABEL]);
        let (after, action) = press_in(state, menu_row(&layout, UNPIN_LABEL));
        assert!(flattened(action)
            .iter()
            .all(|action| !matches!(action, DesktopAction::LaunchApplication { .. })));
        assert!(
            pinned_programs(&after).is_empty(),
            "the unavailable place can be removed"
        );
    }
}

fn wallpaper_card_state(request: u64) -> DesktopState {
    let mut state = desk_state();
    update_generation_state(&mut state, |generation| {
        generation.portal_policy_version = portal::POLICY_WIRE_VERSION;
        generation.portal_wallpaper = Some(portal_wallpaper::PortalWallpaper {
            broker_request: request,
            request_handle: format!(
                "/org/freedesktop/portal/desktop/request/1_7/background{request}"
            ),
            application_id: "fixture-editor".into(),
            application_instance: DesktopApplicationInstance::Launch { serial: 7 },
            origin: asking_program("/usr/bin/fixture-editor", 4242),
            parent: None,
            target: portal::WallpaperTarget::Background,
            prepared_path: b"/proc/900/root/tmp/wallpaper-fixture/image.rgba".to_vec(),
            applying: false,
        });
    });
    refresh_scene(&mut state);
    state
}

fn wallpaper_layout(state: &DesktopState) -> portal_wallpaper::WallpaperCardLayout {
    portal_wallpaper::card_layout(
        state,
        generation_state(state).portal_wallpaper.as_ref().unwrap(),
    )
    .unwrap()
}

fn wallpaper_release(state: DesktopState, rectangle: Rect) -> (DesktopState, DesktopAction) {
    pointer_event(
        state,
        pointer_up_event(PRIMARY_POINTER_BUTTON, centre_of(rectangle)),
    )
}

#[test]
fn wallpaper_card_requires_fresh_same_request_pointer_release_and_disables_set_while_applying() {
    let _clock = StableTargetClock::new();
    let workers = portal_wallpaper::CardTestWorkers::new();
    let mut state = wallpaper_card_state(601);
    let layout = wallpaper_layout(&state);
    let point = centre_of(layout.approve);
    state = pointer_down_at(state, point.x, point.y).0;
    fix_keyboard_clock(fixed_keyboard_clock() + BAR_SETTLE);
    state = wallpaper_release(state, layout.approve).0;
    assert_eq!(
        workers.applications_started(),
        0,
        "a press during arrival never arms Set"
    );
    state = wallpaper_release(state, layout.approve).0;
    assert_eq!(
        workers.applications_started(),
        0,
        "a release alone never approves"
    );
    state = pointer_down_at(state, point.x, point.y).0;
    state = wallpaper_release(state, layout.cancel).0;
    assert!(
        generation_state(&state).portal_wallpaper.is_some(),
        "dragging between buttons answers neither"
    );
    state = pointer_down_at(state, point.x, point.y).0;
    update_generation_state(&mut state, |generation| {
        let pending = generation.portal_wallpaper.as_mut().unwrap();
        pending.broker_request = 602;
        pending.request_handle = "/org/freedesktop/portal/desktop/request/1_7/background602".into();
    });
    refresh_scene(&mut state);
    fix_keyboard_clock(fixed_keyboard_clock() + BAR_SETTLE);
    state = wallpaper_release(state, layout.approve).0;
    assert_eq!(
        workers.applications_started(),
        0,
        "the old request's press cannot approve its replacement"
    );
    state = press_in(state, layout.approve).0;
    assert_eq!(workers.applications_started(), 1);
    assert!(
        generation_state(&state)
            .portal_wallpaper
            .as_ref()
            .unwrap()
            .applying
    );
    let inventory = shell_ui_inventory(&state);
    let set = inventory
        .nodes
        .iter()
        .find(|node| node.label == "Set background")
        .unwrap();
    assert!(!set.interaction.enabled && !set.interaction.supports_press);
    assert!(!ring_stops(&state)
        .iter()
        .any(portal_wallpaper::grants_background));
    state = press_in(state, layout.approve).0;
    assert_eq!(
        workers.applications_started(),
        1,
        "applying cannot start a second publication"
    );
    let (state, action) = press_in(state, layout.cancel);
    assert!(generation_state(&state).portal_wallpaper.is_none());
    assert_eq!(action, portal_refusal(602, portal::Refusal::Cancelled));
}

#[test]
fn wallpaper_card_escape_cancels_without_publication_and_keeps_the_broker_request() {
    let _clock = StableTargetClock::new();
    let workers = portal_wallpaper::CardTestWorkers::new();
    let state = wallpaper_card_state(603);
    settle_portal_question_for_test(&state);
    let (state, action, consumed) = ring_key(state, MOD_NONE, ESCAPE_EVDEV_CODE);
    assert!(consumed);
    assert!(generation_state(&state).portal_wallpaper.is_none());
    assert_eq!(action, portal_refusal(603, portal::Refusal::Cancelled));
    assert_eq!(workers.applications_started(), 0);
}

#[test]
fn wallpaper_ring_shields_arrival_and_requires_a_whole_fresh_enter_hold() {
    let _clock = StableTargetClock::new();
    let workers = portal_wallpaper::CardTestWorkers::new();
    let plain = MOD_NONE;
    let mut state = wallpaper_card_state(604);
    state = ring_key(state, plain, RETURN_EVDEV_CODE).0;
    // Swallowed while the card settles, and so fenced through its release.
    state = ring_key(state, super_b(), FOCUS_BAR_EVDEV_CODE).0;
    state = ring_release(state, FOCUS_BAR_EVDEV_CODE).0;
    fix_keyboard_clock(fixed_keyboard_clock() + Duration::from_secs(2));
    state = ring_wake(state, 2_000_000).0;
    assert_eq!(
        workers.applications_started(),
        0,
        "Enter already down during arrival grants nothing"
    );
    state = ring_release(state, RETURN_EVDEV_CODE).0;
    state = ring_key(state, super_b(), FOCUS_BAR_EVDEV_CODE).0;
    assert!(ring_stops(&state).iter().all(
        |stop| stop.sources.first() == Some(&portal_wallpaper::PORTAL_WALLPAPER_DRAW.source())
    ));
    state = walk_to(state, portal_wallpaper::grants_background);
    state = ring_key(state, plain, RETURN_EVDEV_CODE).0;
    fix_keyboard_clock(fixed_keyboard_clock() + Duration::from_millis(400));
    state = ring_release(state, RETURN_EVDEV_CODE).0;
    fix_keyboard_clock(fixed_keyboard_clock() + Duration::from_secs(2));
    state = ring_wake(state, 2_000_000).0;
    assert_eq!(
        workers.applications_started(),
        0,
        "a quick Enter never matures after release"
    );
    state = ring_key(state, plain, SPACE_EVDEV_CODE).0;
    state = ring_release(state, SPACE_EVDEV_CODE).0;
    assert_eq!(workers.applications_started(), 0, "Space cannot approve");
    state = ring_key(state, plain, RETURN_EVDEV_CODE).0;
    fix_keyboard_clock(fixed_keyboard_clock() + Duration::from_millis(999));
    state = ring_wake(state, 999_000).0;
    assert_eq!(workers.applications_started(), 0);
    fix_keyboard_clock(fixed_keyboard_clock() + Duration::from_millis(1));
    state = ring_wake(state, 1_000).0;
    assert_eq!(
        workers.applications_started(),
        1,
        "a full second presses Set through its actual pointer consumer"
    );
    assert!(
        generation_state(&state)
            .portal_wallpaper
            .as_ref()
            .unwrap()
            .applying
    );
    workers.complete(Ok(()));
    let (state, action) = ring_wake(state, 100_000);
    assert!(generation_state(&state).portal_wallpaper.is_none());
    assert_eq!(action, portal_reply(604, portal::PolicyReply::Accepted));
    let (_, action) = ring_wake(state, 100_000);
    assert_eq!(
        action,
        DesktopAction::None,
        "publication completion answers once"
    );
}

#[test]
fn wallpaper_ring_hold_cannot_transfer_to_a_replacement_request_or_target() {
    let _clock = StableTargetClock::new();
    let workers = portal_wallpaper::CardTestWorkers::new();
    let plain = MOD_NONE;
    // Order [1, 2, 0] puts case 0 last so its fenced Enter does not leak into the other cases.
    for replacement in [1, 2, 0] {
        let mut state = wallpaper_card_state(610 + replacement);
        fix_keyboard_clock(fixed_keyboard_clock() + BAR_SETTLE);
        state = ring_key(state, super_b(), FOCUS_BAR_EVDEV_CODE).0;
        state = walk_to(state, portal_wallpaper::grants_background);
        state = ring_key(state, plain, RETURN_EVDEV_CODE).0;
        update_generation_state(&mut state, |generation| {
            let pending = generation.portal_wallpaper.as_mut().unwrap();
            match replacement {
                0 => {
                    pending.broker_request += 100;
                    pending.request_handle.push('x');
                }
                1 => pending.target = portal::WallpaperTarget::Both,
                _ => pending.origin.peer.start_ticks += 1,
            }
        });
        refresh_scene(&mut state);
        fix_keyboard_clock(fixed_keyboard_clock() + Duration::from_secs(2));
        state = ring_wake(state, 2_000_000).0;
        assert_eq!(
            workers.applications_started(),
            0,
            "the held approval belongs to the old retained request"
        );
        state = ring_release(state, RETURN_EVDEV_CODE).0;
        let (state, _, _) = ring_key(state, plain, ESCAPE_EVDEV_CODE);
        assert!(
            generation_state(&state).portal_wallpaper.is_none(),
            "replacement {replacement}: Escape cancels the card"
        );
    }
}

#[test]
fn wallpaper_pointer_targets_reject_same_id_metadata_and_output_replacements_for_set_and_cancel() {
    let _clock = StableTargetClock::new();
    for approve in [false, true] {
        for replacement in 0..6 {
            let workers = portal_wallpaper::CardTestWorkers::new();
            let mut state = wallpaper_card_state(660 + replacement);
            fix_keyboard_clock(fixed_keyboard_clock() + BAR_SETTLE);
            let layout = wallpaper_layout(&state);
            let point = centre_of(if approve {
                layout.approve
            } else {
                layout.cancel
            });
            state = pointer_down_at(state, point.x, point.y).0;
            if replacement < 3 {
                update_generation_state(&mut state, |generation| {
                    let pending = generation.portal_wallpaper.as_mut().unwrap();
                    match replacement {
                        0 => pending.target = portal::WallpaperTarget::Both,
                        1 => {
                            pending.prepared_path = b"/proc/900/root/tmp/other/image.rgba".to_vec()
                        }
                        _ => pending.origin.peer.start_ticks += 1,
                    }
                });
            } else {
                match replacement {
                    3 => state.displays[0].name.push_str("-replacement"),
                    4 => state.outputs[0].x += 80,
                    _ => {
                        let mut second = state.displays[0].clone();
                        second.name.push_str("-second");
                        second.primary = false;
                        state.displays.push(second);
                        let output = Rect {
                            x: 1920,
                            ..state.outputs[0]
                        };
                        state.outputs.push(output);
                        state.displays.swap(0, 1);
                        state.outputs.swap(0, 1);
                    }
                }
            }
            refresh_scene(&mut state);
            fix_keyboard_clock(fixed_keyboard_clock() + BAR_SETTLE);
            let now = wallpaper_layout(&state);
            let rectangle = if approve { now.approve } else { now.cancel };
            let (mut state, action) = wallpaper_release(state, rectangle);
            assert_eq!(action, DesktopAction::None);
            assert_eq!(workers.applications_started(), 0);
            assert!(
                generation_state(&state).portal_wallpaper.is_some(),
                "a stale Cancel cannot dismiss a changed card"
            );
            state = wallpaper_release(state, rectangle).0;
            assert!(
                generation_state(&state).portal_wallpaper.is_some(),
                "a release without a new press stays inert"
            );
            state = press_in(state, rectangle).0;
            if approve {
                assert_eq!(workers.applications_started(), 1);
                assert!(
                    generation_state(&state)
                        .portal_wallpaper
                        .as_ref()
                        .unwrap()
                        .applying
                );
                state = press_in(state, now.cancel).0;
            } else {
                assert_eq!(workers.applications_started(), 0);
            }
            assert!(
                generation_state(&state).portal_wallpaper.is_none(),
                "fresh Cancel remains available after replacement"
            );
        }
    }
}

#[test]
fn named_secondary_keys_open_the_chosen_program_menu_without_pinning_it() {
    for (code, modifiers) in [(127, MOD_NONE), (139, MOD_NONE), (68, shift())] {
        let mut state = pinnable_state();
        refresh_scene(&mut state);
        let pointer = state.pointer;
        let pinned = pinned_programs(&state);
        let (state, _, _) = ring_key(state, super_b(), FOCUS_BAR_EVDEV_CODE);
        let state = walk_to(state, |node| node.role == "window_button");
        let (state, action, consumed) = ring_key(state, modifiers, code);
        assert!(consumed);
        assert_eq!(action, DesktopAction::None);
        assert!(
            window_menu_state(&state).is_some(),
            "the named target opens its existing menu"
        );
        assert_eq!(
            state.pointer, pointer,
            "named action does not move the real pointer"
        );
        assert_eq!(
            pinned_programs(&state),
            pinned,
            "opening never activates the first row"
        );
        assert!(ring_stops(&state)
            .iter()
            .any(|node| node.label == PIN_LABEL));
        let state = walk_to(state, |node| node.label == PIN_LABEL);
        let (state, _, _) = ring_key(state, MOD_NONE, RETURN_EVDEV_CODE);
        assert_eq!(
            pinned_programs(&state).len(),
            pinned.len() + 1,
            "the existing Pin consumer remains deliberate and reachable"
        );
    }
}

/// Every element of the scene stands wholly on a display, as the broker
/// requires of every scene it accepts.
fn assert_scene_on_the_displays(state: &DesktopState, what: &str) {
    for element in &state.scene {
        assert!(
            state
                .outputs
                .iter()
                .any(|output| element.rectangle.fits(*output)),
            "{what}: {element:?} stands outside every display {:?}",
            state.outputs
        );
    }
}

fn ring_fits_one_display(state: &DesktopState, outline: SceneRect) -> bool {
    let reach = 2 * SCENE_UNITS_PER_PIXEL;
    let ring = SceneRect {
        x: outline.x - reach,
        y: outline.y - reach,
        width: outline.width + 2 * reach,
        height: outline.height + 2 * reach,
    };
    state.outputs.iter().any(|output| ring.fits(*output))
}

fn ring_outline(state: &DesktopState) -> SceneRect {
    generation_state(state)
        .shell_focus
        .as_ref()
        .and_then(|focus| focus.outline)
        .expect("the ring knows where it stands")
}

fn desk_on(outputs: Vec<Rect>) -> DesktopState {
    let mut state = desk_state();
    state.outputs = outputs;
    rehome_displays(&mut state);
    let mut state = migrate_state(state);
    refresh_scene(&mut state);
    state
}

fn edge_layouts() -> Vec<(&'static str, Vec<Rect>)> {
    let main = desk_output();
    vec![
        ("one display", vec![main]),
        (
            "a display stacked above",
            vec![
                main,
                Rect {
                    y: -main.height,
                    ..main
                },
            ],
        ),
        (
            "a display stacked below",
            vec![
                main,
                Rect {
                    y: main.height,
                    ..main
                },
            ],
        ),
        (
            "a smaller display beside it, offset",
            vec![main, rect(main.width, main.height / 3, 1280, 1024)],
        ),
    ]
}

#[test]
fn the_ring_walk_stays_on_the_displays_round_controls_at_their_edges() {
    for (layout, outputs) in edge_layouts() {
        let state = desk_on(outputs);
        let count = ring_stops(&state).len();
        assert!(count >= 2, "{layout}: the bars have controls to walk");
        let (mut state, _, _) = ring_key(state, super_b(), FOCUS_BAR_EVDEV_CODE);
        let mut at_an_edge = 0;
        for step in 0..count {
            assert_scene_on_the_displays(&state, &format!("{layout}, stop {step}"));
            if !ring_fits_one_display(&state, ring_outline(&state)) {
                at_an_edge += 1;
            }
            state = ring_key(state, MOD_NONE, TAB_EVDEV_CODE).0;
        }
        assert!(
            at_an_edge > 0,
            "{layout}: the walk reaches a control flush with a display's edge"
        );
    }
}

/// The ring's bands and the bar a held Enter fills are cut to the displays
/// wherever they reach past one, and nothing that stands on a display is
/// lost — a mirrored display included, which shows each piece once.
#[test]
fn grid_marks_at_a_display_edge_are_cut_to_the_displays_and_keep_what_stands_on_them() {
    use seeddesk_ui::appearance::skin;
    let unit = SCENE_UNITS_PER_PIXEL;
    let reach = 2 * unit;
    let main = desk_output();
    let theme = shell_theme();
    let mut layouts = edge_layouts();
    layouts.push(("a mirrored display", vec![main, main]));
    let controls = [
        // Flush with the bottom-left corner, as the bar's Menu button is.
        SceneRect {
            x: 0,
            y: (main.height - 48) * unit,
            width: 48 * unit,
            height: 48 * unit,
        },
        // Flush with the right edge, where an offset display continues.
        SceneRect {
            x: (main.width - 60) * unit,
            y: (main.height / 2) * unit,
            width: 60 * unit,
            height: 30 * unit,
        },
        // Flush with the top edge, where a stacked display continues.
        SceneRect {
            x: 200 * unit,
            y: 0,
            width: 80 * unit,
            height: 30 * unit,
        },
    ];
    let area = |rectangle: SceneRect| i64::from(rectangle.width) * i64::from(rectangle.height);
    for (layout, outputs) in &layouts {
        let mut reaching_past = 0;
        for control in controls {
            let paint = |elements: &mut Vec<SolidSceneElement>, clip: Option<&[Rect]>| {
                let grid = OutputGrid {
                    output: main,
                    scale_percent: 100,
                };
                let mut painter = GridPainter::new(elements, grid);
                if let Some(clip) = clip {
                    painter = painter.clipped_to(clip);
                }
                skin::progress(
                    &mut painter,
                    &theme,
                    grid_area(SceneRect {
                        y: control.y + control.height + reach,
                        height: 3 * unit,
                        ..control
                    }),
                    control.width / 2,
                    &hold_bar_look(),
                );
                skin::focus_border(
                    &mut painter,
                    &theme,
                    grid_area(control),
                    reach,
                    &keyboard_ring_look(),
                );
            };
            let mut whole = Vec::new();
            paint(&mut whole, None);
            let mut cut = Vec::new();
            paint(&mut cut, Some(outputs));
            if whole
                .iter()
                .any(|element| !outputs.iter().any(|o| element.rectangle.fits(*o)))
            {
                reaching_past += 1;
            }
            for element in &cut {
                assert!(
                    outputs.iter().any(|o| element.rectangle.fits(*o)),
                    "{layout}: {element:?} round {control:?} stands outside every display"
                );
            }
            let mut displays = outputs.clone();
            displays.dedup();
            let on_displays: i64 = whole
                .iter()
                .flat_map(|element| {
                    displays.iter().filter_map(|display| {
                        seeddesk_shell_paint::primitives::scene_within(element.rectangle, *display)
                    })
                })
                .map(area)
                .sum();
            assert_eq!(
                cut.iter()
                    .map(|element| area(element.rectangle))
                    .sum::<i64>(),
                on_displays,
                "{layout}: every part of the marks round {control:?} on a display is kept, once"
            );
        }
        assert!(
            reaching_past > 0,
            "{layout}: uncut, the marks round a control at an outer edge reach past the displays"
        );
    }
}

/// Withdrawing request A (cancel or broker close) while Enter is held on its Share button promotes
/// an identically laid-out request B with the same source; A's hold must never answer B.
#[test]
fn a_held_portal_grant_never_passes_to_the_request_promoted_in_its_place() {
    for withdraw in ["cancel", "close"] {
        let _input = QuestionInputTestScope::new();
        let plain = MOD_NONE;
        let mut state = desk_state();
        queued_screenshot(&mut state, 901, 1);
        assert_eq!(queued_screenshot(&mut state, 902, 2), DesktopAction::None);
        refresh_scene(&mut state);
        settle_portal_question_for_test(&state);
        let began = fixed_keyboard_clock();
        let picker = |state: &DesktopState| generation_state(state).portal_picker.clone();
        assert_eq!(picker(&state).unwrap().broker_request, 901);

        let (state, _, consumed) = ring_key(state, super_b(), FOCUS_BAR_EVDEV_CODE);
        assert!(consumed);
        let state = walk_to(state, |stop| stop.role == "list_item");
        let (state, _, _) = ring_key(state, plain, RETURN_EVDEV_CODE);
        let (state, _, _) = ring_release(state, RETURN_EVDEV_CODE);
        let chosen = picker(&state).unwrap().selected;
        assert!(chosen.is_some(), "Enter chose the source");
        let state = walk_to(state, grants_permission);
        let (mut state, _, _) = ring_key(state, plain, RETURN_EVDEV_CODE);

        fix_keyboard_clock(began + Duration::from_millis(300));
        state = match withdraw {
            "cancel" => {
                portal_service_call(
                    &mut state,
                    903,
                    "trusted-browser",
                    DesktopApplicationInstance::Launch { serial: 1 },
                    asking_program("/usr/bin/example", 4242),
                    portal::encode_policy_call(portal::PolicyCall::CancelRequest {
                        request_handle: queued_question_handle(901),
                    })
                    .unwrap(),
                );
                ring_wake(state, 300_000).0
            }
            _ => {
                pointer_event(
                    state,
                    DesktopEvent::DesktopServiceRequestClosed { request: 901 },
                )
                .0
            }
        };
        assert_eq!(
            picker(&state).map(|picker| picker.broker_request),
            Some(902),
            "{withdraw}: B is promoted in A's place"
        );
        update_generation_state(&mut state, |generation| {
            generation.portal_picker.as_mut().unwrap().selected = chosen.clone();
        });
        refresh_scene(&mut state);

        fix_keyboard_clock(began + Duration::from_millis(1_500));
        let (state, action) = ring_wake(state, 1_200_000);
        assert!(
            flattened(action).iter().all(|action| !matches!(
                action,
                DesktopAction::AnswerDesktopServiceRequest { request: 902, .. }
            )),
            "{withdraw}: the hold begun on A answers nothing for B"
        );
        assert_eq!(
            picker(&state).map(|picker| picker.broker_request),
            Some(902),
            "{withdraw}: B still waits for its own answer"
        );
        let (state, _, _) = ring_release(state, RETURN_EVDEV_CODE);
        assert_eq!(picker(&state).unwrap().broker_request, 902);
    }
}

#[test]
fn enter_never_presses_the_share_stop_that_moved_into_an_ended_ones_place() {
    let (state, approvals) = semantic_share_state(false);
    let ended = semantic_group_stop(&state);
    let stops = ring_stops(&state);
    let at = stops
        .iter()
        .position(|stop| stop.control_id == ended.control_id)
        .unwrap();
    assert!(
        stops
            .get(at + 1)
            .is_some_and(|next| portal_share_semantics::is_stop(next.control_id.as_deref())),
        "the independent share's Stop follows the ending one: {stops:#?}"
    );
    let (state, _, _) = ring_key(state, super_b(), FOCUS_BAR_EVDEV_CODE);
    let mut state = walk_to(state, |stop| stop.control_id == ended.control_id);
    let captures = approvals
        .iter()
        .map(|approval| approval.capture)
        .collect::<Vec<_>>();
    state
        .captures
        .retain(|capture| !captures.contains(&capture.capture));
    update_generation_state(&mut state, |generation| {
        generation.portal_sessions.remove(0);
    });
    reset_portal_indicators();
    refresh_scene(&mut state);
    assert_eq!(portal_share_targets(&state).len(), 1);
    assert!(
        ring_stops(&state)
            .get(at)
            .is_some_and(|stop| portal_share_semantics::is_stop(stop.control_id.as_deref())),
        "the independent share's Stop stands where the ended one stood"
    );
    let (state, action, consumed) = ring_key(state, MOD_NONE, RETURN_EVDEV_CODE);
    assert!(consumed, "Enter meant for the ring stays with it");
    assert_eq!(action, DesktopAction::None, "nothing else is stopped");
    assert_eq!(portal_share_targets(&state).len(), 1);
    assert_eq!(portal_share_targets(&state)[0].capture, 91);
    assert_eq!(ring_index(&state), None, "the ring lets go of what ended");
}

#[test]
fn enter_presses_the_notification_the_ring_stood_on_after_another_arrives() {
    let _clock = StableTargetClock::new();
    let mut state = desk_state();
    add_notification(
        &mut state,
        published_notification(1, "First", &[("default", "Open")]),
        true,
    );
    refresh_scene(&mut state);
    fix_keyboard_clock(keyboard_now() + BAR_SETTLE);
    let close = notification_popup_layouts(&state)[0].card.close;
    let on_close = |close: Rect| {
        move |stop: &WidgetInventoryNode| {
            stop.region.spans.first().is_some_and(|span| {
                let centre = pt(
                    (f64::from(span.rectangle.x) + f64::from(span.rectangle.width) / 2.0)
                        / f64::from(SCENE_UNITS_PER_PIXEL),
                    (f64::from(span.rectangle.y) + f64::from(span.rectangle.height) / 2.0)
                        / f64::from(SCENE_UNITS_PER_PIXEL),
                );
                close.contains(centre)
            })
        }
    };
    let (state, _, _) = ring_key(state, super_b(), FOCUS_BAR_EVDEV_CODE);
    let mut state = walk_to(state, on_close(close));
    let index = ring_index(&state).unwrap();
    add_notification(
        &mut state,
        published_notification(2, "Second", &[("default", "Open")]),
        true,
    );
    refresh_scene(&mut state);
    fix_keyboard_clock(keyboard_now() + BAR_SETTLE);
    refresh_scene(&mut state);
    let records = |state: &DesktopState| {
        generation_state(state)
            .notifications
            .items
            .iter()
            .map(|record| record.notification.key.id)
            .collect::<Vec<_>>()
    };
    let second = notification_popup_layouts(&state)
        .into_iter()
        .find(|popup| {
            generation_state(&state).notifications.items[popup.record]
                .notification
                .key
                .id
                == 2
        })
        .expect("the second notification pops up");
    assert!(
        ring_stops(&state)
            .get(index)
            .is_some_and(on_close(second.card.close)),
        "the arrival's own Dismiss stands where the first's stood: {:#?}",
        ring_stops(&state)
    );
    let (state, _, consumed) = ring_key(state, MOD_NONE, RETURN_EVDEV_CODE);
    assert!(consumed);
    assert_eq!(
        records(&state),
        vec![2],
        "Enter dismissed the notification the ring stood on, not the arrival"
    );
}

/// Two windows that did not answer a close have a card each. The first
/// card goes out of view while the ring stands on its Force quit, and the
/// second card's Force quit takes that place in the walk.
#[test]
fn enter_never_force_quits_the_window_whose_card_moved_into_the_rings_place() {
    seeddesk_test_seal::seal_test!();
    let directory = tempfile::tempdir().unwrap();
    let clock = seeddesk_core::clock::harness::HarnessClock::install(directory.path());
    let mut state = click_focus_state();
    state.outputs = vec![desk_output()];
    rehome_displays(&mut state);
    state.windows.truncate(2);
    for (index, window) in state.windows.iter_mut().enumerate() {
        window.client_connection = 40 + index as u64;
        window.title = format!("Unsaved example {index}");
        window.rectangle = rect(80 + 700 * index as i32, 80, 600, 400);
    }
    for index in 0..2 {
        let window = state.windows[index].id;
        let action = track_window_closes(
            &mut state,
            DesktopAction::RequestWindow {
                window,
                request: WindowRequest::Close,
            },
        );
        assert!(flattened(action).iter().any(|action| matches!(
            action,
            DesktopAction::RequestWindow {
                request: WindowRequest::Probe { .. },
                ..
            }
        )));
        let token = generation_state(&state)
            .window_recovery
            .windows
            .iter()
            .find(|recovery| recovery.window == window)
            .unwrap()
            .token;
        note_window_probe(
            &mut state,
            window,
            40 + index as u64,
            token,
            seeddesk_core::desktop_protocol::WindowProbeOutcome::Sent {
                force_quit_available: true,
            },
        );
    }
    clock.advance(Duration::from_micros(WINDOW_PROBE_WAIT_MICROS));
    refresh_scene(&mut state);
    clock.advance(Duration::from_millis(500));
    refresh_scene(&mut state);
    assert_eq!(window_recovery_cards(&state).len(), 2);
    let force_quits = |state: &DesktopState| {
        ring_stops(state)
            .into_iter()
            .enumerate()
            .filter(|(_, stop)| {
                stop.label == "Force quit"
                    && stop.sources.first() == Some(&WINDOW_RECOVERY_DRAW.source())
            })
            .map(|(index, _)| index)
            .collect::<Vec<_>>()
    };
    let before = force_quits(&state);
    assert_eq!(before.len(), 2, "{:#?}", ring_stops(&state));
    let (state, _, _) = ring_key(state, super_b(), FOCUS_BAR_EVDEV_CODE);
    let state = ring_release(state, FOCUS_BAR_EVDEV_CODE).0;
    let mut state = walk_to(state, |stop| {
        stop.label == "Force quit" && stop.sources.first() == Some(&WINDOW_RECOVERY_DRAW.source())
    });
    let index = ring_index(&state).unwrap();
    let stood = ring_stops(&state)[index].region.spans[0].rectangle;
    let card = window_recovery_cards(&state)
        .into_iter()
        .find(|card| stood.fits(card.panel))
        .expect("the ring stands on a card's Force quit");
    let gone = card.window;
    let kept = state
        .windows
        .iter()
        .map(|window| window.id)
        .find(|window| *window != gone)
        .unwrap();
    update_generation_state(&mut state, |generation| {
        generation
            .desktops
            .windows
            .get_mut(&gone)
            .unwrap()
            .minimized = true;
    });
    refresh_scene(&mut state);
    assert_eq!(window_recovery_cards(&state).len(), 1);
    assert_eq!(
        force_quits(&state),
        vec![index],
        "the other card's Force quit stands where the ring stood"
    );
    let kept_before = generation_state(&state).window_recovery.clone();
    let (state, action, consumed) = ring_key(state, MOD_NONE, RETURN_EVDEV_CODE);
    assert!(consumed, "Enter meant for the ring stays with it");
    assert_eq!(
        action,
        DesktopAction::None,
        "nothing is force quit: the ring stood on another window's card"
    );
    assert_eq!(
        generation_state(&state).window_recovery,
        kept_before,
        "window {kept} keeps its recovery as it was"
    );
    assert_eq!(ring_index(&state), None, "the ring lets go of what went");
}
