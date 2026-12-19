/// Stands a machine at `percent` in for the sound server, for this test's
/// own thread. Nothing here ever reaches the sound server of the machine
/// the suite is running on.
fn machine_at(percent: u32, muted: bool) {
    sound::stand_in(Some(sound::Reading { percent, muted }));
}

fn volume_notice(state: &DesktopState) -> Option<VolumeNotice> {
    generation_state(state).volume
}

/// One volume key pressed and let go, which is what one notch of a knob
/// reports — and what ends the repeat a key held down would start.
fn tap_volume_key(state: DesktopState, evdev_code: u32) -> DesktopState {
    let (state, _, _) = press_key(state, MOD_NONE, evdev_code);
    let (state, _, _) = key_event(state, key_press(evdev_code).released());
    state
}

/// Reads the bar fill color directly at layout.fill rather than scanning the scene, because the
/// shell's Menu button uses the same accent green.
fn volume_fill_colour(state: &DesktopState, notice: VolumeNotice) -> Option<[u8; 4]> {
    let layout = volume_notice_layout(shell(state.outputs[notice.output]), notice)?;
    let fill = SceneRect::from_logical(layout.fill);
    state
        .scene
        .iter()
        .find(|element| element.rectangle == fill)
        .map(|element| element.rgba)
}

/// The desktop of two screens with the pointer on the right-hand one,
/// which is the screen every panel this section raises must stand on.
fn volume_state() -> DesktopState {
    screen_state(pt(2400.0, 500.0), &two_screens())
}

#[test]
fn a_volume_key_turns_the_machine_up_and_says_so_where_the_pointer_is() {
    machine_at(50, false);
    let before = volume_state();
    let (state, action, consumed) = press_key(before.clone(), MOD_NONE, VOLUME_UP_EVDEV_CODE);
    assert!(consumed, "a volume key never reaches the focused client");
    assert_eq!(action, DesktopAction::None);
    assert_eq!(
        sound::asked_for(),
        Some(sound::Reading {
            percent: 55,
            muted: false
        })
    );
    let notice = volume_notice(&state).expect("the panel stands after a volume key");
    assert_eq!(notice.output, 1, "the panel stands where the pointer is");
    assert_eq!(notice.percent, 55);
    assert!(!notice.muted);
    let panel = volume_notice_layout(shell(two_screens()[1]), notice)
        .expect("the panel fits a screen this size");
    assert_eq!(
        volume_fill_colour(&state, notice),
        Some(volume_fill_rgba()),
        "the bar is drawn as far as the machine is turned up"
    );
    assert!(
        two_screens()[1].contains(centre_of(panel.panel)),
        "the panel stands on the screen the pointer is on"
    );
    // All volume panel elements must compose a broker-valid scene; an invalid generation is refused
    // by the broker and freezes the shell on screen.
    validate_migration(&before, &state)
        .expect("the volume panel must compose a scene the broker accepts");
}

/// A volume key is not a control anybody points at, and the panel it
/// raises must not become one: a press landing on it goes to whatever is
/// underneath, exactly as it would have without the panel.
#[test]
fn the_volume_panel_answers_no_press() {
    machine_at(50, false);
    let (state, _, _) = press_key(volume_state(), MOD_NONE, VOLUME_DOWN_EVDEV_CODE);
    let notice = volume_notice(&state).expect("the panel stands after a volume key");
    let panel = volume_notice_layout(shell(two_screens()[1]), notice)
        .expect("the panel fits a screen this size")
        .panel;
    let claimed = state
        .scene
        .iter()
        .filter(|element| element.pointer_opaque && element.rectangle.contains(centre_of(panel)))
        .count();
    assert_eq!(claimed, 0, "nothing the panel draws claims the pointer");
}

#[test]
fn the_volume_keys_step_onto_round_figures() {
    assert_eq!(raised_volume(0), 5);
    assert_eq!(raised_volume(42), 45);
    assert_eq!(raised_volume(95), 100);
    assert_eq!(raised_volume(100), 100);
    assert_eq!(lowered_volume(100), 95);
    assert_eq!(lowered_volume(42), 40);
    assert_eq!(lowered_volume(5), 0);
    assert_eq!(lowered_volume(0), 0);
    // If an external mixer raises volume above 100% (e.g. 150), volume-up leaves it untouched
    // instead of clamping down, and volume-down steps from the actual value (150 to 145).
    assert_eq!(raised_volume(150), 150);
    assert_eq!(lowered_volume(150), 145);
}

