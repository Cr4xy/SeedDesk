use crate::system_status::{
    BluetoothStatus, NetworkKind, NetworkState, NetworkStatus, SystemStatus,
};

fn status_state() -> DesktopState {
    screen_state(Point { x: 900.0, y: 500.0 }, &[rect(0, 0, 1920, 1080)])
}

/// A machine whose services all answer, so a test that says nothing about
/// one of them still gets a definite reading rather than an unchecked one.
fn ordinary_machine() -> sound::StandInMachine {
    sound::StandInMachine {
        output: Some(sound::Reading {
            percent: 42,
            muted: false,
        }),
        output_label: Some("Headphones".to_owned()),
        output_name: Some(b"alsa_output.pci".to_vec()),
        input: Some(("USB microphone".to_owned(), false, false)),
        activity: Some(sound::CaptureActivity {
            known: true,
            ..sound::CaptureActivity::default()
        }),
        server: true,
        checked: true,
    }
}

fn connected_network() -> NetworkStatus {
    NetworkStatus {
        checked: true,
        service: true,
        state: NetworkState::Connected,
        kind: NetworkKind::Wireless,
        name: Some("Coffee house".to_owned()),
        signal: Some(72),
        internet: None,
        wireless_off: false,
        ..NetworkStatus::default()
    }
}

/// Puts one machine's services in front of this test's own thread and takes
/// the readings, exactly as a request does.
fn machine(state: &DesktopState, sound: &sound::StandInMachine, system: SystemStatus) {
    forget_microphone_hold();
    crate::sound::stand_in_machine(sound);
    crate::system_status::stand_in(system);
    let _ = refresh_status(state);
}

fn with_bluetooth(state: &DesktopState) {
    machine(
        state,
        &ordinary_machine(),
        SystemStatus {
            network: connected_network(),
            bluetooth: BluetoothStatus {
                checked: true,
                service: true,
                adapter: true,
                powered: true,
                connected: 0,
                connected_name: None,
                connected_devices: Vec::new(),
            },
        },
    );
}

fn status_with_sound(state: &DesktopState, sound: &sound::StandInMachine) {
    machine(
        state,
        sound,
        SystemStatus {
            network: connected_network(),
            bluetooth: BluetoothStatus::default(),
        },
    );
}

fn ordinary_status(state: &DesktopState) {
    status_with_sound(state, &ordinary_machine());
}

/// The one output of a state, as the shell really reads it — presence
/// included, unlike the geometry-only [`shell`].
fn status_output(state: &DesktopState, index: usize) -> ShellOutput {
    shell_outputs(state)[index]
}

fn status_group(state: &DesktopState) -> Rect {
    match bar_status(status_output(state, 0)).status {
        Some(StatusArea::Group(group)) => group,
        other => panic!("a wide bar carries the whole status group, not {other:?}"),
    }
}

fn button_rect(state: &DesktopState, button: SystemButton) -> Rect {
    status_button_rects(
        BarEdge::Bottom,
        status_group(state),
        status_output(state, 0).status,
    )
    .into_iter()
    .find(|(offered, _)| *offered == button)
    .unwrap_or_else(|| panic!("{button:?} stands in the group"))
    .1
}

/// The clock and frame-rate readout sit rightmost because they repaint every second: idle frame
/// comparisons exclude that fixed span, and tray icons widen left without shifting them.
#[test]
fn the_status_group_stands_between_the_tray_and_the_bars_own_readings() {
    let state = status_state();
    ordinary_status(&state);
    let output = status_output(&state, 0);
    let status = bar_status(output);
    let group = status_group(&state);
    let clock = status.clock.expect("a wide bar reserves a clock box");
    let frame_rate = status
        .frame_rate
        .expect("a wide bar reserves a frame-rate box");
    let tray = status.tray.expect("a wide bar carries the tray");
    assert_eq!(frame_rate.right() + frame_rate_gap(), clock.x);
    assert_eq!(group.right() + tray_gap(), frame_rate.x);
    // No gap between the two: the tray's marks and the status group's stand on
    // one pitch, so the bar's right-hand end is one run of controls.
    assert_eq!(tray.right(), group.x);
    let placed = status_button_rects(BarEdge::Bottom, group, output.status);
    assert_eq!(
        placed.iter().map(|(button, _)| *button).collect::<Vec<_>>(),
        output.status.buttons()
    );
    let mut pen = group.x;
    for (button, rectangle) in &placed {
        assert_eq!(rectangle.x, pen);
        assert_eq!(rectangle.width, button.width());
        pen += rectangle.width;
    }
    assert_eq!(pen, group.right());
}

/// Status buttons reserve fixed room rather than measuring live readings so volume, recording,
/// network, or layout changes never move neighboring pointer targets.
#[test]
fn ordinary_status_changes_move_no_target_on_the_bar() {
    let mut state = status_state();
    ordinary_status(&state);
    let before: Vec<(SystemButton, Rect)> = status_button_rects(
        BarEdge::Bottom,
        status_group(&state),
        status_output(&state, 0).status,
    );
    let clock = bar_status(status_output(&state, 0)).clock;
    let strip = window_strip(status_output(&state, 0));

    let mut quiet = ordinary_machine();
    quiet.output = Some(sound::Reading {
        percent: 3,
        muted: true,
    });
    quiet.input = Some(("USB microphone".to_owned(), true, false));
    quiet.activity = Some(sound::CaptureActivity {
        known: true,
        microphone_running: 2,
        ..sound::CaptureActivity::default()
    });
    state.keyboard.group = 1;
    update_persistent_state(&mut state, |persistent| {
        persistent.keyboard = Some(KeyboardChoice {
            layout: "de,us".to_owned(),
            variant: String::new(),
            options: String::new(),
        });
    });
    machine(
        &state,
        &quiet,
        SystemStatus {
            network: NetworkStatus {
                state: NetworkState::Disconnected,
                name: None,
                signal: None,
                ..connected_network()
            },
            bluetooth: BluetoothStatus::default(),
        },
    );
    assert_eq!(keyboard_button_label(&status_readings()), "US");
    assert_eq!(
        status_button_rects(
            BarEdge::Bottom,
            status_group(&state),
            status_output(&state, 0).status
        ),
        before,
        "a reading that changed moved a click target"
    );
    assert_eq!(bar_status(status_output(&state, 0)).clock, clock);
    assert_eq!(window_strip(status_output(&state, 0)), strip);
    assert!(
        !bar_targets_settling(),
        "an ordinary reading must not make the bar wait"
    );
}

/// When a new hardware category widens the bar, displaced controls stay inactive for the settling
/// period rather than accepting an already-started press.
#[test]
fn a_battery_appearing_widens_the_group_and_settles_the_bar() {
    // The settling interval is measured on the keyboard clock: held still, a
    // loaded machine taking longer than it between the new category arriving
    // and the press cannot let the press through.
    fix_keyboard_clock(seeddesk_core::clock::behaviour());
    let mut state = status_state();
    ordinary_status(&state);
    let narrow = status_group(&state);
    assert!(!status_output(&state, 0).status.battery);
    assert!(!bar_targets_settling());

    state.power.battery_percent = Some(64);
    state.power.on_battery = Some(true);
    ordinary_status(&state);
    let wide = status_group(&state);
    assert!(status_output(&state, 0).status.battery);
    assert_eq!(wide.width, narrow.width + SystemButton::Battery.width());
    assert_eq!(wide.right(), narrow.right(), "the clock stays put");
    assert!(
        bar_targets_settling(),
        "controls a new category displaced must wait before they can be pressed"
    );
    assert!(bar_settle_wait().is_some_and(|wait| wait <= BAR_SETTLE));
    let mut settling = state.clone();
    settling.pointer = centre_of(button_rect(&state, SystemButton::Displays));
    assert!(bar_blocked_at(&settling));
    let at = settling.pointer;
    let (settled, action) = press_button_at(settling, at.x, at.y, PRIMARY_POINTER_BUTTON);
    assert_eq!(action, DesktopAction::None);
    assert!(
        generation_state(&settled).settings.is_none(),
        "a press landed on a control that had only just moved there"
    );
}

/// A request arriving with 553 us left in the settling interval must still schedule a wake-up
/// accepted by the broker so a freshly started session draws its shell.
#[test]
fn a_bar_that_has_all_but_settled_asks_for_a_wake_up_the_broker_honours() {
    let mut state = status_state();
    ordinary_status(&state);
    let started = fixed_keyboard_clock();
    state.power.battery_percent = Some(64);
    state.power.on_battery = Some(true);
    ordinary_status(&state);
    assert!(bar_targets_settling());

    let step = 1_000;
    fix_keyboard_clock(started + BAR_SETTLE - Duration::from_micros(553 + step));
    let state = wake(state, step);
    assert!(
        bar_settle_wait().is_some_and(|left| left < Duration::from_micros(MIN_DESKTOP_WAKE_MICROS)),
        "the bar must still be settling, by less than the broker's shortest wake-up"
    );
    let asked = state
        .wake_after_micros
        .expect("a bar still settling asks to be woken when it has settled");
    assert!(
        (MIN_DESKTOP_WAKE_MICROS..=MAX_DESKTOP_WAKE_MICROS).contains(&asked),
        "the settling bar asked to be woken after {asked} microseconds"
    );
}

#[test]
fn a_machine_with_no_bluetooth_radio_offers_no_bluetooth_button() {
    let state = status_state();
    ordinary_status(&state);
    assert!(!status_output(&state, 0).status.bluetooth);
    assert!(!status_output(&state, 0)
        .status
        .buttons()
        .contains(&SystemButton::Bluetooth));

    // An adapter that exists but is switched off keeps its button: turning it
    // back on is exactly what somebody pressing it wants to do.
    machine(
        &state,
        &ordinary_machine(),
        SystemStatus {
            network: connected_network(),
            bluetooth: BluetoothStatus {
                checked: true,
                service: true,
                adapter: true,
                powered: false,
                connected: 0,
                connected_name: None,
                connected_devices: Vec::new(),
            },
        },
    );
    assert!(status_output(&state, 0).status.bluetooth);
    assert_eq!(
        status_button_detail(SystemButton::Bluetooth, &status_readings()),
        "Bluetooth is off"
    );
}

#[test]
fn the_network_button_never_claims_internet_access_it_cannot_prove() {
    let state = status_state();
    ordinary_status(&state);
    let line = status_button_detail(SystemButton::Network, &status_readings());
    assert!(line.contains("Coffee house"), "{line}");
    assert!(line.contains("72%"), "{line}");
    assert!(
        !line.to_lowercase().contains("internet"),
        "an unchecked machine was described as online: {line}"
    );

    machine(
        &state,
        &ordinary_machine(),
        SystemStatus {
            network: NetworkStatus {
                internet: Some(true),
                ..connected_network()
            },
            bluetooth: BluetoothStatus::default(),
        },
    );
    assert!(
        status_button_detail(SystemButton::Network, &status_readings())
            .contains("Internet reachable")
    );
}

#[test]
fn the_microphone_says_recording_muted_and_unknown_apart() {
    let state = status_state();
    let mut machines = ordinary_machine();

    machines.activity = Some(sound::CaptureActivity {
        known: true,
        microphone_running: 1,
        ..sound::CaptureActivity::default()
    });
    status_with_sound(&state, &machines);
    let recording = status_button_detail(SystemButton::Microphone, &status_readings());
    assert!(recording.contains("USB microphone"), "{recording}");
    assert!(recording.contains("recording"), "{recording}");
    assert!(!recording.contains("muted"), "{recording}");

    // A muted microphone that still has a program attached to it. Both facts
    // are said, because muting is not the same as ending a recording.
    machines.input = Some(("USB microphone".to_owned(), true, false));
    status_with_sound(&state, &machines);
    let both = status_button_detail(SystemButton::Microphone, &status_readings());
    assert!(both.contains("muted"), "{both}");
    assert!(both.contains("recording"), "{both}");

    // A machine whose activity nobody could read says so, rather than saying
    // that nothing is recording.
    machines.activity = Some(sound::CaptureActivity::default());
    status_with_sound(&state, &machines);
    let unknown = status_button_detail(SystemButton::Microphone, &status_readings());
    assert!(
        unknown.contains("recording activity unknown"),
        "an unread activity list was reported as silence: {unknown}"
    );

    // And a monitor of an output is never called a microphone.
    machines.input = Some(("Speakers monitor".to_owned(), false, true));
    status_with_sound(&state, &machines);
    let monitor = status_button_detail(SystemButton::Microphone, &status_readings());
    assert!(
        monitor.contains("the machine's own sound"),
        "a monitor source was described as a microphone: {monitor}"
    );

    every_microphone_state_says_itself_in_the_tooltip(&state);
}

#[test]
fn the_keyboard_button_reads_the_group_the_seat_is_really_on() {
    let mut state = status_state();
    update_persistent_state(&mut state, |persistent| {
        persistent.keyboard = Some(KeyboardChoice {
            layout: "de,us,fr".to_owned(),
            variant: String::new(),
            options: String::new(),
        });
    });
    for (group, expected) in [(0, "DE"), (1, "US"), (2, "FR")] {
        state.keyboard.group = group;
        ordinary_status(&state);
        assert_eq!(keyboard_button_label(&status_readings()), expected);
        // Everything that shows a detail puts the button's name in front of
        // it, so the detail itself must not name the keyboard a second time.
        let detail = status_button_detail(SystemButton::Keyboard, &status_readings());
        assert_eq!(detail, expected);
        assert!(
            !detail.contains(status_button_name(SystemButton::Keyboard)),
            "a detail read as \"{}: {detail}\" repeats the button's own name",
            status_button_name(SystemButton::Keyboard)
        );
    }
    // A variant is part of the layout it belongs to rather than another line.
    update_persistent_state(&mut state, |persistent| {
        persistent.keyboard = Some(KeyboardChoice {
            layout: "de".to_owned(),
            variant: "nodeadkeys".to_owned(),
            options: String::new(),
        });
    });
    state.keyboard.group = 0;
    ordinary_status(&state);
    assert_eq!(
        status_button_detail(SystemButton::Keyboard, &status_readings()),
        "DE (nodeadkeys)"
    );
    update_persistent_state(&mut state, |persistent| {
        persistent.keyboard = Some(KeyboardChoice {
            layout: "de,us,fr".to_owned(),
            variant: String::new(),
            options: String::new(),
        });
    });
    // A group past the compiled list is a keymap this desktop did not
    // declare, and the first layout is the honest answer rather than a panic.
    state.keyboard.group = 9;
    ordinary_status(&state);
    assert_eq!(keyboard_button_label(&status_readings()), "DE");
}

#[test]
fn an_input_method_replaces_the_layout_on_the_one_indicator() {
    let mut state = status_state();
    update_generation_state(&mut state, |generation| {
        generation.input_method = Some(InputMethodState {
            label: "あ".to_owned(),
            detail: "Japanese input method".to_owned(),
        });
    });
    ordinary_status(&state);
    let readings = status_readings();
    assert_eq!(keyboard_button_label(&readings), "あ");
    assert!(readings.typing.input_method);
    assert_eq!(
        status_button_detail(SystemButton::Keyboard, &readings),
        "Japanese input method"
    );
    assert_eq!(
        status_output(&state, 0)
            .status
            .buttons()
            .iter()
            .filter(|button| **button == SystemButton::Keyboard)
            .count(),
        1
    );
    validate_status_feedback(&generation_state(&state)).expect("a real method's text is accepted");

    // A label that would widen its own button is refused rather than cut.
    update_generation_state(&mut state, |generation| {
        generation.input_method = Some(InputMethodState {
            label: "far too long".to_owned(),
            detail: "Japanese input method".to_owned(),
        });
    });
    assert!(validate_status_feedback(&generation_state(&state)).is_err());
}

fn press_status_button(state: DesktopState, button: SystemButton) -> (DesktopState, DesktopAction) {
    let rectangle = button_rect(&state, button);
    let at = centre_of(rectangle);
    press_button_at(state, at.x, at.y, PRIMARY_POINTER_BUTTON)
}

fn launched(action: &DesktopAction) -> Vec<String> {
    match action {
        DesktopAction::LaunchApplication { application_id, .. } => vec![application_id.clone()],
        DesktopAction::Batch { actions } => actions.iter().flat_map(launched).collect(),
        _ => Vec::new(),
    }
}

#[test]
fn the_battery_and_the_display_buttons_open_the_two_settings_pages() {
    let mut state = status_state();
    state.power.battery_percent = Some(64);
    state.power.on_battery = Some(true);
    ordinary_status(&state);
    let (state, action) = press_status_button(state, SystemButton::Battery);
    assert_eq!(action, DesktopAction::None);
    let generation = generation_state(&state);
    assert!(generation.settings.is_some(), "the panel opened");
    assert!(
        generation.power.settings_page,
        "the battery opens the Power page"
    );

    ordinary_status(&state);
    let (state, _) = press_status_button(state, SystemButton::Displays);
    let generation = generation_state(&state);
    assert!(generation.settings.is_some());
    assert!(
        !generation.power.settings_page,
        "the display button opens the Displays page"
    );

    ordinary_status(&state);
    let (state, _) = press_status_button(state, SystemButton::Displays);
    assert!(generation_state(&state).settings.is_none());
}

#[test]
fn a_control_button_starts_settings_once_however_often_it_is_pressed() {
    let (_catalog, state) = control_state();
    ordinary_status(&state);
    let (state, action) = press_status_button(state, SystemButton::Network);
    assert_eq!(launched(&action), vec![SETTINGS_APPLICATION_ID]);

    // The window has not opened yet, and every further press means the same
    // press: nothing else is started.
    ordinary_status(&state);
    let (state, second) = press_status_button(state, SystemButton::Network);
    assert!(
        launched(&second).is_empty(),
        "an impatient hand started a second window"
    );
    assert_eq!(
        generation_state(&state).activation.launches.len(),
        1,
        "the launch is remembered exactly once"
    );

    let mut state = with_window(state, SETTINGS_APPLICATION_ID, 41);
    let action = settle_activation(&mut state);
    assert_eq!(action, DesktopAction::None);
    assert!(generation_state(&state).activation.launches.is_empty());
    ordinary_status(&state);
    let (state, third) = press_status_button(state, SystemButton::Network);
    assert!(launched(&third).is_empty());
    assert_eq!(state.focused_window, Some(41));
}

#[test]
fn a_launch_that_never_opened_a_window_can_be_tried_again_at_once() {
    let (_catalog, state) = control_state();
    with_bluetooth(&state);
    let (mut state, action) = press_status_button(state, SystemButton::Bluetooth);
    assert_eq!(launched(&action), vec![SETTINGS_APPLICATION_ID]);
    // The application exited without ever mapping a window, which is what a
    // launch failure looks like from here.
    activation_application_exited(
        &mut state,
        SETTINGS_APPLICATION_ID,
        DesktopApplicationInstance::Launch { serial: 7 },
    );
    assert!(generation_state(&state).activation.launches.is_empty());
    with_bluetooth(&state);
    let (_, again) = press_status_button(state, SystemButton::Bluetooth);
    assert_eq!(launched(&again), vec![SETTINGS_APPLICATION_ID]);
}

#[test]
fn a_press_reaches_a_window_that_was_put_away_on_another_desktop() {
    let (_catalog, state) = control_state();
    let mut state = with_window(state, SETTINGS_APPLICATION_ID, 12);
    settle_virtual_desktops(&mut state);
    update_generation_state(&mut state, |generation| {
        if let Some(membership) = generation.desktops.windows.get_mut(&12) {
            membership.desktop = 1;
            membership.minimized = true;
        }
    });
    ordinary_status(&state);
    let (state, action) = press_status_button(state, SystemButton::Audio);
    assert!(launched(&action).is_empty(), "nothing new is started");
    assert_eq!(
        active_virtual_desktop(&state),
        1,
        "the desktop the window is on is switched to"
    );
    assert_eq!(state.focused_window, Some(12));
    assert!(
        window_is_shown(&state, 12),
        "a window that was put away comes back"
    );
}