/// Turning a muted machine up is asking to hear it. Turning it further
/// down is not, so it stays muted and keeps the volume it will come back
/// at.
#[test]
fn turning_a_muted_machine_up_unmutes_it_and_turning_it_down_does_not() {
    machine_at(40, true);
    let (_, _, _) = press_key(volume_state(), MOD_NONE, VOLUME_UP_EVDEV_CODE);
    assert_eq!(
        sound::asked_for(),
        Some(sound::Reading {
            percent: 45,
            muted: false
        })
    );

    machine_at(40, true);
    let (state, _, _) = press_key(volume_state(), MOD_NONE, VOLUME_DOWN_EVDEV_CODE);
    assert_eq!(
        sound::asked_for(),
        Some(sound::Reading {
            percent: 35,
            muted: true
        })
    );
    let notice = volume_notice(&state).expect("the panel stands after a volume key");
    assert!(notice.muted, "the panel says the machine is still muted");
    assert_eq!(
        volume_fill_colour(&state, notice),
        Some(volume_muted_rgba()),
        "a muted machine keeps its reading and loses its colour"
    );
}

#[test]
fn the_mute_key_toggles_and_keeps_the_volume() {
    machine_at(35, false);
    let (state, _, consumed) = press_key(volume_state(), MOD_NONE, MUTE_EVDEV_CODE);
    assert!(consumed);
    assert_eq!(
        sound::asked_for(),
        Some(sound::Reading {
            percent: 35,
            muted: true
        })
    );
    assert_eq!(volume_notice(&state).map(|notice| notice.muted), Some(true));

    machine_at(35, true);
    let (_, _, _) = press_key(volume_state(), MOD_NONE, MUTE_EVDEV_CODE);
    assert_eq!(
        sound::asked_for(),
        Some(sound::Reading {
            percent: 35,
            muted: false
        })
    );
}

/// Volume keys must still be consumed when no sound server is running, so presses before a delayed
/// sound server starts do not leak into the focused client.
#[test]
fn a_desktop_with_no_sound_server_still_keeps_the_volume_keys() {
    sound::stand_in(None);
    for code in [
        VOLUME_UP_EVDEV_CODE,
        VOLUME_DOWN_EVDEV_CODE,
        MUTE_EVDEV_CODE,
    ] {
        let (state, action, consumed) = press_key(volume_state(), MOD_NONE, code);
        assert!(consumed, "key {code} is the desktop's either way");
        assert_eq!(action, DesktopAction::None);
        assert_eq!(
            volume_notice(&state),
            None,
            "a desktop with no volume to show shows none"
        );
        assert_eq!(state.wake_after_micros, None, "and asks for no wake-up");
    }
}

#[test]
fn the_volume_panel_leaves_the_screen_on_its_own() {
    machine_at(50, false);
    let state = tap_volume_key(volume_state(), VOLUME_UP_EVDEV_CODE);
    assert_eq!(state.wake_after_micros, Some(VOLUME_NOTICE_MICROS));
    let half = wake(state, VOLUME_NOTICE_MICROS / 2);
    assert_eq!(
        volume_notice(&half).map(|notice| notice.remaining_micros),
        Some(VOLUME_NOTICE_MICROS / 2),
        "half the time gone leaves half the time standing"
    );
    let rest = wake(half, VOLUME_NOTICE_MICROS / 2);
    assert_eq!(volume_notice(&rest), None);
    assert_eq!(
        rest.wake_after_micros, None,
        "a panel that has gone stops costing round trips"
    );
    assert!(
        !rest
            .scene
            .iter()
            .any(|element| element.rgba == volume_track_rgba()),
        "and leaves nothing of itself behind in the scene"
    );
}

/// Every further key sets the panel back to its full time, so a knob being
/// turned keeps one panel standing rather than showing a new one behind
/// the last one's fading.
#[test]
fn another_volume_key_puts_the_panel_back_to_its_full_time() {
    machine_at(50, false);
    let state = tap_volume_key(volume_state(), VOLUME_UP_EVDEV_CODE);
    let state = wake(state, VOLUME_NOTICE_MICROS - 1);
    machine_at(55, false);
    let state = tap_volume_key(state, VOLUME_UP_EVDEV_CODE);
    assert_eq!(
        volume_notice(&state).map(|notice| notice.remaining_micros),
        Some(VOLUME_NOTICE_MICROS)
    );
}

/// A locked screen turns the machine down exactly as an unlocked one does,
/// and says so over its own curtain. Somebody who has just locked the
/// machine and wants the music quieter should not have to unlock it first.
#[test]
fn a_locked_desktop_answers_the_volume_keys_over_its_curtain() {
    machine_at(50, false);
    let mut before = volume_state();
    update_generation_state(&mut before, |generation| {
        generation.lock = Some(Lock::default());
    });
    let (state, _, consumed) = press_key(before.clone(), MOD_NONE, VOLUME_DOWN_EVDEV_CODE);
    assert!(consumed);
    assert_eq!(
        sound::asked_for(),
        Some(sound::Reading {
            percent: 45,
            muted: false
        })
    );
    assert!(
        owned_generation_state(&state).locked(),
        "and the screen is still locked"
    );
    assert_eq!(lock_secret_length(), 0, "nothing was typed at the field");
    let notice = volume_notice(&state).expect("the panel stands after a volume key");
    assert_eq!(
        volume_fill_colour(&state, notice),
        Some(volume_fill_rgba()),
        "the panel stands over the curtain"
    );
    validate_migration(&before, &state)
        .expect("a curtain with a volume panel on it is a scene the broker accepts");
}