#[test]
fn a_listening_application_is_told_which_section_and_device_to_show() {
    let (_catalog, state) = control_state();
    let mut state = with_window(state, SETTINGS_APPLICATION_ID, 12);
    let instance = DesktopApplicationInstance::Launch { serial: 3 };
    state.windows[0].application_instance = Some(instance);
    let ready = settings_subscribe(&mut state, 3, 99);
    assert!(
        sent_events(&ready)
            .iter()
            .any(|(request, body)| *request == 99 && body.contains(r#""event":"ready""#)),
        "a subscription is acknowledged so a window knows it is listening"
    );

    ordinary_status(&state);
    let (_, action) = press_status_button(state, SystemButton::Microphone);
    let shown = sent_events(&action);
    let (request, body) = shown
        .iter()
        .find(|(_, body)| body.contains(r#""event":"show""#))
        .expect("the window is told which section to show");
    assert_eq!(*request, 99);
    assert!(body.contains(r#""section":"inputs""#), "{body}");
    assert!(body.contains("USB microphone"), "{body}");
}

#[test]
fn a_device_that_vanished_is_named_and_never_replaced_by_its_neighbour() {
    let (_catalog, state) = control_state();
    let mut state = with_window(state, SETTINGS_APPLICATION_ID, 12);
    let instance = DesktopApplicationInstance::Launch { serial: 3 };
    state.windows[0].application_instance = Some(instance);
    ordinary_status(&state);
    let (mut state, _) = press_status_button(state, SystemButton::Audio);
    let pending = generation_state(&state).activation.pending.clone();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].section, activation::SECTION_OUTPUTS);
    assert_eq!(pending[0].device.as_deref(), Some("alsa_output.pci"));

    // The request travels by the device's own identifier, never by where it
    // stood in a list, so a machine whose devices were renumbered in between
    // simply finds nothing to reveal.
    let action = settings_subscribe(&mut state, 3, 99);
    let body = sent_events(&action)
        .into_iter()
        .find(|(_, body)| body.contains(r#""event":"show""#))
        .expect("a window that subscribes late is still told")
        .1;
    assert!(body.contains(r#""device":"alsa_output.pci""#), "{body}");
    assert!(
        generation_state(&state).activation.pending.is_empty(),
        "a section is delivered once and never again"
    );
}

/// A subscription belongs to one launch. Nothing an application says about
/// itself takes part, and a section asked for one application never reaches
/// another.
#[test]
fn a_section_asked_for_one_application_never_reaches_another() {
    let (_catalog, state) = control_state();
    let mut state = with_window(state, SETTINGS_APPLICATION_ID, 12);
    let other = DesktopApplicationInstance::Launch { serial: 4 };
    handle_activation_service_request(
        &mut state,
        77,
        OTHER_APPLICATION_ID.to_owned(),
        other,
        br#"{"operation":"subscribe","service":"app_activation","version":1}"#.to_vec(),
        false,
    );
    ordinary_status(&state);
    let (state, action) = press_status_button(state, SystemButton::Audio);
    assert!(
        sent_events(&action)
            .iter()
            .all(|(_, body)| !body.contains(r#""event":"show""#)),
        "another application was told about Settings' section"
    );
    assert_eq!(generation_state(&state).activation.pending.len(), 1);
}

#[test]
fn an_activation_subscription_this_desktop_cannot_carry_is_refused_in_words() {
    let (_catalog, mut state) = control_state();
    let instance = DesktopApplicationInstance::Launch { serial: 3 };
    for body in [
        br#"{"operation":"subscribe","service":"app_activation","version":9}"#.as_slice(),
        br#"{"operation":"listen","service":"app_activation","version":1}"#.as_slice(),
    ] {
        let action = handle_activation_service_request(
            &mut state,
            5,
            SETTINGS_APPLICATION_ID.to_owned(),
            instance,
            body.to_vec(),
            false,
        );
        let (_, body) = expect_service_reply(&action);
        let text = std::str::from_utf8(body).expect("a refusal is text");
        assert!(text.contains(r#""event":"unavailable""#), "{text}");
        assert!(text.contains("Close and reopen"), "{text}");
    }
    assert!(generation_state(&state).activation.sessions.is_empty());
}

/// A bar with room for the overflow button and not for the whole group,
/// measured from the same metrics the bar itself is laid out from.
fn narrow_state() -> DesktopState {
    let state = status_state();
    ordinary_status(&state);
    let group = status_presence()
        .group_length(BarEdge::Bottom)
        .expect("this machine offers a status group");
    let wide = state.outputs[0];
    let left_limit = virtual_desktop_controls_end(shell(wide)) + clock_margin();
    let beside_the_clock = clock_margin()
        + locale_clock_width()
        + frame_rate_gap()
        + frame_rate_box_width()
        + tray_gap();
    // One pixel short of the width the whole group needs, which is exactly
    // the bar that has to stand one button in for it.
    let width = left_limit + beside_the_clock + group - 1;
    assert!(
        width >= left_limit + beside_the_clock + status_overflow_width(),
        "this bar has to keep room for the one button that stands in"
    );
    let outputs = [Rect { width, ..wide }];
    let state = screen_state(Point { x: 10.0, y: 10.0 }, &outputs);
    ordinary_status(&state);
    state
}

#[test]
fn a_bar_with_no_room_for_the_group_offers_every_entry_in_one_menu() {
    let state = narrow_state();
    ordinary_status(&state);
    let output = status_output(&state, 0);
    let Some(StatusArea::Overflow(overflow)) = bar_status(output).status else {
        panic!("a narrow bar stands one button in for the whole group");
    };
    assert_eq!(overflow.width, status_overflow_width());
    assert!(
        overflow.width
            < output
                .status
                .group_length(BarEdge::Bottom)
                .expect("a group is offered"),
        "the overflow is what the group could not fit into"
    );
    let clock = bar_status(output).clock.expect("a bar keeps its clock");
    assert!(overflow.right() <= clock.x);
    assert!(rectangle_fits(overflow, bar_rect(output)));

    let items = status_menu_items(&status_readings());
    assert_eq!(items.len(), output.status.buttons().len());
    for (item, button) in items.iter().zip(output.status.buttons()) {
        let PanelItem::Row { action, label } = item else {
            panic!("every entry is one row that opens something");
        };
        assert_eq!(*action, button);
        assert!(
            label.starts_with(status_button_name(button)),
            "an entry is named for what it opens: {label}"
        );
    }
}

#[test]
fn an_overflow_entry_opens_exactly_what_its_button_would_have() {
    let state = narrow_state();
    ordinary_status(&state);
    let Some(StatusArea::Overflow(overflow)) = bar_status(status_output(&state, 0)).status else {
        panic!("a narrow bar stands one button in for the whole group");
    };
    let at = centre_of(overflow);
    let (state, _) = press_button_at(state.clone(), at.x, at.y, PRIMARY_POINTER_BUTTON);
    assert!(
        status_menu_state(&state).is_some(),
        "the overflow button opens the menu"
    );
    let (_, layout) = open_status_menu(&state).expect("the menu has a layout");
    let row = layout
        .rows
        .iter()
        .find(|row| row.action == SystemButton::Displays)
        .expect("the display entry is offered");
    let at = centre_of(row.rectangle);
    let (state, _) = press_button_at(state, at.x, at.y, PRIMARY_POINTER_BUTTON);
    assert!(status_menu_state(&state).is_none(), "picking closes it");
    let generation = generation_state(&state);
    assert!(generation.settings.is_some());
    assert!(!generation.power.settings_page);
}

#[test]
fn a_status_button_says_in_words_what_its_mark_says_in_a_picture() {
    let mut state = status_state();
    ordinary_status(&state);
    state.pointer = centre_of(button_rect(&state, SystemButton::Audio));
    let (index, tip) = status_tip_layout(&state).expect("a button under the pointer raises one");
    assert_eq!(index, 0);
    assert!(tip.text.contains("Headphones"), "{}", tip.text);
    assert!(tip.text.contains("42%"), "{}", tip.text);
    let bar = bar_rect(shell(state.outputs[0]));
    assert!(
        tip.panel.bottom() <= bar.y,
        "the caption stands above the bar"
    );
    assert!(rectangle_fits(tip.panel, state.outputs[0]));

    // It claims nothing: the caption never takes a press.
    refresh_scene(&mut state);
    let panel = SceneRect::from_logical(tip.panel);
    assert!(
        state
            .scene
            .iter()
            .filter(|element| element.rectangle == panel)
            .all(|element| !element.pointer_opaque),
        "the caption swallowed a press"
    );
}

fn feedback(state: &DesktopState) -> Option<FeedbackNotice> {
    generation_state(state).feedback.clone()
}

#[test]
fn a_brightness_key_updates_one_overlay_rather_than_stacking_them() {
    let mut state = status_state();
    ordinary_status(&state);
    state.power.connected = true;
    state.power.session_active = true;
    state.power.backlights = vec![seeddesk_core::desktop_protocol::Backlight {
        id: "intel_backlight".to_owned(),
        name: "intel_backlight".to_owned(),
        kind: seeddesk_core::desktop_protocol::BacklightKind::Firmware,
        percent: 50,
    }];
    let (state, action, consumed) = press_key(state, MOD_NONE, BRIGHTNESS_UP_EVDEV_CODE);
    assert!(consumed, "a brightness key never reaches a client");
    let operations = power_operations(action);
    assert!(
        operations.iter().any(|operation| matches!(operation,
            seeddesk_core::desktop_protocol::PowerOperation::Brightness { device, percent: 55, .. }
                if device == "intel_backlight")),
        "the key must request the selected panel's next level: {operations:?}"
    );
    let notice = feedback(&state).expect("the key says what it did");
    assert_eq!(notice.kind, FeedbackKind::Brightness { percent: 55 });
    assert_eq!(notice.remaining_micros, VOLUME_NOTICE_MICROS);

    let state = wake(state, VOLUME_NOTICE_MICROS / 4);
    let (state, _, _) = press_key(state, MOD_NONE, BRIGHTNESS_UP_EVDEV_CODE);
    let notice = feedback(&state).expect("the overlay is still there");
    assert_eq!(notice.kind, FeedbackKind::Brightness { percent: 60 });
    assert_eq!(
        notice.remaining_micros, VOLUME_NOTICE_MICROS,
        "a further press sets the same overlay back to its full time"
    );
    assert!(
        generation_state(&state).volume.is_none(),
        "one overlay stands at a time"
    );
    let state = wake(state, VOLUME_NOTICE_MICROS);
    assert!(feedback(&state).is_none());
}

#[test]
fn caps_lock_says_what_the_seat_holds_and_never_what_a_key_press_implied() {
    let mut state = status_state();
    ordinary_status(&state);
    // The first reading of a session says nothing: nobody pressed anything.
    state.keyboard.caps_lock = true;
    refresh_scene(&mut state);
    assert!(feedback(&state).is_none());
    assert_eq!(generation_state(&state).caps_lock, Some((true, 0)));

    state.keyboard.caps_lock = false;
    refresh_scene(&mut state);
    assert_eq!(
        feedback(&state).map(|notice| notice.kind),
        Some(FeedbackKind::CapsLock { on: false })
    );

    // A new keymap resets the seat's modifiers, and the desktop meets it
    // afresh rather than announcing a turn nobody made.
    update_generation_state(&mut state, |generation| generation.feedback = None);
    state.keyboard.epoch = 4;
    state.keyboard.caps_lock = true;
    refresh_scene(&mut state);
    assert!(
        feedback(&state).is_none(),
        "a keymap change was announced as a Caps Lock press"
    );
    assert_eq!(generation_state(&state).caps_lock, Some((true, 4)));
}

#[test]
fn the_microphone_key_reports_what_the_server_confirmed() {
    let state = status_state();
    ordinary_status(&state);
    let (state, _, consumed) = press_key(state, MOD_NONE, MICROPHONE_MUTE_EVDEV_CODE);
    assert!(consumed, "the microphone key never reaches a client");
    let request = match feedback(&state).map(|notice| notice.kind) {
        Some(FeedbackKind::Microphone(MicrophoneNotice::Working {
            request, muting, ..
        })) => {
            assert!(muting, "an unmuted input is being muted");
            request
        }
        other => panic!("the key says it is asking, not that it succeeded: {other:?}"),
    };
    assert_eq!(sound::microphone_asked_for(), Some((request, true)));
    assert!(
        state.wake_after_micros.is_some(),
        "the desktop waits for the answer rather than for the next event"
    );

    sound::stand_in_microphone_outcome(
        request,
        sound::MicrophoneOutcome::Applied {
            label: Some("USB microphone".to_owned()),
            muted: true,
        },
    );
    let state = wake(state, MICROPHONE_POLL_MICROS);
    let notice = feedback(&state).expect("the answer replaces the asking");
    assert_eq!(
        notice.kind,
        FeedbackKind::Microphone(MicrophoneNotice::Applied {
            input: Some("USB microphone".to_owned()),
            muted: true,
        })
    );
    assert_eq!(
        feedback_notice_label(&notice.kind),
        "USB microphone muted",
        "the overlay names the input it really changed"
    );
}

#[test]
fn a_microphone_key_the_server_refuses_says_so_rather_than_claiming_a_mute() {
    let state = status_state();
    ordinary_status(&state);
    let (state, _, _) = press_key(state, MOD_NONE, MICROPHONE_MUTE_EVDEV_CODE);
    let Some(FeedbackKind::Microphone(MicrophoneNotice::Working { request, .. })) =
        feedback(&state).map(|notice| notice.kind)
    else {
        panic!("the key asks before it claims anything");
    };
    sound::stand_in_microphone_outcome(request, sound::MicrophoneOutcome::Failed);
    let state = wake(state, MICROPHONE_POLL_MICROS);
    assert_eq!(
        feedback(&state).map(|notice| notice.kind),
        Some(FeedbackKind::Microphone(MicrophoneNotice::Failed))
    );

    // A server that never answers at all is a failure too, said out loud
    // rather than left as an overlay that quietly disappears.
    let state = status_state();
    ordinary_status(&state);
    let (state, _, _) = press_key(state, MOD_NONE, MICROPHONE_MUTE_EVDEV_CODE);
    let state = wake(state, MICROPHONE_WAIT_MICROS);
    assert_eq!(
        feedback(&state).map(|notice| notice.kind),
        Some(FeedbackKind::Microphone(MicrophoneNotice::Failed))
    );
}

/// A machine whose default input changed while the request was in flight has
/// not had the input somebody meant muted, and the overlay says exactly that.
#[test]
fn a_default_input_that_changed_mid_request_is_reported_as_the_change_it_was() {
    let state = status_state();
    ordinary_status(&state);
    let (state, _, _) = press_key(state, MOD_NONE, MICROPHONE_MUTE_EVDEV_CODE);
    let Some(FeedbackKind::Microphone(MicrophoneNotice::Working { request, .. })) =
        feedback(&state).map(|notice| notice.kind)
    else {
        panic!("the key asks first");
    };
    sound::stand_in_microphone_outcome(request, sound::MicrophoneOutcome::Changed);
    let state = wake(state, MICROPHONE_POLL_MICROS);
    let notice = feedback(&state).expect("the overlay is still up");
    assert_eq!(
        notice.kind,
        FeedbackKind::Microphone(MicrophoneNotice::Changed)
    );
    assert!(feedback_notice_label(&notice.kind).contains("Nothing was muted"));
}

/// Muting the default input is a change to one device. It is never a claim
/// about every microphone on the machine, and never a claim about the program
/// that is recording.
#[test]
fn the_microphone_key_and_the_microphone_button_stay_separate_things() {
    let (_catalog, state) = control_state();
    let mut machines = ordinary_machine();
    machines.activity = Some(sound::CaptureActivity {
        known: true,
        microphone_running: 1,
        ..sound::CaptureActivity::default()
    });
    status_with_sound(&state, &machines);
    let (state, action) = press_status_button(state, SystemButton::Microphone);
    assert_eq!(
        sound::microphone_asked_for(),
        None,
        "a press muted a device"
    );
    assert_eq!(launched(&action), vec![SETTINGS_APPLICATION_ID]);

    let (state, _, _) = press_key(state, MOD_NONE, MICROPHONE_MUTE_EVDEV_CODE);
    assert!(sound::microphone_asked_for().is_some());
    machines.input = Some(("USB microphone".to_owned(), true, false));
    status_with_sound(&state, &machines);
    let line = status_button_detail(SystemButton::Microphone, &status_readings());
    assert!(line.contains("muted"), "{line}");
    assert!(
        line.contains("recording"),
        "muting a device was reported as ending a recording: {line}"
    );
}

#[test]
fn a_reload_keeps_the_overlay_the_subscription_and_the_parked_section() {
    let (_catalog, state) = control_state();
    let mut state = with_window(state, SETTINGS_APPLICATION_ID, 12);
    state.windows[0].application_instance = Some(DesktopApplicationInstance::Launch { serial: 3 });
    settings_subscribe(&mut state, 3, 99);
    ordinary_status(&state);
    let (mut state, _, _) = press_key(state, MOD_NONE, MICROPHONE_MUTE_EVDEV_CODE);
    remember_section_for_test(&mut state);
    validate_private_state(&state).expect("what a reload carries is state a reload accepts");
    let carried: GenerationState =
        serde_json::from_value(state.generation_state.encode()).expect("the state round trips");
    assert_eq!(carried.activation.sessions.len(), 1);
    assert_eq!(carried.activation.pending.len(), 1);
    assert!(carried.feedback.is_some());
}

/// Parks a section for an application nothing is listening on, which is what
/// a reload has to carry: a section whose window is already subscribed leaves
/// as it is asked for.
fn remember_section_for_test(state: &mut DesktopState) {
    reach_application(
        state,
        OTHER_APPLICATION_ID,
        Some(activation::SECTION_NETWORK),
        None,
    );
}

fn sent_events(action: &DesktopAction) -> Vec<(u64, String)> {
    match action {
        DesktopAction::EstablishDesktopServiceSubscription { request, body }
        | DesktopAction::SendDesktopServiceEvent { request, body } => {
            vec![(*request, String::from_utf8_lossy(body).into_owned())]
        }
        DesktopAction::Batch { actions } => actions.iter().flat_map(sent_events).collect(),
        _ => Vec::new(),
    }
}

const OTHER_APPLICATION_ID: &str = "calculator";

fn control_catalog() -> HeldCatalog {
    hold_catalog(
        [SETTINGS_APPLICATION_ID, OTHER_APPLICATION_ID]
            .into_iter()
            .map(|id| catalog_app(id, 900, 600))
            .collect(),
    )
}

/// A desktop whose catalog really carries Settings, named by
/// the state so every request through it selects that catalog rather than the
/// empty one.
fn control_state() -> (HeldCatalog, DesktopState) {
    let catalog = control_catalog();
    let mut state = status_state();
    state.repository_catalog_id = catalog.identity.clone();
    (catalog, state)
}

fn with_window(mut state: DesktopState, application_id: &str, id: u64) -> DesktopState {
    state.windows.push(
        test_window(id, rect(100, 100, 600, 400))
            .with_app(application_id)
            .with_decoration(WindowDecoration::Server),
    );
    settle_virtual_desktops(&mut state);
    state
}

/// A display too small to draw the settings panel cannot be made to open one
/// it could neither show nor close.
#[test]
fn a_display_with_no_room_for_the_panel_opens_none() {
    let cramped = rect(0, 0, 640, 300);
    assert!(fits_bar(cramped));
    assert!(settings_layout(shell(cramped)).is_none());
    let mut state = screen_state(Point { x: 10.0, y: 10.0 }, &[cramped]);
    ordinary_status(&state);
    open_settings_page(&mut state, 0, SettingsPage::Displays, None);
    assert!(generation_state(&state).settings.is_none());
}

/// Every button leads somewhere, and the two that lead into this desktop's own
/// panel are the only two that are not an application.
#[test]
fn every_offered_button_declares_where_it_leads() {
    let state = status_state();
    ordinary_status(&state);
    let readings = status_readings();
    for button in SystemButton::ALL {
        match status_destination(button, &readings) {
            StatusDestination::Settings(_) => assert!(matches!(
                button,
                SystemButton::Displays | SystemButton::Battery
            )),
            StatusDestination::Application { application_id, .. } => {
                assert!(
                    seeddesk_core::repository_apps::valid_repository_app_id(application_id),
                    "{button:?} names {application_id:?}, which is no repository application"
                );
            }
        }
        assert!(!status_button_name(button).is_empty());
        assert!(!status_button_detail(button, &readings).is_empty());
    }
}

/// Status is read on every request (including pointer motion) and must not rewrite state when
/// unchanged, because any write copies the entire generation state.
#[test]
fn following_the_machine_does_not_rewrite_a_desktop_nobody_touched() {
    let mut state = status_state();
    ordinary_status(&state);
    refresh_scene(&mut state);
    // One request settles Caps Lock for the first time; the next must leave
    // the state exactly as it stands.
    let (settled, _) = send_answered_event(state, pointer_motion(800.0, 400.0));
    let before = settled.generation_state.encode();
    let (again, _) = send_answered_event(settled, pointer_motion(801.0, 400.0));
    assert_eq!(
        again.generation_state, before,
        "an ordinary event rewrote the desktop's own state"
    );
}

/// Every bar shows the same machine. The readings are the desktop's rather
/// than each display's, so two screens cannot disagree about the volume, and a
/// reading that changes moves a target on neither of them.
#[test]
fn every_bar_reads_the_same_machine_and_holds_the_same_places() {
    let state = screen_state(Point { x: 100.0, y: 100.0 }, &two_screens());
    ordinary_status(&state);
    let outputs = shell_outputs(&state);
    assert_eq!(outputs.len(), 2);
    let groups: Vec<Vec<(SystemButton, Rect)>> = outputs
        .iter()
        .map(|output| match bar_status(*output).status {
            Some(StatusArea::Group(group)) => {
                status_button_rects(BarEdge::Bottom, group, output.status)
            }
            other => panic!("both bars carry the whole group, not {other:?}"),
        })
        .collect();
    assert_eq!(
        groups[0]
            .iter()
            .map(|(button, rectangle)| (*button, rectangle.width))
            .collect::<Vec<_>>(),
        groups[1]
            .iter()
            .map(|(button, rectangle)| (*button, rectangle.width))
            .collect::<Vec<_>>()
    );
    // Each stands against its own screen's readings rather than the desktop's.
    for (output, placed) in outputs.iter().zip(&groups) {
        let frame_rate = bar_status(*output)
            .frame_rate
            .expect("a wide bar reserves a frame-rate box");
        let group = placed.last().expect("the group is not empty").1;
        assert_eq!(group.right() + tray_gap(), frame_rate.x);
    }

    let mut quiet = ordinary_machine();
    quiet.output = Some(sound::Reading {
        percent: 7,
        muted: true,
    });
    status_with_sound(&state, &quiet);
    let after: Vec<Vec<(SystemButton, Rect)>> = shell_outputs(&state)
        .iter()
        .map(|output| match bar_status(*output).status {
            Some(StatusArea::Group(group)) => {
                status_button_rects(BarEdge::Bottom, group, output.status)
            }
            other => panic!("both bars still carry the whole group, not {other:?}"),
        })
        .collect();
    assert_eq!(after, groups, "a reading that changed moved a click target");
    assert!(!bar_targets_settling());
}

fn settings_pair() -> DesktopState {
    let mut state = desk_state();
    state.windows.clear();
    let mut state = with_window(state, SETTINGS_APPLICATION_ID, 12);
    state.windows[0].application_instance = Some(DesktopApplicationInstance::Launch { serial: 3 });
    let mut second = state.windows[0].clone();
    second.id = 13;
    second.application_instance = Some(DesktopApplicationInstance::Launch { serial: 4 });
    state.windows.push(second);
    state
}

fn settings_subscribe(state: &mut DesktopState, serial: u64, request: u64) -> DesktopAction {
    handle_activation_service_request(
        state,
        request,
        SETTINGS_APPLICATION_ID.to_owned(),
        DesktopApplicationInstance::Launch { serial },
        br#"{"operation":"subscribe","service":"app_activation","version":1}"#.to_vec(),
        false,
    )
}

#[test]
fn section_delivery_follows_the_raised_settings_instance_in_both_subscription_orders() {
    for order in [[(3, 99), (4, 100)], [(4, 100), (3, 99)]] {
        let mut state = settings_pair();
        for (serial, request) in order {
            settings_subscribe(&mut state, serial, request);
        }
        let action = reach_application_with(
            &mut state,
            SETTINGS_APPLICATION_ID,
            Some(SECTION_NETWORK),
            None,
            |_| panic!("already mapped"),
        );
        assert_eq!(state.focused_window, Some(13));
        let events = sent_events(&action);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].0, 100);
        assert!(generation_state(&state)
            .activation_section_targets
            .is_empty());
    }
}

#[test]
fn section_binding_waits_for_its_subscriber_and_ends_on_expiry_or_instance_exit() {
    for end in [0, 1, 2] {
        let mut state = settings_pair();
        settings_subscribe(&mut state, 3, 99);
        assert_eq!(
            reach_application_with(
                &mut state,
                SETTINGS_APPLICATION_ID,
                Some(SECTION_NETWORK),
                None,
                |_| None
            ),
            DesktopAction::None
        );
        assert_eq!(generation_state(&state).activation.pending.len(), 1);
        match end {
            0 => {
                let events = settings_subscribe(&mut state, 4, 100);
                assert!(sent_events(&events)
                    .iter()
                    .any(|(request, body)| *request == 100 && body.contains("show")));
            }
            1 => {
                advance_activation(&mut state, SECTION_WAIT_MICROS);
                assert_eq!(deliver_sections(&mut state), DesktopAction::None);
            }
            _ => {
                activation_application_exited(
                    &mut state,
                    SETTINGS_APPLICATION_ID,
                    DesktopApplicationInstance::Launch { serial: 4 },
                );
            }
        }
        assert!(generation_state(&state).activation.pending.is_empty());
        assert!(generation_state(&state)
            .activation_section_targets
            .is_empty());
    }
    let mut state = settings_pair();
    state.windows[1].application_instance = None;
    settings_subscribe(&mut state, 3, 99);
    assert_eq!(
        reach_application_with(
            &mut state,
            SETTINGS_APPLICATION_ID,
            Some(SECTION_NETWORK),
            None,
            |_| None
        ),
        DesktopAction::None
    );
    assert_eq!(generation_state(&state).activation.pending.len(), 1);
}

#[test]
fn old_generation_sections_decode_and_orphan_recipient_bindings_are_reconciled() {
    let mut state = settings_pair();
    reach_application_with(
        &mut state,
        SETTINGS_APPLICATION_ID,
        Some(SECTION_NETWORK),
        None,
        |_| None,
    );
    let mut encoded = serde_json::to_value(owned_generation_state(&state)).unwrap();
    encoded
        .as_object_mut()
        .unwrap()
        .remove("activation_section_targets");
    let old: GenerationState = serde_json::from_value(encoded).unwrap();
    assert!(old.activation_section_targets.is_empty());
    update_generation_state(&mut state, |generation| {
        generation.activation.pending.clear();
    });
    settle_activation(&mut state);
    assert!(generation_state(&state)
        .activation_section_targets
        .is_empty());
    validate_private_state(&state).unwrap();
}

#[test]
fn status_overflow_selection_follows_identity_and_presence_waits_for_hover_and_release() {
    let mut state = status_state();
    ordinary_status(&state);
    state.pointer = pt(1500.0, 1000.0);
    open_status_menu_at(&mut state, 0);
    state.pointer = Point { x: 0.0, y: 0.0 };
    let original = status_readings();
    let audio = original
        .presence
        .buttons()
        .iter()
        .position(|button| *button == SystemButton::Audio)
        .unwrap();
    update_generation_state(&mut state, |generation| {
        generation.status_menu.as_mut().unwrap().selected = Some(audio)
    });
    let mut added = original.clone();
    added.presence.bluetooth = true;
    let change = adopt_status_readings(&state, added.clone());
    reconcile_status_selection(&mut state, change);
    let (_, layout) = open_status_menu(&state).unwrap();
    let selected = status_menu_state(&state).unwrap().selected.unwrap();
    assert_eq!(layout.rows[selected].action, SystemButton::Audio);
    state.pointer = pt(
        f64::from(layout.rows[selected].rectangle.x + 5),
        f64::from(layout.rows[selected].rectangle.y + 5),
    );
    assert!(press_shell_button(&state).is_some());
    let mut removed = added;
    removed.presence.bluetooth = false;
    let change = adopt_status_readings(&state, removed);
    reconcile_status_selection(&mut state, change);
    assert_eq!(
        open_status_menu(&state).unwrap().1.rows[selected].action,
        SystemButton::Audio
    );
    // Hover and the held press independently preserve the same order.
    state.pointer = Point { x: 0.0, y: 0.0 };
    apply_deferred_status_presence(&mut state);
    assert_eq!(
        open_status_menu(&state).unwrap().1.rows.len(),
        layout.rows.len()
    );
    state.pointer = pt(
        f64::from(layout.rows[selected].rectangle.x + 5),
        f64::from(layout.rows[selected].rectangle.y + 5),
    );
    assert!(release_shell_button(&state).is_some());
    apply_deferred_status_presence(&mut state);
    assert_eq!(
        open_status_menu(&state).unwrap().1.rows.len(),
        layout.rows.len()
    );
    state.pointer = Point { x: 0.0, y: 0.0 };
    apply_deferred_status_presence(&mut state);
    let (_, updated) = open_status_menu(&state).unwrap();
    assert_eq!(updated.rows.len() + 1, layout.rows.len());
    assert_eq!(
        updated.rows[status_menu_state(&state).unwrap().selected.unwrap()].action,
        SystemButton::Audio
    );
    let mut disappeared = status_readings();
    disappeared.presence.audio = false;
    let change = adopt_status_readings(&state, disappeared);
    reconcile_status_selection(&mut state, change);
    assert!(status_menu_state(&state).unwrap().selected.is_none());
    update_generation_state(&mut state, |generation| {
        generation.status_menu.as_mut().unwrap().selected = Some(1)
    });
    reset_restored_status_selection(&mut state);
    assert!(status_menu_state(&state).unwrap().selected.is_none());
}

fn microphone_tooltip(state: &DesktopState, machine: &sound::StandInMachine) -> String {
    status_with_sound(state, machine);
    status_button_detail(SystemButton::Microphone, &status_readings())
}

fn every_microphone_state_says_itself_in_the_tooltip(state: &DesktopState) {
    let unknown = sound::CaptureActivity::default();
    let running = |microphone_running, unclassified_running| sound::CaptureActivity {
        known: true,
        microphone_running,
        unclassified_running,
        ..sound::CaptureActivity::default()
    };
    let gone = sound::StandInMachine {
        output: None,
        input: None,
        server: false,
        ..ordinary_machine()
    };

    let no_server = sound::StandInMachine {
        activity: None,
        ..gone.clone()
    };
    assert_eq!(
        microphone_tooltip(state, &no_server),
        "No sound server is answering"
    );
    // Before the first attempt has finished.
    let first = sound::StandInMachine {
        checked: false,
        activity: Some(unknown),
        ..gone.clone()
    };
    assert_eq!(microphone_tooltip(state, &first), "Checking the microphone");
    let lost = sound::StandInMachine {
        activity: Some(unknown),
        ..gone
    };
    assert_eq!(
        microphone_tooltip(state, &lost),
        "The sound server has not said whether a program is recording"
    );
    let unread = sound::StandInMachine {
        activity: Some(unknown),
        ..ordinary_machine()
    };
    assert_eq!(
        microphone_tooltip(state, &unread),
        "USB microphone · recording activity unknown"
    );
    let recording = sound::StandInMachine {
        activity: Some(running(2, 0)),
        ..ordinary_machine()
    };
    assert_eq!(
        microphone_tooltip(state, &recording),
        "USB microphone · 2 applications recording"
    );
    let recording_without_input = sound::StandInMachine {
        input: None,
        activity: Some(running(1, 0)),
        ..ordinary_machine()
    };
    assert_eq!(
        microphone_tooltip(state, &recording_without_input),
        "No input device · 1 application recording"
    );
    // A running stream on an input not described yet.
    let unsure = sound::StandInMachine {
        activity: Some(sound::CaptureActivity {
            unclassified_corked: 1,
            ..running(0, 1)
        }),
        ..ordinary_machine()
    };
    assert_eq!(
        microphone_tooltip(state, &unsure),
        "USB microphone · 2 streams on an unknown input"
    );
    assert_eq!(
        microphone_tooltip(state, &ordinary_machine()),
        "USB microphone · nothing is recording"
    );
}

fn picture_holds(picture: &style_gallery::Picture, square: Rect, rgba: [u8; 4]) -> bool {
    (square.y..square.bottom()).any(|y| {
        (square.x..square.right()).any(|x| {
            let at = (y as usize * picture.width + x as usize) * 4;
            picture.pixels[at..at + 3]
                .iter()
                .zip(rgba)
                .all(|(drawn, wanted)| drawn.abs_diff(wanted) <= 6)
        })
    })
}

fn microphone_dot_square(state: &DesktopState) -> Rect {
    let group = status_group(state);
    let (_, button) = status_button_rects(BarEdge::Bottom, group, status_presence())
        .into_iter()
        .find(|(button, _)| *button == SystemButton::Microphone)
        .expect("the bar offers a microphone button");
    let half = status_mark_half();
    let dot = shell_metric(|s| s.status_dot_half);
    let (x, y) = box_center(button);
    Rect {
        x: x + half - 2 * dot,
        y: y - half,
        width: 2 * dot,
        height: 2 * dot,
    }
}

/// When kernel devices are closed and PipeWire's graph reports no mic use, the dot falls back to
/// the sound server list: red for a running mic stream regardless of default input, amber for no
/// answer or undescribed input, none when quiet or no server listens.
#[test]
fn the_microphone_dot_reflects_the_recording_list_when_devices_are_closed() {
    let red = recording_rgba();
    let amber = shell_rgba(|palette| palette.status.warning);
    assert_ne!(red, amber);
    let running = |microphone_running, unclassified_running| sound::CaptureActivity {
        known: true,
        microphone_running,
        unclassified_running,
        ..sound::CaptureActivity::default()
    };
    let cases = [
        ("recording", ordinary_machine(), running(1, 0), Some(red)),
        (
            "recording with no default input",
            sound::StandInMachine {
                input: None,
                ..ordinary_machine()
            },
            running(1, 0),
            Some(red),
        ),
        (
            "unknown",
            ordinary_machine(),
            sound::CaptureActivity::default(),
            Some(amber),
        ),
        (
            "unknown with no server answering",
            sound::StandInMachine {
                output: None,
                input: None,
                server: false,
                ..ordinary_machine()
            },
            sound::CaptureActivity::default(),
            Some(amber),
        ),
        ("unsure", ordinary_machine(), running(0, 1), Some(amber)),
        ("quiet", ordinary_machine(), running(0, 0), None),
        (
            "no server",
            sound::StandInMachine {
                output: None,
                input: None,
                server: false,
                ..ordinary_machine()
            },
            sound::CaptureActivity::NO_SERVER,
            None,
        ),
    ];
    for (name, machine, activity, dot) in cases {
        let mut state = status_state();
        status_with_sound(
            &state,
            &sound::StandInMachine {
                activity: Some(activity),
                ..machine
            },
        );
        fix_keyboard_clock(fixed_keyboard_clock() + BAR_SETTLE);
        refresh_scene(&mut state);
        let picture = style_gallery::scene_picture(&state);
        let square = microphone_dot_square(&state);
        assert_eq!(
            picture_holds(&picture, square, red),
            dot == Some(red),
            "{name}: the red dot"
        );
        assert_eq!(
            picture_holds(&picture, square, amber),
            dot == Some(amber),
            "{name}: the amber dot"
        );
    }
}

/// The bar's microphone button rectangle on output `index`.
fn microphone_button_rect(state: &DesktopState, index: usize) -> Rect {
    let output = status_output(state, index);
    let Some(StatusArea::Group(group)) = bar_status(output).status else {
        panic!("wide bar carries the status group");
    };
    status_button_rects(output.edge, group, output.status)
        .into_iter()
        .find(|(button, _)| *button == SystemButton::Microphone)
        .expect("microphone button present in status group")
        .1
}

/// On the Chrome plane while the microphone is recording or unsure, the
/// desktop copies the finished bar notice onto `appearance.foreground` in
/// front of agents' pointers, matching the bar pixel for pixel across high
/// contrast, hover, mute, scale, solid-only detail, appearance settling and
/// themed or custom bars, while staying inside the copy and foreground
/// budgets.
#[test]
fn microphone_notice_foreground_copy_matches_finished_bar_and_respects_budget() {
    use seeddesk_ui::appearance::theme::{Color, Theme};

    let _clock = StableTargetClock::new();
    let _warnings = hold_warnings(0);
    let _restore = AppearanceGuard::capture();
    struct ClearSettling;
    impl Drop for ClearSettling {
        fn drop(&mut self) {
            seeddesk_ui::appearance::settle_targets(None);
        }
    }
    let _clear_settling = ClearSettling;

    let recording_activity = sound::CaptureActivity {
        known: true,
        microphone_running: 1,
        ..sound::CaptureActivity::default()
    };
    let quiet_activity = sound::CaptureActivity {
        known: true,
        ..sound::CaptureActivity::default()
    };
    let render_overlay = |state: &DesktopState, base_rgba: [u8; 4]| {
        let output = state.outputs[0];
        let scale = state.displays[0].scale_percent;
        let base = style_gallery::scene_picture(state);
        let mut laid = base.clone();
        laid.scene(&state.appearance.foreground, &[], output, scale);
        let mut over_hostile = style_gallery::Picture::new(base.width, base.height, base_rgba);
        over_hostile.scene(&state.appearance.foreground, &[], output, scale);
        (base, laid, over_hostile)
    };
    let assert_same_picture =
        |laid: &style_gallery::Picture, base: &style_gallery::Picture, context: &str| {
            assert_eq!((laid.width, laid.height), (base.width, base.height));
            let mut diffs = 0usize;
            let mut first = None;
            for (index, (l, r)) in laid
                .pixels
                .as_chunks::<4>()
                .0
                .iter()
                .zip(base.pixels.as_chunks::<4>().0)
                .enumerate()
            {
                if l != r {
                    diffs += 1;
                    if first.is_none() {
                        first = Some((index % laid.width, index / laid.width, *l, *r));
                    }
                }
            }
            assert!(
                diffs == 0,
                "{context}: {diffs} pixel(s) differ; first at {:?}",
                first
            );
        };
    let slot_pixels = |picture: &style_gallery::Picture, rect: Rect, scale: u32| -> Vec<[u8; 4]> {
        let px = |logical: i32| {
            scene_device_pixel(i64::from(logical) * i64::from(SCENE_UNITS_PER_PIXEL), scale)
                as usize
        };
        let mut out = Vec::new();
        for y in px(rect.y)..px(rect.bottom()) {
            for x in px(rect.x)..px(rect.right()) {
                let offset = (y * picture.width + x) * 4;
                out.push(picture.pixels[offset..offset + 4].try_into().unwrap());
            }
        }
        out
    };

    // 1. Copy stands in front of an agent's pointer, every copy piece lies
    // inside the microphone button and claims no pointer.
    {
        let mut state = status_state();
        let mut win = window_at(1, "app");
        win.rectangle = rect(100, 100, 400, 300);
        state.windows = vec![win];
        state
            .remote_input
            .push(seeddesk_core::window_access::RemoteWindowInput {
                window: 1,
                paused: false,
                pointer: Some(Point { x: 40.0, y: 40.0 }),
                regions: vec![rect(100, 100, 400, 300)],
                label: "Agent".to_owned(),
                tint: 0,
            });
        status_with_sound(
            &state,
            &sound::StandInMachine {
                activity: Some(recording_activity),
                ..ordinary_machine()
            },
        );
        fix_keyboard_clock(fixed_keyboard_clock() + BAR_SETTLE);
        refresh_scene(&mut state);
        let button = microphone_button_rect(&state, 0);
        let button_scene = SceneRect::from_logical(button);
        let agent_bounds = SceneRect::from_logical(rect(100, 100, 400, 300));
        assert!(
            state
                .appearance
                .foreground
                .iter()
                .all(|el| !el.pointer_opaque),
            "foreground pieces must never claim the pointer"
        );
        let first_agent = state
            .appearance
            .foreground
            .iter()
            .position(|el| el.rectangle.intersection(agent_bounds).is_some())
            .expect("agent pointer present in foreground");
        assert!(
            first_agent > 0,
            "microphone copy must precede the agent pointer (frontmost)"
        );
        for el in &state.appearance.foreground[..first_agent] {
            assert!(
                el.rectangle.fits(button),
                "copy element {:?} escaped microphone button {button_scene:?}",
                el.rectangle
            );
        }
        assert!(
            state.appearance.foreground[first_agent..]
                .iter()
                .all(|el| el.rectangle.intersection(button_scene).is_none()),
            "all copy pieces must come before agent pointers"
        );
    }

    // 2. Laying the copy over the finished bar picture changes no pixel across
    // high contrast, hover, mute, 100%/200% scale and appearance settling.
    for high_contrast in [false, true] {
        for hovered in [false, true] {
            for muted in [false, true] {
                for scale in [100_u32, 200] {
                    for settling in [false, true] {
                        let _guard = AppearanceGuard::published(Theme::original(), |snapshot| {
                            snapshot.preferences.high_contrast = high_contrast;
                            snapshot.preferences.reduced_motion = true;
                        });
                        seeddesk_ui::appearance::settle_targets(settling.then(|| {
                            seeddesk_core::clock::behaviour() + std::time::Duration::from_secs(30)
                        }));
                        let mut state = status_state();
                        state.displays[0].scale_percent = scale;
                        state.displays[0].mode = mode(
                            (1920 * scale / 100) as i32,
                            (1080 * scale / 100) as i32,
                            60_000,
                        );
                        state.displays[0].modes = vec![state.displays[0].mode];
                        status_with_sound(
                            &state,
                            &sound::StandInMachine {
                                input: Some(("USB microphone".to_owned(), muted, false)),
                                activity: Some(recording_activity),
                                ..ordinary_machine()
                            },
                        );
                        fix_keyboard_clock(fixed_keyboard_clock() + BAR_SETTLE);
                        let button = microphone_button_rect(&state, 0);
                        state.pointer = if hovered {
                            center_of(button)
                        } else {
                            Point { x: 900.0, y: 500.0 }
                        };
                        invalidate_scene_refresh_cache();
                        refresh_scene(&mut state);
                        assert!(
                            !state.appearance.foreground.is_empty(),
                            "copy must exist (hc={high_contrast}, hover={hovered}, muted={muted}, scale={scale}, settling={settling})"
                        );
                        let (base, laid, over_hostile) = render_overlay(&state, [0, 255, 255, 255]); // theme-ratchet: content
                        assert_same_picture(
                            &laid,
                            &base,
                            &format!(
                                "copy must match finished bar pixel for pixel (hc={high_contrast}, hover={hovered}, muted={muted}, scale={scale}, settling={settling})"
                            ),
                        );
                        // Opaque backing blocks any bright program popup beneath it.
                        assert_eq!(
                            slot_pixels(&over_hostile, button, scale),
                            slot_pixels(&base, button, scale),
                            "copy must stay opaque over hostile content behind it (hc={high_contrast}, hover={hovered}, muted={muted}, scale={scale}, settling={settling})"
                        );
                    }
                }
            }
        }
    }
    seeddesk_ui::appearance::settle_targets(None);

    // 3. Solid-only detail level (marks drawn as solids rather than rasters).
    {
        let _guard = AppearanceGuard::published(Theme::original(), |snapshot| {
            snapshot.preferences.reduced_motion = true;
        });
        let mut state = status_state();
        status_with_sound(
            &state,
            &sound::StandInMachine {
                activity: Some(recording_activity),
                ..ordinary_machine()
            },
        );
        fix_keyboard_clock(fixed_keyboard_clock() + BAR_SETTLE);
        let button = microphone_button_rect(&state, 0);
        let mut comp = compose_scene_at(
            &state,
            None,
            SceneRungs::both(SceneDetail::SOLIDS),
            ScenePlane::Chrome,
        );
        if seeddesk_ui::appearance::high_contrast() {
            comp.apply_contrast();
        }
        let fg = super::scene::compose_foreground(&state, &comp);
        assert!(
            !fg.is_empty(),
            "solid-only detail still produces foreground copy"
        );
        let (elements, rasters) = comp.finalized();
        state.scene = elements;
        state.scene_rasters = rasters;
        state.appearance.foreground = fg;
        let (base, laid, over_hostile) = render_overlay(&state, [255, 0, 255, 255]); // theme-ratchet: content
        assert_same_picture(&laid, &base, "solid-only copy matches bar pixel for pixel");
        assert_eq!(
            slot_pixels(&over_hostile, button, 100),
            slot_pixels(&base, button, 100)
        );
    }

    // 4. Themed and custom / asset-repository bar themes, resting and hovered:
    // Vitrail (lifted gradient sheen), Bobbin (rounded bar buttons),
    // Archipelago (cut ones), Paper (light ground), a translucent/camouflaged
    // custom bar (falls back to built-in opaque backing) and a custom opaque
    // bar.
    {
        let red_dark = {
            let _trusted = seeddesk_ui::appearance::TrustedSurface::enter();
            recording_rgba()
        };
        let mut translucent_hostile = Theme::original();
        translucent_hostile.palette.shell.bar = Color::rgba(20, 30, 40, 128);
        translucent_hostile.palette.shell.status.recording = Color::rgb(20, 30, 40);
        let mut midtone_hostile = Theme::original();
        midtone_hostile.palette.shell.bar = Color::rgb(140, 140, 140);
        midtone_hostile.palette.shell.status.recording = midtone_hostile.palette.shell.bar;
        midtone_hostile.shape.shell.edge = 4;
        let mut custom_opaque_dark = Theme::original();
        custom_opaque_dark.palette.shell.bar = Color::rgb(18, 28, 42);
        custom_opaque_dark.palette.shell.status.recording = Color::rgb(18, 28, 42);

        let named_themes: Vec<(&str, Option<&str>, Option<Theme>)> = vec![
            ("vitrail", Some("vitrail"), None),
            ("bobbin", Some("bobbin"), None),
            ("archipelago", Some("archipelago"), None),
            ("paper", Some("paper"), None),
            ("translucent custom bar", None, Some(translucent_hostile)),
            (
                "camouflaged midtone custom bar",
                None,
                Some(midtone_hostile),
            ),
            ("custom opaque bar", None, Some(custom_opaque_dark)),
        ];
        for (name, shipped, custom) in named_themes {
            let _guard = match (shipped, custom) {
                (Some(theme_name), None) => AppearanceGuard::theme(theme_name, |snapshot| {
                    snapshot.preferences.reduced_motion = true;
                    snapshot.preferences.screen_effects = false;
                }),
                (None, Some(theme)) => AppearanceGuard::published(theme, |snapshot| {
                    snapshot.preferences.reduced_motion = true;
                    snapshot.preferences.screen_effects = false;
                }),
                _ => unreachable!(),
            };
            let mut resting = None;
            for hovered in [false, true] {
                let mut state = status_state();
                status_with_sound(
                    &state,
                    &sound::StandInMachine {
                        activity: Some(recording_activity),
                        ..ordinary_machine()
                    },
                );
                fix_keyboard_clock(fixed_keyboard_clock() + BAR_SETTLE);
                let button = microphone_button_rect(&state, 0);
                state.pointer = if hovered {
                    center_of(button)
                } else {
                    Point { x: 900.0, y: 500.0 }
                };
                invalidate_scene_refresh_cache();
                refresh_scene(&mut state);
                let square = microphone_dot_square(&state);
                assert!(
                    !state.appearance.foreground.is_empty(),
                    "{name} (hover={hovered}): microphone foreground copy must not be missing"
                );
                if hovered && matches!(name, "bobbin" | "archipelago") {
                    assert!(
                        state
                            .appearance
                            .gpu_scene
                            .scene_boxes
                            .iter()
                            .any(|placed| placed.value.shape.rectangle.fits(button)),
                        "{name}: the highlight is a placed box"
                    );
                }
                let (base, laid, over_hostile) = render_overlay(&state, [255, 0, 255, 255]); // theme-ratchet: content
                assert_same_picture(
                    &laid,
                    &base,
                    &format!("{name} (hover={hovered}): foreground copy must match finished bar pixel for pixel"),
                );
                assert_eq!(
                    slot_pixels(&over_hostile, button, 100),
                    slot_pixels(&base, button, 100),
                    "{name} (hover={hovered}): foreground copy must be opaque over hostile content"
                );
                if name != "paper" {
                    assert!(
                        picture_holds(&over_hostile, square, red_dark),
                        "{name} (hover={hovered}): recording dot must remain visible in foreground copy"
                    );
                } else {
                    // Paper uses its built-in dark-ink/light-bar red dot.
                    let paper_red = seeddesk_ui::appearance::theme::SHIPPED
                        .iter()
                        .find(|s| s.name == "paper")
                        .and_then(|s| Theme::parse(s.file).ok())
                        .unwrap()
                        .palette
                        .shell
                        .status
                        .recording
                        .premultiplied();
                    assert!(
                        picture_holds(&over_hostile, square, paper_red),
                        "paper: light-bar recording dot must remain visible in foreground copy"
                    );
                }
                let copied = slot_pixels(&over_hostile, button, 100);
                match &resting {
                    None => resting = Some(copied),
                    Some(resting) => assert_ne!(
                        resting, &copied,
                        "{name}: the foreground copy must show the hover highlight"
                    ),
                }
            }
        }
    }

    // 5. Unsure state copies the amber dot; quiet, Modal and Exclusive produce
    // no microphone copy.
    {
        let _guard = AppearanceGuard::published(Theme::original(), |snapshot| {
            snapshot.preferences.reduced_motion = true;
        });
        let amber = {
            let _trusted = seeddesk_ui::appearance::TrustedSurface::enter();
            shell_rgba(|p| p.status.warning)
        };
        let mut state = status_state();
        status_with_sound(
            &state,
            &sound::StandInMachine {
                activity: Some(sound::CaptureActivity::default()),
                ..ordinary_machine()
            },
        );
        fix_keyboard_clock(fixed_keyboard_clock() + BAR_SETTLE);
        invalidate_scene_refresh_cache();
        refresh_scene(&mut state);
        let square = microphone_dot_square(&state);
        let (_, _, over_hostile) = render_overlay(&state, [0, 0, 0, 255]); // theme-ratchet: content
        assert!(
            picture_holds(&over_hostile, square, amber),
            "unsure state must copy the amber dot onto the foreground"
        );

        // Quiet: no copy.
        status_with_sound(
            &state,
            &sound::StandInMachine {
                activity: Some(quiet_activity),
                ..ordinary_machine()
            },
        );
        invalidate_scene_refresh_cache();
        refresh_scene(&mut state);
        assert!(
            state.appearance.foreground.is_empty(),
            "quiet microphone must emit no foreground copy"
        );

        // Modal (camera plate active): no Chrome copy.
        reset_camera_awareness_view();
        let _camera = crate::camera::stand_in(one_running_camera());
        reset_camera_awareness();
        status_with_sound(
            &state,
            &sound::StandInMachine {
                activity: Some(recording_activity),
                ..ordinary_machine()
            },
        );
        invalidate_scene_refresh_cache();
        refresh_scene(&mut state);
        assert_eq!(state.appearance.scene_plane, ScenePlane::Modal);
        assert!(
            state.appearance.foreground.is_empty(),
            "Modal plane must emit no Chrome microphone copy"
        );
        drop(_camera);
        reset_camera_awareness();

        // Exclusive (lock screen): no copy.
        update_generation_state(&mut state, |g| {
            g.lock = Some(Lock::default());
        });
        invalidate_scene_refresh_cache();
        refresh_scene(&mut state);
        assert_eq!(state.appearance.scene_plane, ScenePlane::Exclusive);
        assert!(
            state.appearance.foreground.is_empty(),
            "Exclusive plane must emit no foreground copy"
        );
    }

    // 6. Budget overflow drops the microphone symbol while keeping opaque
    // backing and dot, and keeps the full foreground within MAX_CURSOR_SPANS.
    {
        let _guard = AppearanceGuard::published(Theme::original(), |snapshot| {
            snapshot.preferences.reduced_motion = true;
        });
        let red = {
            let _trusted = seeddesk_ui::appearance::TrustedSurface::enter();
            recording_rgba()
        };
        let mut state = status_state();
        let mut win = window_at(1, "app");
        win.rectangle = rect(100, 100, 400, 300);
        state.windows = vec![win];
        for index in 0..600 {
            state
                .remote_input
                .push(seeddesk_core::window_access::RemoteWindowInput {
                    window: 1,
                    paused: false,
                    pointer: Some(Point {
                        x: f64::from(20 + (index % 200)),
                        y: f64::from(20 + (index / 200) * 20),
                    }),
                    regions: vec![rect(100, 100, 400, 300)],
                    label: format!("Agent {index}"),
                    tint: 0,
                });
        }
        status_with_sound(
            &state,
            &sound::StandInMachine {
                activity: Some(recording_activity),
                ..ordinary_machine()
            },
        );
        fix_keyboard_clock(fixed_keyboard_clock() + BAR_SETTLE);
        invalidate_scene_refresh_cache();
        refresh_scene(&mut state);
        let full_copy_len = state
            .appearance
            .foreground
            .iter()
            .take_while(|el| el.rectangle.fits(microphone_button_rect(&state, 0)))
            .count();
        let full_fg = state.appearance.foreground.clone();
        assert!(full_copy_len > 20, "full copy includes symbol runs");
        assert!(state.appearance.foreground.len() <= MAX_CURSOR_SPANS);

        invalidate_scene_refresh_cache();
        with_microphone_copy_budget(full_copy_len - 1, || refresh_scene(&mut state));
        assert!(
            state.appearance.foreground.len() <= MAX_CURSOR_SPANS,
            "combined foreground must never exceed MAX_CURSOR_SPANS"
        );
        let button = microphone_button_rect(&state, 0);
        let trimmed_copy_len = state
            .appearance
            .foreground
            .iter()
            .take_while(|el| el.rectangle.fits(button))
            .count();
        assert!(
            trimmed_copy_len > 0 && trimmed_copy_len < full_copy_len,
            "budget fallback omits microphone symbol ({trimmed_copy_len} vs {full_copy_len})"
        );
        assert_ne!(state.appearance.foreground, full_fg);
        let square = microphone_dot_square(&state);
        let (_, _, over_hostile) = render_overlay(&state, [0, 255, 255, 255]); // theme-ratchet: content
        assert!(
            picture_holds(&over_hostile, square, red),
            "budget fallback must keep the recording dot"
        );
        // Opaque backing remains under the slot corner away from the dot.
        let corner = slot_pixels(
            &over_hostile,
            Rect {
                x: button.x + 2,
                y: button.bottom() - 4,
                width: 2,
                height: 2,
            },
            100,
        );
        assert!(
            corner.iter().all(|&px| px != [0, 255, 255, 255]), // theme-ratchet: content
            "budget fallback must keep the opaque backing"
        );
    }
}

/// On the Modal plane, the camera plate, each "Microphone in use" plate and
/// each screen-sharing row must contain a pointer-opaque scene element
/// covering its whole rectangle so client pointer pictures intersecting it are
/// withheld.
#[test]
fn modal_privacy_plates_and_sharing_rows_claim_the_pointer_across_their_whole_bounds() {
    let _clock = StableTargetClock::new();
    let _warnings = hold_warnings(0);
    let _restore = AppearanceGuard::capture();

    let covered_by_pointer_opaque = |state: &DesktopState, bounds: Rect| -> bool {
        let target = SceneRect::from_logical(bounds);
        state.scene.iter().any(|el| {
            el.pointer_opaque
                && el.rectangle.x <= target.x
                && el.rectangle.y <= target.y
                && el.rectangle.right() >= target.right()
                && el.rectangle.bottom() >= target.bottom()
        }) || state.scene_rasters.iter().any(|el| {
            el.pointer_opaque
                && el.rectangle.x <= target.x
                && el.rectangle.y <= target.y
                && el.rectangle.right() >= target.right()
                && el.rectangle.bottom() >= target.bottom()
        })
    };

    // 1. Camera plate.
    {
        let mut state = status_state();
        ordinary_status(&state);
        reset_camera_awareness_view();
        let _camera = crate::camera::stand_in(one_running_camera());
        reset_camera_awareness();
        refresh_scene(&mut state);
        assert_eq!(state.appearance.scene_plane, ScenePlane::Modal);
        let indicators = camera_awareness_layout(&state).indicators;
        assert!(!indicators.is_empty());
        for indicator in indicators {
            assert!(
                covered_by_pointer_opaque(&state, indicator.rectangle),
                "camera plate {:?} must be covered by a pointer-opaque element",
                indicator.rectangle
            );
        }
        drop(_camera);
        reset_camera_awareness();
    }

    // 2. "Microphone in use" plate (fullscreen window hides the bar).
    {
        let mut state = status_state();
        let mut win = window_at(1, "fullscreen");
        win.rectangle = state.outputs[0];
        win.presentation.fullscreen = true;
        state.windows = vec![win];
        state.focused_window = Some(1);
        status_with_sound(
            &state,
            &sound::StandInMachine {
                activity: Some(sound::CaptureActivity {
                    known: true,
                    microphone_running: 1,
                    ..sound::CaptureActivity::default()
                }),
                ..ordinary_machine()
            },
        );
        fix_keyboard_clock(fixed_keyboard_clock() + BAR_SETTLE);
        refresh_scene(&mut state);
        assert_eq!(state.appearance.scene_plane, ScenePlane::Modal);
        let plates = camera_awareness_layout(&state).microphone;
        assert!(!plates.is_empty());
        for plate in plates {
            assert!(
                covered_by_pointer_opaque(&state, plate.rectangle),
                "microphone plate {:?} must be covered by a pointer-opaque element",
                plate.rectangle
            );
        }
    }

    // 3. Screen-sharing rows.
    {
        let mut state = active_portal_capture_state();
        ordinary_status(&state);
        refresh_scene(&mut state);
        assert_eq!(state.appearance.scene_plane, ScenePlane::Modal);
        let rows = portal_indicator_rows(&state);
        assert!(!rows.is_empty());
        for row in rows {
            assert!(
                covered_by_pointer_opaque(&state, row.rectangle),
                "sharing row {:?} must be covered by a pointer-opaque element",
                row.rectangle
            );
        }
    }
}

// -----------------------------------------------------------------------
// The plate that stands in for a microphone mark nobody can see
// -----------------------------------------------------------------------

/// One display's states for the plate test: what hides its bar's microphone
/// mark, if anything, with that display's microphone readings taken.
fn plate_display(hiding: &str, activity: sound::CaptureActivity) -> DesktopState {
    let machine = sound::StandInMachine {
        activity: Some(activity),
        ..ordinary_machine()
    };
    let mut state = match hiding {
        "overflow" => narrow_state(),
        "covered" => {
            let mut state = desk_state();
            let window = state.focused_window.expect("a focused window");
            fullscreen_window(&mut state, window);
            state
        }
        "hidden" => {
            // The primary display always keeps its bar, so the display whose
            // bar the person hid is the first one, with the second primary.
            let mut state = two_desk_state();
            state.displays[0].primary = false;
            state.displays[1].primary = true;
            let name = state.displays[0].name.clone();
            update_persistent_state(&mut state, |persistent| {
                persistent.hidden_bars.insert(name);
            });
            state
        }
        _ => status_state(),
    };
    status_with_sound(&state, &machine);
    let output = status_output(&state, 0);
    let hidden = match hiding {
        "overflow" => matches!(bar_status(output).status, Some(StatusArea::Overflow(_))),
        "covered" | "hidden" => !output.shows_bar(),
        _ => matches!(bar_status(output).status, Some(StatusArea::Group(_))),
    };
    assert!(hidden, "{hiding}: the display is set up as named");
    fix_keyboard_clock(fixed_keyboard_clock() + BAR_SETTLE);
    refresh_scene(&mut state);
    state
}

/// Whenever the bar's mic mark is obscured (fullscreen window, hidden bar, or overflow menu), a
/// 'Microphone in use' plate mirrors its red or amber dot; when visible or idle, no plate is shown.
#[test]
fn a_microphone_plate_stands_in_where_the_bars_mark_cannot_be_seen() {
    let red = recording_rgba();
    let amber = shell_rgba(|palette| palette.status.warning);
    let recording = sound::CaptureActivity {
        known: true,
        microphone_running: 1,
        ..sound::CaptureActivity::default()
    };
    let quiet = sound::CaptureActivity {
        known: true,
        ..sound::CaptureActivity::default()
    };
    for hiding in ["covered", "hidden", "overflow", "shown"] {
        for (activity, tone) in [
            (recording, Some((MicrophoneDot::Recording, red))),
            (
                sound::CaptureActivity::default(),
                Some((MicrophoneDot::Unsure, amber)),
            ),
            (quiet, None),
        ] {
            let state = plate_display(hiding, activity);
            let plates = camera_awareness_layout(&state).microphone;
            let wanted = tone.filter(|_| hiding != "shown");
            assert_eq!(
                plates.iter().map(|plate| plate.dot).collect::<Vec<_>>(),
                wanted.map(|(dot, _)| dot).into_iter().collect::<Vec<_>>(),
                "{hiding}, {activity:?}"
            );
            let picture = style_gallery::scene_picture(&state);
            if let (Some(plate), Some((_, rgba))) = (plates.first(), wanted) {
                let dot = Rect {
                    x: plate.rectangle.x + 6,
                    y: plate.rectangle.y + (plate.rectangle.height - 8) / 2,
                    width: 8,
                    height: 8,
                };
                assert!(
                    picture_holds(&picture, dot, rgba),
                    "{hiding}: the plate's dot"
                );
                assert!(
                    state.outputs[0].contains(Point {
                        x: f64::from(plate.rectangle.x),
                        y: f64::from(plate.rectangle.bottom() - 1),
                    }),
                    "{hiding}: the plate stands on its display"
                );
                // The plate takes no input: a press there is not the desktop's.
                assert!(!camera_awareness_claims(
                    &state,
                    Point {
                        x: f64::from(plate.rectangle.x + 2),
                        y: f64::from(plate.rectangle.y + 2),
                    }
                ));
            }
        }
    }
}

#[test]
fn an_open_kernel_microphone_draws_amber_until_listed_and_keeps_red_when_recording() {
    let red = recording_rgba();
    let amber = shell_rgba(|palette| palette.status.warning);
    let quiet = sound::CaptureActivity {
        known: true,
        ..sound::CaptureActivity::default()
    };
    let recording = sound::CaptureActivity {
        known: true,
        microphone_running: 1,
        ..sound::CaptureActivity::default()
    };
    let no_server_machine = sound::StandInMachine {
        output: None,
        input: None,
        activity: Some(sound::CaptureActivity::NO_SERVER),
        server: false,
        ..ordinary_machine()
    };

    crate::open_devices::stand_in_microphones(crate::open_devices::OpenMicrophones {
        open: true,
        ..Default::default()
    });
    let mut state = status_state();
    status_with_sound(
        &state,
        &sound::StandInMachine {
            activity: Some(quiet),
            ..ordinary_machine()
        },
    );
    fix_keyboard_clock(fixed_keyboard_clock() + BAR_SETTLE);
    refresh_scene(&mut state);
    let picture = style_gallery::scene_picture(&state);
    let square = microphone_dot_square(&state);
    assert!(picture_holds(&picture, square, amber));
    assert!(!picture_holds(&picture, square, red));
    let tip = status_button_detail(SystemButton::Microphone, &status_readings());
    assert!(
        tip.contains("a microphone is open, but no recording is listed"),
        "{tip}"
    );
    assert!(!tip.contains("nothing is recording"), "{tip}");

    let covered = plate_display("covered", quiet);
    let plates = camera_awareness_layout(&covered).microphone;
    assert_eq!(
        plates.iter().map(|plate| plate.dot).collect::<Vec<_>>(),
        vec![MicrophoneDot::Unsure]
    );

    let mut state = status_state();
    status_with_sound(&state, &no_server_machine);
    fix_keyboard_clock(fixed_keyboard_clock() + BAR_SETTLE);
    refresh_scene(&mut state);
    let picture = style_gallery::scene_picture(&state);
    let square = microphone_dot_square(&state);
    assert!(picture_holds(&picture, square, amber));
    assert!(!picture_holds(&picture, square, red));
    let tip = status_button_detail(SystemButton::Microphone, &status_readings());
    assert_eq!(
        tip,
        "No sound server is answering · a microphone is open, but no recording is listed"
    );
    let mut covered_no_server = desk_state();
    let window = covered_no_server.focused_window.expect("a focused window");
    fullscreen_window(&mut covered_no_server, window);
    status_with_sound(&covered_no_server, &no_server_machine);
    fix_keyboard_clock(fixed_keyboard_clock() + BAR_SETTLE);
    refresh_scene(&mut covered_no_server);
    assert_eq!(
        camera_awareness_layout(&covered_no_server)
            .microphone
            .iter()
            .map(|plate| plate.dot)
            .collect::<Vec<_>>(),
        vec![MicrophoneDot::Unsure]
    );

    let mut state = status_state();
    status_with_sound(
        &state,
        &sound::StandInMachine {
            activity: Some(recording),
            ..ordinary_machine()
        },
    );
    fix_keyboard_clock(fixed_keyboard_clock() + BAR_SETTLE);
    refresh_scene(&mut state);
    let picture = style_gallery::scene_picture(&state);
    let square = microphone_dot_square(&state);
    assert!(picture_holds(&picture, square, red));
    assert!(!picture_holds(&picture, square, amber));
    let tip = status_button_detail(SystemButton::Microphone, &status_readings());
    assert!(tip.contains("1 application recording"), "{tip}");
    assert!(
        !tip.contains("a microphone is open, but no recording is listed"),
        "{tip}"
    );

    let covered = plate_display("covered", recording);
    assert_eq!(
        camera_awareness_layout(&covered)
            .microphone
            .iter()
            .map(|plate| plate.dot)
            .collect::<Vec<_>>(),
        vec![MicrophoneDot::Recording]
    );
}

#[test]
fn a_brief_kernel_microphone_opening_holds_amber_for_three_seconds_and_renews() {
    let amber = shell_rgba(|palette| palette.status.warning);
    let start = fixed_keyboard_clock();
    fix_keyboard_clock(start);

    crate::open_devices::stand_in_microphones(crate::open_devices::OpenMicrophones {
        opened: true,
        ..Default::default()
    });
    let mut state = status_state();
    ordinary_status(&state);
    assert_eq!(status_microphone_dot(), Some(MicrophoneDot::Unsure));

    fix_keyboard_clock(start + Duration::from_secs(3) - Duration::from_micros(1));
    let _ = refresh_status(&state);
    refresh_scene(&mut state);
    assert_eq!(status_microphone_dot(), Some(MicrophoneDot::Unsure));
    let picture = style_gallery::scene_picture(&state);
    assert!(picture_holds(
        &picture,
        microphone_dot_square(&state),
        amber
    ));

    let mut covered = desk_state();
    let window = covered.focused_window.expect("a focused window");
    fullscreen_window(&mut covered, window);
    refresh_scene(&mut covered);
    assert_eq!(
        camera_awareness_layout(&covered)
            .microphone
            .iter()
            .map(|plate| plate.dot)
            .collect::<Vec<_>>(),
        vec![MicrophoneDot::Unsure]
    );

    fix_keyboard_clock(start + Duration::from_secs(3));
    let _ = refresh_status(&state);
    refresh_scene(&mut state);
    assert_eq!(status_microphone_dot(), None);
    let picture = style_gallery::scene_picture(&state);
    assert!(!picture_holds(
        &picture,
        microphone_dot_square(&state),
        amber
    ));
    assert!(camera_awareness_layout(&covered).microphone.is_empty());

    let second = start + Duration::from_secs(3);
    crate::open_devices::stand_in_microphones(crate::open_devices::OpenMicrophones {
        opened: true,
        ..Default::default()
    });
    let _ = refresh_status(&state);
    assert_eq!(status_microphone_dot(), Some(MicrophoneDot::Unsure));

    let renew_at = second + Duration::from_secs(2);
    fix_keyboard_clock(renew_at);
    crate::open_devices::stand_in_microphones(crate::open_devices::OpenMicrophones {
        opened: true,
        ..Default::default()
    });
    let _ = refresh_status(&state);
    assert_eq!(status_microphone_dot(), Some(MicrophoneDot::Unsure));

    fix_keyboard_clock(renew_at + Duration::from_secs(3) - Duration::from_micros(1));
    let _ = refresh_status(&state);
    assert_eq!(status_microphone_dot(), Some(MicrophoneDot::Unsure));

    fix_keyboard_clock(renew_at + Duration::from_secs(3));
    let _ = refresh_status(&state);
    assert_eq!(status_microphone_dot(), None);
}

#[test]
fn an_unchecked_kernel_microphone_draws_amber_with_its_own_tooltip_line() {
    let amber = shell_rgba(|palette| palette.status.warning);
    let unknown = sound::CaptureActivity::default();
    let quiet = sound::CaptureActivity {
        known: true,
        ..sound::CaptureActivity::default()
    };

    crate::open_devices::stand_in_microphones(crate::open_devices::OpenMicrophones {
        unchecked: true,
        ..Default::default()
    });

    let mut state = status_state();
    status_with_sound(
        &state,
        &sound::StandInMachine {
            activity: Some(unknown),
            ..ordinary_machine()
        },
    );
    fix_keyboard_clock(fixed_keyboard_clock() + BAR_SETTLE);
    refresh_scene(&mut state);
    let picture = style_gallery::scene_picture(&state);
    assert!(picture_holds(
        &picture,
        microphone_dot_square(&state),
        amber
    ));
    let tip = status_button_detail(SystemButton::Microphone, &status_readings());
    assert!(
        tip.contains("Microphone use cannot be fully checked"),
        "{tip}"
    );
    assert!(!tip.contains("recording activity unknown"), "{tip}");

    status_with_sound(
        &state,
        &sound::StandInMachine {
            activity: Some(quiet),
            ..ordinary_machine()
        },
    );
    let tip = status_button_detail(SystemButton::Microphone, &status_readings());
    assert!(
        tip.contains("Microphone use cannot be fully checked"),
        "{tip}"
    );
    assert!(!tip.contains("nothing is recording"), "{tip}");

    let covered = plate_display("covered", quiet);
    assert_eq!(
        camera_awareness_layout(&covered)
            .microphone
            .iter()
            .map(|plate| plate.dot)
            .collect::<Vec<_>>(),
        vec![MicrophoneDot::Unsure]
    );
}

#[test]
fn a_brief_recording_holds_red_and_plate_for_three_seconds_with_quiet_tooltip() {
    let red = recording_rgba();
    let amber = shell_rgba(|palette| palette.status.warning);
    let quiet = sound::CaptureActivity {
        known: true,
        ..sound::CaptureActivity::default()
    };
    let recording = sound::CaptureActivity {
        known: true,
        microphone_running: 1,
        ..sound::CaptureActivity::default()
    };
    let start = fixed_keyboard_clock() + BAR_SETTLE;
    fix_keyboard_clock(start);

    // Covered display so both the bar's reading and the plate are checked.
    let mut state = plate_display("covered", recording);
    assert_eq!(status_microphone_dot(), Some(MicrophoneDot::Recording));
    // While the recording is live, no hold wake is needed.
    assert_eq!(state.wake_after_micros, None);

    crate::sound::stand_in_machine(&sound::StandInMachine {
        activity: Some(quiet),
        ..ordinary_machine()
    });
    let _ = refresh_status(&state);
    refresh_scene(&mut state);
    assert_eq!(status_microphone_dot(), Some(MicrophoneDot::Recording));
    assert_eq!(
        camera_awareness_layout(&state)
            .microphone
            .iter()
            .map(|plate| plate.dot)
            .collect::<Vec<_>>(),
        vec![MicrophoneDot::Recording]
    );
    let tip = status_button_detail(SystemButton::Microphone, &status_readings());
    assert!(tip.contains("nothing is recording"), "{tip}");
    assert!(
        state.wake_after_micros.is_some(),
        "a held dot above the live activity must schedule a wake"
    );

    fix_keyboard_clock(start + Duration::from_secs(3) - Duration::from_micros(1));
    let _ = refresh_status(&state);
    refresh_scene(&mut state);
    assert_eq!(status_microphone_dot(), Some(MicrophoneDot::Recording));
    assert_eq!(
        camera_awareness_layout(&state)
            .microphone
            .iter()
            .map(|plate| plate.dot)
            .collect::<Vec<_>>(),
        vec![MicrophoneDot::Recording]
    );
    assert!(state.wake_after_micros.is_some());

    let mut bar = status_state();
    let _ = refresh_status(&bar);
    refresh_scene(&mut bar);
    let picture = style_gallery::scene_picture(&bar);
    let square = microphone_dot_square(&bar);
    assert!(picture_holds(&picture, square, red));
    assert!(!picture_holds(&picture, square, amber));

    fix_keyboard_clock(start + Duration::from_secs(3));
    let _ = refresh_status(&state);
    refresh_scene(&mut state);
    assert_eq!(status_microphone_dot(), None);
    assert!(camera_awareness_layout(&state).microphone.is_empty());
    assert_eq!(state.wake_after_micros, None);
}

#[test]
fn a_stale_list_holds_amber_for_three_seconds_with_unknown_tooltip() {
    let quiet = sound::CaptureActivity {
        known: true,
        ..sound::CaptureActivity::default()
    };
    let changed = sound::CaptureActivity {
        known: true,
        changed: true,
        ..sound::CaptureActivity::default()
    };
    let start = fixed_keyboard_clock() + BAR_SETTLE;
    fix_keyboard_clock(start);
    let mut state = status_state();
    status_with_sound(
        &state,
        &sound::StandInMachine {
            activity: Some(changed),
            ..ordinary_machine()
        },
    );
    refresh_scene(&mut state);
    assert_eq!(status_microphone_dot(), Some(MicrophoneDot::Unsure));
    // Live `changed` equals held dot, so no hold wake is requested yet.
    assert_eq!(state.wake_after_micros, None);

    crate::sound::stand_in_machine(&sound::StandInMachine {
        activity: Some(quiet),
        ..ordinary_machine()
    });
    let _ = refresh_status(&state);
    refresh_scene(&mut state);
    assert_eq!(status_microphone_dot(), Some(MicrophoneDot::Unsure));
    let tip = status_button_detail(SystemButton::Microphone, &status_readings());
    assert!(tip.contains("recording activity unknown"), "{tip}");
    assert!(!tip.contains("nothing is recording"), "{tip}");
    assert!(state.wake_after_micros.is_some());

    fix_keyboard_clock(start + Duration::from_secs(3) - Duration::from_micros(1));
    let _ = refresh_status(&state);
    refresh_scene(&mut state);
    assert_eq!(status_microphone_dot(), Some(MicrophoneDot::Unsure));
    let tip = status_button_detail(SystemButton::Microphone, &status_readings());
    assert!(tip.contains("recording activity unknown"), "{tip}");

    fix_keyboard_clock(start + Duration::from_secs(3));
    let _ = refresh_status(&state);
    refresh_scene(&mut state);
    assert_eq!(status_microphone_dot(), None);
    let tip = status_button_detail(SystemButton::Microphone, &status_readings());
    assert!(tip.contains("nothing is recording"), "{tip}");
    assert!(!tip.contains("recording activity unknown"), "{tip}");
    assert_eq!(state.wake_after_micros, None);
}

#[test]
fn amber_evidence_during_a_red_hold_shows_after_red_ends() {
    let quiet = sound::CaptureActivity {
        known: true,
        ..sound::CaptureActivity::default()
    };
    let recording = sound::CaptureActivity {
        known: true,
        microphone_running: 1,
        ..sound::CaptureActivity::default()
    };
    let changed = sound::CaptureActivity {
        known: true,
        changed: true,
        ..sound::CaptureActivity::default()
    };
    let start = fixed_keyboard_clock() + BAR_SETTLE;
    fix_keyboard_clock(start);
    let mut state = status_state();
    status_with_sound(
        &state,
        &sound::StandInMachine {
            activity: Some(recording),
            ..ordinary_machine()
        },
    );
    assert_eq!(status_microphone_dot(), Some(MicrophoneDot::Recording));

    // At t = 2 s, `changed` arrives and then settles to quiet: red holds until
    // t = 3 s, amber holds until t = 5 s.
    fix_keyboard_clock(start + Duration::from_secs(2));
    crate::sound::stand_in_machine(&sound::StandInMachine {
        activity: Some(changed),
        ..ordinary_machine()
    });
    let _ = refresh_status(&state);
    crate::sound::stand_in_machine(&sound::StandInMachine {
        activity: Some(quiet),
        ..ordinary_machine()
    });
    let _ = refresh_status(&state);
    refresh_scene(&mut state);
    assert_eq!(status_microphone_dot(), Some(MicrophoneDot::Recording));
    assert_eq!(state.wake_after_micros, Some(1_000_000));

    fix_keyboard_clock(start + Duration::from_secs(3) - Duration::from_micros(1));
    let _ = refresh_status(&state);
    assert_eq!(status_microphone_dot(), Some(MicrophoneDot::Recording));

    fix_keyboard_clock(start + Duration::from_secs(3));
    let _ = refresh_status(&state);
    refresh_scene(&mut state);
    assert_eq!(status_microphone_dot(), Some(MicrophoneDot::Unsure));
    assert_eq!(state.wake_after_micros, Some(2_000_000));

    fix_keyboard_clock(start + Duration::from_secs(5) - Duration::from_micros(1));
    let _ = refresh_status(&state);
    assert_eq!(status_microphone_dot(), Some(MicrophoneDot::Unsure));

    fix_keyboard_clock(start + Duration::from_secs(5));
    let _ = refresh_status(&state);
    refresh_scene(&mut state);
    assert_eq!(status_microphone_dot(), None);
    assert_eq!(state.wake_after_micros, None);
}

#[test]
fn unknown_activity_and_no_server_are_not_held_and_steady_recording_requests_no_wake() {
    let quiet = sound::CaptureActivity {
        known: true,
        ..sound::CaptureActivity::default()
    };
    let recording = sound::CaptureActivity {
        known: true,
        microphone_running: 1,
        ..sound::CaptureActivity::default()
    };
    let start = fixed_keyboard_clock() + BAR_SETTLE;
    fix_keyboard_clock(start);
    let mut state = status_state();

    status_with_sound(
        &state,
        &sound::StandInMachine {
            output: None,
            input: None,
            server: false,
            activity: Some(sound::CaptureActivity::NO_SERVER),
            ..ordinary_machine()
        },
    );
    refresh_scene(&mut state);
    assert_eq!(status_microphone_dot(), None);
    assert_eq!(state.wake_after_micros, None);

    // `!known` alone shows amber while it stands, then drops immediately on a
    // quiet reading with no hold.
    status_with_sound(
        &state,
        &sound::StandInMachine {
            activity: Some(sound::CaptureActivity::default()),
            ..ordinary_machine()
        },
    );
    assert_eq!(status_microphone_dot(), Some(MicrophoneDot::Unsure));
    crate::sound::stand_in_machine(&sound::StandInMachine {
        activity: Some(quiet),
        ..ordinary_machine()
    });
    let _ = refresh_status(&state);
    refresh_scene(&mut state);
    assert_eq!(status_microphone_dot(), None);
    assert_eq!(state.wake_after_micros, None);

    status_with_sound(
        &state,
        &sound::StandInMachine {
            activity: Some(recording),
            ..ordinary_machine()
        },
    );
    refresh_scene(&mut state);
    assert_eq!(status_microphone_dot(), Some(MicrophoneDot::Recording));
    assert_eq!(state.wake_after_micros, None);
}

#[test]
fn kernel_open_microphone_requests_no_hold_wake_and_follows_after_red_hold_ends() {
    let quiet = sound::CaptureActivity {
        known: true,
        ..sound::CaptureActivity::default()
    };
    let recording = sound::CaptureActivity {
        known: true,
        microphone_running: 1,
        ..sound::CaptureActivity::default()
    };
    let start = fixed_keyboard_clock() + BAR_SETTLE;
    fix_keyboard_clock(start);
    let mut state = status_state();

    // An open kernel microphone with a quiet sound-server list draws amber and
    // asks for no hold wake before or after 3 s.
    crate::open_devices::stand_in_microphones(crate::open_devices::OpenMicrophones {
        open: true,
        opened: false,
        unchecked: false,
    });
    status_with_sound(
        &state,
        &sound::StandInMachine {
            activity: Some(quiet),
            ..ordinary_machine()
        },
    );
    refresh_scene(&mut state);
    assert_eq!(status_microphone_dot(), Some(MicrophoneDot::Unsure));
    assert_eq!(state.wake_after_micros, None);

    fix_keyboard_clock(start + Duration::from_secs(4));
    let _ = refresh_status(&state);
    refresh_scene(&mut state);
    assert_eq!(status_microphone_dot(), Some(MicrophoneDot::Unsure));
    assert_eq!(state.wake_after_micros, None);

    // A listed recording that ends while `open` stays requests one wake for
    // the end of the red hold, then settles to amber without a further wake.
    let recorded_at = start + Duration::from_secs(5);
    fix_keyboard_clock(recorded_at);
    crate::sound::stand_in_machine(&sound::StandInMachine {
        activity: Some(recording),
        ..ordinary_machine()
    });
    let _ = refresh_status(&state);
    crate::sound::stand_in_machine(&sound::StandInMachine {
        activity: Some(quiet),
        ..ordinary_machine()
    });
    let _ = refresh_status(&state);
    refresh_scene(&mut state);
    assert_eq!(status_microphone_dot(), Some(MicrophoneDot::Recording));
    assert_eq!(state.wake_after_micros, Some(3_000_000));

    fix_keyboard_clock(recorded_at + Duration::from_secs(3));
    let _ = refresh_status(&state);
    refresh_scene(&mut state);
    assert_eq!(status_microphone_dot(), Some(MicrophoneDot::Unsure));
    assert_eq!(state.wake_after_micros, None);
}

fn locked_with_input(muted: bool) -> DesktopState {
    let mut state = status_state();
    status_with_sound(
        &state,
        &sound::StandInMachine {
            input: Some(("USB microphone".to_owned(), muted, false)),
            ..ordinary_machine()
        },
    );
    update_generation_state(&mut state, |generation| {
        generation.lock = Some(Lock::default());
    });
    state
}

fn microphone_request(state: &DesktopState, muting: bool) -> u64 {
    match feedback(state).map(|notice| notice.kind) {
        Some(FeedbackKind::Microphone(MicrophoneNotice::Working {
            request,
            muting: asked,
            ..
        })) => {
            assert_eq!(asked, muting, "the notice says which way it is asking");
            request
        }
        other => panic!("the key says it is asking: {other:?}"),
    }
}

/// Behind the lock the microphone key only mutes: an input already muted is
/// asked to mute again, never to open.
#[test]
fn behind_the_lock_the_microphone_key_only_mutes() {
    let state = locked_with_input(true);
    let (state, _, consumed) = press_key(state, MOD_NONE, MICROPHONE_MUTE_EVDEV_CODE);
    assert!(consumed, "the microphone key never reaches a client");
    let request = microphone_request(&state, true);
    assert_eq!(sound::microphone_asked_for(), Some((request, true)));
    assert!(
        owned_generation_state(&state).locked(),
        "and the screen is still locked"
    );
    assert_eq!(lock_secret_length(), 0, "nothing was typed at the field");

    sound::stand_in_microphone_outcome(
        request,
        sound::MicrophoneOutcome::Applied {
            label: Some("USB microphone".to_owned()),
            muted: true,
        },
    );
    let state = wake(state, MICROPHONE_POLL_MICROS);
    let notice = feedback(&state).expect("the answer replaces the asking");
    assert_eq!(feedback_notice_label(&notice.kind), "USB microphone muted");
}

#[test]
fn behind_the_lock_the_microphone_key_still_mutes_an_open_microphone() {
    let state = locked_with_input(false);
    let (state, _, consumed) = press_key(state, MOD_NONE, MICROPHONE_MUTE_EVDEV_CODE);
    assert!(consumed);
    let request = microphone_request(&state, true);
    assert_eq!(sound::microphone_asked_for(), Some((request, true)));
}

#[test]
fn unlocked_the_microphone_key_unmutes_a_muted_microphone() {
    let state = status_state();
    status_with_sound(
        &state,
        &sound::StandInMachine {
            input: Some(("USB microphone".to_owned(), true, false)),
            ..ordinary_machine()
        },
    );
    let (state, _, consumed) = press_key(state, MOD_NONE, MICROPHONE_MUTE_EVDEV_CODE);
    assert!(consumed);
    let request = microphone_request(&state, false);
    assert_eq!(sound::microphone_asked_for(), Some((request, false)));
}

#[test]
fn pipewire_graph_drives_microphone_dot_plate_and_tooltip() {
    use crate::camera::{
        CameraCoverage, CameraServer, CameraSnapshot, MicrophoneStarts, MicrophoneUse,
    };

    struct Cleanup;
    impl Drop for Cleanup {
        fn drop(&mut self) {
            crate::sound::stand_in_on_pipewire(false);
            crate::open_devices::stand_in_microphones(
                crate::open_devices::OpenMicrophones::default(),
            );
            reset_camera_awareness();
            forget_microphone_hold();
        }
    }

    let _cleanup = Cleanup;
    let red = recording_rgba();
    let amber = shell_rgba(|palette| palette.status.warning);
    let quiet = sound::CaptureActivity {
        known: true,
        ..sound::CaptureActivity::default()
    };
    let observed = |microphones: MicrophoneUse| CameraSnapshot {
        coverage: CameraCoverage::Observed,
        server: Some(CameraServer {
            connection: 1,
            cookie: 17,
        }),
        microphones,
        ..CameraSnapshot::default()
    };

    let fixture = crate::camera::stand_in(observed(MicrophoneUse::default()));
    reset_camera_awareness();
    crate::open_devices::stand_in_microphones(crate::open_devices::OpenMicrophones::default());

    let bar_dot = |state: &mut DesktopState| -> (bool, bool) {
        fix_keyboard_clock(fixed_keyboard_clock() + BAR_SETTLE);
        refresh_scene(state);
        let picture = style_gallery::scene_picture(state);
        let square = microphone_dot_square(state);
        (
            picture_holds(&picture, square, red),
            picture_holds(&picture, square, amber),
        )
    };

    fixture.publish(observed(MicrophoneUse {
        recording: 1,
        ..MicrophoneUse::default()
    }));
    assert!(refresh_camera_awareness());
    let mut state = status_state();
    status_with_sound(
        &state,
        &sound::StandInMachine {
            activity: Some(quiet),
            ..ordinary_machine()
        },
    );
    assert_eq!(bar_dot(&mut state), (true, false));
    assert_eq!(state.wake_after_micros, None);
    let tip = status_button_detail(SystemButton::Microphone, &status_readings());
    assert!(tip.contains("1 application recording"), "{tip}");
    let covered = plate_display("covered", quiet);
    assert_eq!(
        camera_awareness_layout(&covered)
            .microphone
            .iter()
            .map(|plate| plate.dot)
            .collect::<Vec<_>>(),
        vec![MicrophoneDot::Recording]
    );

    // Also red with "1 application recording" when the list calls that stream idle.
    let idle_listed = sound::CaptureActivity {
        known: true,
        microphone_corked: 1,
        ..sound::CaptureActivity::default()
    };
    status_with_sound(
        &state,
        &sound::StandInMachine {
            activity: Some(idle_listed),
            ..ordinary_machine()
        },
    );
    assert_eq!(bar_dot(&mut state), (true, false));
    let tip = status_button_detail(SystemButton::Microphone, &status_readings());
    assert!(tip.contains("1 application recording"), "{tip}");

    fixture.publish(observed(MicrophoneUse {
        unlisted: 1,
        ..MicrophoneUse::default()
    }));
    assert!(refresh_camera_awareness());
    status_with_sound(
        &state,
        &sound::StandInMachine {
            activity: Some(quiet),
            ..ordinary_machine()
        },
    );
    assert_eq!(bar_dot(&mut state), (false, true));
    let tip = status_button_detail(SystemButton::Microphone, &status_readings());
    assert!(
        tip.contains("1 input in use by an unknown program"),
        "{tip}"
    );
    assert!(!tip.contains("nothing is recording"), "{tip}");
    let covered = plate_display("covered", quiet);
    assert_eq!(
        camera_awareness_layout(&covered)
            .microphone
            .iter()
            .map(|plate| plate.dot)
            .collect::<Vec<_>>(),
        vec![MicrophoneDot::Unsure]
    );

    // 3. Only unlisted_recent (unlisted == 0), also with kernel open mic:
    // amber, unknown-program line stands in place of the kernel open-mic line,
    // and read_status reads CAMERA_AWARENESS rather than consuming the mailbox.
    fixture.publish_started(
        observed(MicrophoneUse::default()),
        false,
        MicrophoneStarts {
            recording: false,
            unlisted: true,
        },
    );
    let _ = refresh_status(&state);
    assert_eq!(status_readings().graph.unlisted, 1);
    assert!(!status_readings().graph.unlisted_recent);
    assert!(refresh_camera_awareness());
    crate::open_devices::stand_in_microphones(crate::open_devices::OpenMicrophones {
        open: true,
        ..Default::default()
    });
    status_with_sound(
        &state,
        &sound::StandInMachine {
            activity: Some(quiet),
            ..ordinary_machine()
        },
    );
    assert_eq!(bar_dot(&mut state), (false, true));
    let tip = status_button_detail(SystemButton::Microphone, &status_readings());
    assert!(
        tip.contains("1 input in use by an unknown program"),
        "{tip}"
    );
    assert!(
        !tip.contains("a microphone is open, but no recording is listed"),
        "{tip}"
    );
    crate::open_devices::stand_in_microphones(crate::open_devices::OpenMicrophones::default());

    let listed_recording = sound::CaptureActivity {
        known: true,
        microphone_running: 1,
        ..sound::CaptureActivity::default()
    };
    fixture.publish(observed(MicrophoneUse {
        unlisted: 1,
        ..MicrophoneUse::default()
    }));
    assert!(refresh_camera_awareness());
    status_with_sound(
        &state,
        &sound::StandInMachine {
            activity: Some(listed_recording),
            ..ordinary_machine()
        },
    );
    assert_eq!(bar_dot(&mut state), (true, false));
    let tip = status_button_detail(SystemButton::Microphone, &status_readings());
    assert!(tip.contains("1 application recording"), "{tip}");
    assert!(!tip.contains("unknown program"), "{tip}");

    let no_server = sound::StandInMachine {
        output: None,
        input: None,
        server: false,
        checked: true,
        activity: Some(sound::CaptureActivity::NO_SERVER),
        ..ordinary_machine()
    };
    status_with_sound(&state, &no_server);
    assert_eq!(bar_dot(&mut state), (false, true));
    let tip = status_button_detail(SystemButton::Microphone, &status_readings());
    assert!(tip.contains("No sound server is answering"), "{tip}");
    assert!(
        tip.contains("1 input in use by an unknown program"),
        "{tip}"
    );

    // 6. Unavailable on PipeWire: amber with "Microphone use cannot be fully checked"
    // shown once even if kernel check is also unchecked.
    drop(fixture);
    let fixture = crate::camera::stand_in(CameraSnapshot {
        coverage: CameraCoverage::Unavailable {
            reason: "watcher stopped".to_owned(),
        },
        ..CameraSnapshot::default()
    });
    reset_camera_awareness();
    crate::open_devices::stand_in_microphones(crate::open_devices::OpenMicrophones {
        unchecked: true,
        ..Default::default()
    });
    status_with_sound(
        &state,
        &sound::StandInMachine {
            activity: Some(quiet),
            ..ordinary_machine()
        },
    );
    crate::sound::stand_in_on_pipewire(true);
    let _ = refresh_status(&state);
    assert_eq!(bar_dot(&mut state), (false, true));
    let tip = status_button_detail(SystemButton::Microphone, &status_readings());
    assert_eq!(
        tip.matches("Microphone use cannot be fully checked")
            .count(),
        1,
        "{tip}"
    );
    assert!(!tip.contains("nothing is recording"), "{tip}");

    crate::open_devices::stand_in_microphones(crate::open_devices::OpenMicrophones::default());
    let _ = refresh_status(&state);
    assert_eq!(bar_dot(&mut state), (false, true));
    let tip = status_button_detail(SystemButton::Microphone, &status_readings());
    assert!(
        tip.contains("Microphone use cannot be fully checked"),
        "{tip}"
    );
    let mut covered = plate_display("covered", quiet);
    crate::sound::stand_in_on_pipewire(true);
    let _ = refresh_status(&covered);
    refresh_scene(&mut covered);
    assert_eq!(
        camera_awareness_layout(&covered)
            .microphone
            .iter()
            .map(|plate| plate.dot)
            .collect::<Vec<_>>(),
        vec![MicrophoneDot::Unsure]
    );

    crate::sound::stand_in_on_pipewire(false);
    let _ = refresh_status(&state);
    assert_eq!(bar_dot(&mut state), (false, false));

    crate::sound::stand_in_on_pipewire(true);
    for coverage in [CameraCoverage::Unknown, CameraCoverage::Syncing] {
        fixture.publish(CameraSnapshot {
            coverage,
            ..CameraSnapshot::default()
        });
        assert!(refresh_camera_awareness());
        let _ = refresh_status(&state);
        assert_eq!(bar_dot(&mut state), (false, false));
    }

    drop(fixture);
}