/// Holding a volume key down keeps turning the machine, because that is
/// what somebody holding one down is asking for. Holding the mute key does
/// not keep muting and unmuting it.
#[test]
fn holding_a_volume_key_keeps_turning_the_machine() {
    machine_at(50, false);
    let (state, _, _) = press_key(volume_state(), MOD_NONE, VOLUME_DOWN_EVDEV_CODE);
    assert_eq!(sound::asked_for().map(|reading| reading.percent), Some(45));
    machine_at(45, false);
    let state = wake(state, repeat_delay_micros());
    assert_eq!(
        sound::asked_for().map(|reading| reading.percent),
        Some(40),
        "a held key goes on turning the machine down"
    );
    assert_eq!(
        volume_notice(&state).map(|notice| notice.percent),
        Some(40),
        "and the panel keeps saying where it has got to"
    );

    machine_at(50, true);
    let (state, _, _) = press_key(volume_state(), MOD_NONE, MUTE_EVDEV_CODE);
    assert_eq!(sound::asked_for().map(|reading| reading.muted), Some(false));
    // The machine is stood at what that press left it at, so that anything
    // a repetition asked for afterwards is an ask of its own.
    machine_at(50, false);
    let _ = wake(state, repeat_delay_micros() * 4);
    assert_eq!(
        sound::asked_for(),
        None,
        "the mute key commits once, however long it is held"
    );
}

/// A key going up is never the desktop taking it from a client, and never
/// turns the machine a second time.
#[test]
fn letting_a_volume_key_go_changes_nothing() {
    machine_at(50, false);
    let (state, _, _) = press_key(volume_state(), MOD_NONE, VOLUME_UP_EVDEV_CODE);
    machine_at(55, false);
    let (_, action, consumed) = key_event(state, key_press(VOLUME_UP_EVDEV_CODE).released());
    assert_eq!(action, DesktopAction::None);
    assert!(!consumed);
    assert_eq!(
        sound::asked_for(),
        None,
        "letting the key go asks the machine for nothing"
    );
}

#[test]
fn the_volume_panel_goes_with_the_screen_it_stands_on() {
    machine_at(50, false);
    let (mut state, _, _) = press_key(volume_state(), MOD_NONE, VOLUME_UP_EVDEV_CODE);
    assert_eq!(volume_notice(&state).map(|notice| notice.output), Some(1));
    state.outputs.truncate(1);
    state.displays.truncate(1);
    state.pointer = Point { x: 100.0, y: 100.0 };
    let state = motion_to(state, 100.0, 100.0);
    assert_eq!(volume_notice(&state), None);
}

#[test]
fn the_bar_is_filled_in_proportion_to_the_volume() {
    assert_eq!(filled_track(200, 0), 0);
    assert_eq!(filled_track(200, 50), 100);
    assert_eq!(filled_track(200, 100), 200);
    // Louder than the ceiling is a full bar rather than a bar drawn past
    // its own end.
    assert_eq!(filled_track(200, 150), 200);
    // One percent of two hundred pixels is two pixels of nothing, and a
    // machine that is not silent must not be drawn as if it were.
    assert_eq!(filled_track(200, 1), VOLUME_FILL_MINIMUM);
}

/// A screen with no room for the panel carries none, and the keys still
/// turn the machine.
#[test]
fn a_screen_too_small_for_the_panel_carries_none() {
    let tiny = rect(0, 0, 160, 120);
    assert!(volume_notice_layout(
        shell(tiny),
        VolumeNotice {
            output: 0,
            percent: 50,
            muted: false,
            remaining_micros: VOLUME_NOTICE_MICROS,
        }
    )
    .is_none());
    machine_at(50, false);
    let state = screen_state(Point { x: 80.0, y: 60.0 }, &[tiny]);
    let (state, _, consumed) = press_key(state, MOD_NONE, VOLUME_UP_EVDEV_CODE);
    assert!(consumed);
    assert_eq!(sound::asked_for().map(|reading| reading.percent), Some(55));
    assert!(
        !state
            .scene
            .iter()
            .any(|element| element.rgba == volume_track_rgba()),
        "a screen with no room for the panel draws none"
    );
}
