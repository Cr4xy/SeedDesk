pub(crate) fn adopt_audible_event_theme() {
    use seeddesk_ui::appearance::{
        adopt,
        theme::{Published, Theme},
        Snapshot,
    };
    let mut theme = Theme::original();
    let audible = theme.sounds.resumed.clone();
    theme.sounds.notification = audible.clone();
    theme.sounds.warning = audible.clone();
    theme.sounds.unlock = audible.clone();
    theme.sounds.logout = audible.clone();
    theme.sounds.device_connected = audible.clone();
    theme.sounds.device_removed = audible.clone();
    theme.sounds.screenshot = audible.clone();
    theme.sounds.volume_step = audible;
    let mut snapshot = Snapshot::default();
    snapshot.theme = Some(std::sync::Arc::new(Published {
        accent: snapshot.preferences.accent,
        theme,
    }));
    adopt(snapshot);
}

#[test]
fn positioned_theme_playback_records_seeded_stereo_and_obeys_mute() {
    use seeddesk_ui::appearance::theme::sounds::{Event, RenderOptions};
    use seeddesk_ui::appearance::{adopt, theme::Published, Snapshot};
    let theme = seeddesk_ui::appearance::theme::named("paper").unwrap();
    let mut snapshot = Snapshot::default();
    snapshot.preferences.theme = seeddesk_ui::appearance::theme::ThemeName::new("paper").unwrap();
    snapshot.theme = Some(std::sync::Arc::new(Published {
        accent: snapshot.preferences.accent,
        theme: theme.clone(),
    }));
    adopt(snapshot);
    assert!(crate::cue::play_event_with(Event::WindowClose, 42, -0.8));
    let recorded = sound::recordings();
    assert_eq!(recorded.len(), 1);
    let expected = theme
        .sounds
        .window_close
        .render_with(RenderOptions {
            seed: 42,
            pan: -0.8,
        })
        .unwrap()
        .unwrap();
    assert_eq!(recorded[0].channels, 2);
    assert_eq!(&*recorded[0].samples, expected.samples);
    assert!(crate::cue::play_event_at(Event::WindowClose, 1.0));
    let recorded = sound::recordings();
    let energy = |channel| {
        recorded[1]
            .samples
            .as_chunks::<2>()
            .0
            .iter()
            .map(|v| f64::from(v[channel]).powi(2))
            .sum::<f64>()
    };
    assert!(energy(1) > energy(0) * 10.0);
    // Exercise the actual window callers on a screen left of the origin.
    // A plain centred voice isolates position from the palette's random pops.
    use seeddesk_ui::appearance::theme::sounds::{Sound as Definition, Sounds, Synthesis};
    let Definition::Synthesized(mut cue) = Sounds::original().resumed else {
        panic!()
    };
    cue.synthesis = Some(Box::new(Synthesis {
        stereo: true,
        ..Synthesis::default()
    }));
    let mut positioned = theme.clone();
    positioned.sounds.window_open = Definition::Synthesized(cue.clone());
    positioned.sounds.window_close = Definition::Synthesized(cue);
    let mut snapshot = seeddesk_ui::appearance::current();
    snapshot.theme = Some(std::sync::Arc::new(Published {
        accent: snapshot.preferences.accent,
        theme: positioned,
    }));
    adopt(snapshot);
    let mut state = click_focus_state();
    state.outputs[0].x = -800;
    for window in &mut state.windows {
        window.rectangle.x -= 800;
    }
    shell_motion::begin_motion_frame(&mut state);
    let mut arriving = state.windows[0].clone();
    arriving.id = 19;
    arriving.rectangle = rect(-800, 100, 160, 200);
    arriving.presentation.shown = true;
    state.windows.push(arriving);
    shell_motion::begin_motion_frame(&mut state);
    let _ = shell_motion::hold_window_closes(
        &mut state,
        DesktopAction::RequestWindow {
            window: 19,
            request: WindowRequest::Close,
        },
    );
    let recorded = sound::recordings();
    assert_eq!(
        recorded.iter().map(|v| v.name).collect::<Vec<_>>(),
        [
            "window_close",
            "window_close",
            "window_open",
            "window_close"
        ]
    );
    for sound in &recorded[2..] {
        let energy = |channel| {
            sound
                .samples
                .as_chunks::<2>()
                .0
                .iter()
                .map(|v| f64::from(v[channel]).powi(2))
                .sum::<f64>()
        };
        assert!(
            energy(0) > energy(1) * 3.0,
            "{} follows the window's left edge",
            sound.name
        );
    }
    let mut snapshot = seeddesk_ui::appearance::current();
    snapshot.preferences.event_sounds = false;
    adopt(snapshot);
    assert!(!crate::cue::play_event_with(Event::WindowClose, 42, 0.8));
    assert_eq!(sound::recordings().len(), 4);
}

#[test]
#[ignore = "opt-in performance workload"]
fn performance_theme_sound_synthesis() {
    use seeddesk_ui::appearance::theme::sounds::{Event, RenderOptions};
    let sounds = ["paper", "sci-fi", "conversation-pit"]
        .into_iter()
        .flat_map(|name| {
            let theme = seeddesk_ui::appearance::theme::named(name).unwrap();
            Event::ALL.into_iter().filter_map(move |event| {
                let sound = theme.sounds.get(event).clone();
                (!sound.is_silent()).then_some(sound)
            })
        })
        .collect::<Vec<_>>();
    let repetitions = perf_support::scale().min(16);
    let events = repetitions * sounds.len();
    let mut sequence = 0;
    perf_support::measure(
        || {
            let mut samples = 0;
            for _ in 0..repetitions {
                for sound in &sounds {
                    let rendered = sound
                        .render_with(RenderOptions {
                            seed: sequence,
                            pan: 0.2,
                        })
                        .unwrap()
                        .unwrap();
                    assert!(rendered.samples.iter().any(|v| *v != 0));
                    samples += rendered.samples.len() as u64;
                    sequence += 1;
                }
            }
            samples
        },
        events,
    );
}

#[test]
fn theme_notifications_sound_only_for_fresh_unsuppressed_events() {
    adopt_audible_event_theme();
    let mut notifications = NotificationState::default();
    for (id, urgency, fresh, suppressed, dnd, center) in [
        (1, 1, true, false, false, false),
        (2, 2, true, false, false, false),
        (3, 1, false, false, false, false),
        (4, 2, true, true, false, false),
        (5, 2, true, false, true, false),
        (6, 2, true, false, false, true),
    ] {
        let mut notification = published_notification(id, "An event", &[]);
        notification.urgency = urgency;
        notifications.accept(
            crate::notifications::NotificationEvent::Notify {
                notification,
                fresh,
            },
            0,
            None,
            suppressed,
            dnd,
            center,
        );
    }
    assert_eq!(sound::played(), ["notification", "warning"]);
}

#[test]
fn theme_volume_steps_sound_only_when_audible_volume_changes() {
    let mut state = volume_state();
    adopt_audible_event_theme();
    let key = |evdev_code| KeyPress {
        press_serial: 0,
        physical_modifiers: None,
        remote: false,
        keysym: 0,
        other_modifiers: false,
        evdev_code,
        modifiers: MOD_NONE,
        state: ShortcutKeyState::Pressed,
        broker_owned: false,
        text: None,
    };
    machine_at(50, false);
    handle_volume_key(&mut state, key(VOLUME_UP_EVDEV_CODE), None);
    machine_at(100, false);
    handle_volume_key(&mut state, key(VOLUME_UP_EVDEV_CODE), None);
    machine_at(50, true);
    handle_volume_key(&mut state, key(VOLUME_DOWN_EVDEV_CODE), None);
    machine_at(50, false);
    handle_volume_key(&mut state, key(MUTE_EVDEV_CODE), None);
    assert_eq!(sound::played(), ["volume_step"]);
}

#[test]
fn theme_unlock_logout_and_screenshot_use_their_named_events() {
    let mut locked = locked_state();
    let mut ending = click_focus_state();
    adopt_audible_event_theme();
    locked.power.unlock_requested = true;
    answer_machine_unlock(&mut locked);
    answer_machine_unlock(&mut locked);
    open_shutdown_confirmation(&mut ending, 0, SessionDirective::EndSession);
    confirm_shutdown(&mut ending);
    confirm_shutdown(&mut ending);
    assert!(matches!(
        capture_action(7, output()),
        DesktopAction::SetClipboard { .. }
    ));
    assert_eq!(sound::played(), ["unlock", "logout", "screenshot"]);
}

#[test]
fn muted_event_sounds_and_original_silent_slots_emit_nothing() {
    seeddesk_ui::appearance::adopt(seeddesk_ui::appearance::Snapshot::default());
    for event in crate::cue::Event::ALL {
        if !matches!(
            event,
            crate::cue::Event::Resumed | crate::cue::Event::Paused | crate::cue::Event::Countdown
        ) {
            assert!(!crate::cue::play_event(event));
        }
    }
    adopt_audible_event_theme();
    let mut snapshot = seeddesk_ui::appearance::current();
    snapshot.preferences.event_sounds = false;
    seeddesk_ui::appearance::adopt(snapshot);
    for event in crate::cue::Event::ALL {
        assert!(!crate::cue::play_event(event));
    }
    assert!(sound::played().is_empty());
}

#[test]
fn theme_portal_screenshot_sounds_only_after_successful_completion() {
    let mut state = click_focus_state();
    adopt_audible_event_theme();
    for (capture, outcome) in [
        (95, DesktopCaptureOutcome::Failed),
        (96, DesktopCaptureOutcome::Completed),
    ] {
        update_generation_state(&mut state, |generation| {
            generation.portal_pending.push(PortalPending {
                broker_request: 54,
                request_handle: "/org/freedesktop/portal/desktop/request/1_2/still".into(),
                application_id: "fixture".into(),
                application_instance: DesktopApplicationInstance::Launch { serial: 7 },
                kind: PortalPendingKind::WriteScreenshot { capture },
            });
        });
        portal_image_captured(&mut state, capture, 640, 480, outcome);
        portal_image_captured(
            &mut state,
            capture,
            640,
            480,
            DesktopCaptureOutcome::Completed,
        );
    }
    assert_eq!(sound::played(), ["screenshot"]);
}

#[test]
fn theme_removable_arrivals_use_the_device_sound_and_obey_notification_suppression() {
    use seeddesk_core::removable_devices_protocol::{Arrival, Attachment};
    adopt_audible_event_theme();
    let mut model = NotificationState::default();
    for (id, suppressed) in [(1, false), (2, true)] {
        let publication = published_notification(id, "Device connected", &[]);
        let arrival = Arrival {
            notice: id,
            title: "Device".into(),
            detail: "".into(),
            primary: None,
            removal: None,
            drive: Attachment::new(&publication.key.instance, "drives/fixture", 1),
            volume: None,
        };
        model.accept_owned(
            (
                publication,
                NotificationOrigin::RemovableArrival { arrival },
            ),
            0,
            None,
            suppressed,
            false,
            false,
        );
    }
    assert_eq!(sound::played(), ["device_connected"]);
}

fn adopt_theme_personality(theme: &str, bed: bool, typing: bool, events: bool) {
    use seeddesk_ui::appearance::{
        adopt,
        theme::{Published, ThemeName},
        Snapshot,
    };
    let mut snapshot = Snapshot::default();
    snapshot.preferences.theme = ThemeName::new(theme).unwrap();
    snapshot.preferences.ambient_sounds = bed;
    snapshot.preferences.typing_sounds = typing;
    snapshot.preferences.event_sounds = events;
    snapshot.theme = Some(std::sync::Arc::new(Published {
        accent: snapshot.preferences.accent,
        theme: seeddesk_ui::appearance::theme::named(theme).unwrap(),
    }));
    adopt(snapshot);
}

fn type_key(
    state: DesktopState,
    evdev_code: u32,
    text: Option<char>,
    modifiers: ShortcutModifiers,
) -> DesktopState {
    let mut state = state;
    for key_state in [ShortcutKeyState::Pressed, ShortcutKeyState::Released] {
        let key = KeyPress {
            press_serial: 0,
            other_modifiers: false,
            keysym: 0,
            modifiers,
            evdev_code,
            state: key_state,
            physical_modifiers: None,
            broker_owned: false,
            remote: false,
            text,
        };
        let (next, _, _) = expect_key(answer_with_reader(
            BrokerRequest::Key {
                state,
                key,
                source: KeyInputSource::Physical,
            },
            &desktop_policy(),
        ));
        state = next;
    }
    state
}

fn keystrokes() -> Vec<&'static str> {
    crate::theme_audio::recorded()
        .into_iter()
        .filter_map(|recorded| match recorded {
            crate::theme_audio::Recorded::Keystroke(name) => Some(name),
            crate::theme_audio::Recorded::Bed(_) => None,
        })
        .collect()
}

#[test]
fn typing_sounds_follow_keys_into_windows_by_kind_and_never_shortcuts() {
    crate::theme_audio::reset_for_test();
    adopt_theme_personality("paper", false, true, true);
    let plain = MOD_NONE;
    let mut state = click_focus_state();
    for (code, text) in [
        (30, Some('a')),
        (42, None),
        (57, Some(' ')),
        (28, None),
        (14, None),
        (111, None),
        (105, None),
        (2, Some('1')),
    ] {
        state = type_key(state, code, text, plain);
    }
    assert_eq!(
        keystrokes(),
        [
            "typing_ordinary",
            "typing_space",
            "typing_enter",
            "typing_backspace",
            "typing_backspace",
            "typing_ordinary"
        ],
        "Shift and the arrow keys type nothing"
    );
    for modifiers in [
        ShortcutModifiers {
            ctrl: true,
            ..plain
        },
        ShortcutModifiers { alt: true, ..plain },
        ShortcutModifiers {
            logo: true,
            ..plain
        },
    ] {
        state = type_key(state, 46, Some('c'), modifiers);
    }
    let shifted = type_key(
        state,
        30,
        Some('A'),
        ShortcutModifiers {
            shift: true,
            ..plain
        },
    );
    assert_eq!(
        keystrokes().len(),
        7,
        "a shortcut is not typing; a capital is"
    );
    adopt_theme_personality("paper", false, false, true);
    let state = type_key(shifted, 30, Some('a'), plain);
    adopt_theme_personality("paper", false, true, false);
    let state = type_key(state, 30, Some('a'), plain);
    adopt_theme_personality("original", false, true, true);
    let _ = type_key(state, 30, Some('a'), plain);
    assert_eq!(
        keystrokes().len(),
        7,
        "switched off, Event sounds off, or a theme without keystrokes"
    );
}

#[test]
fn typing_sounds_never_follow_the_lock_screen_or_a_password_prompt() {
    crate::theme_audio::reset_for_test();
    let locked = locked_state();
    adopt_theme_personality("conversation-pit", false, true, true);
    let locked = type_key(locked, 30, Some('a'), MOD_NONE);
    let _ = type_key(locked, 28, None, MOD_NONE);
    let _secret = crate::polkit::hold_test_secret();
    let mut prompted = click_focus_state();
    open_polkit_prompt(&mut prompted, 851, 101);
    assert!(generation_state(&prompted).authentication.is_some());
    let _ = type_key(prompted, 30, Some('a'), MOD_NONE);
    assert!(keystrokes().is_empty());
}

#[test]
fn the_background_bed_follows_its_switch_the_lock_the_screen_and_other_playback() {
    crate::theme_audio::reset_for_test();
    use crate::theme_audio::{other_playback, recorded, Recorded, Target};
    let playing = |level: f64, immediate: bool| Recorded::Bed(Target { level, immediate });
    let mut state = click_focus_state();
    adopt_theme_personality("sci-fi", true, false, true);
    settle_theme_audio(&state);
    other_playback(true);
    other_playback(false);
    state.power.display_power = seeddesk_core::desktop_protocol::DisplayPower::Blank;
    settle_theme_audio(&state);
    state.power.display_power = seeddesk_core::desktop_protocol::DisplayPower::On;
    settle_theme_audio(&state);
    state.power.lock_required = true;
    settle_theme_audio(&state);
    state.power.lock_required = false;
    settle_theme_audio(&state);
    // Switched off, Event sounds off, or Original: cut off at once.
    adopt_theme_personality("sci-fi", false, false, true);
    settle_theme_audio(&state);
    adopt_theme_personality("sci-fi", true, false, true);
    settle_theme_audio(&state);
    adopt_theme_personality("sci-fi", true, false, false);
    settle_theme_audio(&state);
    adopt_theme_personality("original", true, false, true);
    settle_theme_audio(&state);
    assert_eq!(
        recorded(),
        [
            playing(1.0, false),
            playing(0.0, false),
            playing(1.0, false),
            playing(0.0, false),
            playing(1.0, false),
            playing(0.0, false),
            playing(1.0, false),
            playing(0.0, true),
            playing(1.0, false),
            playing(0.0, true),
        ]
    );
    // Nothing reaches the sound server from a test; the stream's decisions are all there is.
    assert!(sound::played().is_empty());
}

fn world_voice(waveform: u8) -> seeddesk_core::desktop_protocol::ThemeSynthVoice {
    seeddesk_core::desktop_protocol::ThemeSynthVoice {
        waveform,
        frequency_hz: 440.0,
        duration_ms: 120.0,
        gain: 0.25,
        attack_ms: 2.0,
        decay_ms: 60.0,
        brightness: 0.5,
        pan: -0.5,
    }
}

fn hear_world(state: DesktopState, waveforms: &[u8]) -> DesktopState {
    let voices = waveforms.iter().copied().map(world_voice).collect();
    pointer_event(state, DesktopEvent::ThemeSynthVoices { voices }).0
}

#[test]
fn a_worlds_voices_play_as_asked_and_an_unknown_waveform_is_left_out() {
    use seeddesk_ui::appearance::theme::sounds::{SynthVoice, SynthWaveform};
    crate::theme_audio::reset_for_test();
    adopt_theme_personality("sci-fi", false, false, true);
    let state = hear_world(click_focus_state(), &[3, 200, 0]);
    let voice = |waveform| SynthVoice {
        waveform,
        frequency_hz: 440.0,
        duration_ms: 120.0,
        gain: 0.25,
        attack_ms: 2.0,
        decay_ms: 60.0,
        brightness: 0.5,
        pan: -0.5,
    };
    assert_eq!(
        crate::theme_audio::recorded_synth().played,
        [
            voice(SynthWaveform::DampedHarmonic),
            voice(SynthWaveform::Sine)
        ]
    );
    let _ = hear_world(state, &[]);
    assert_eq!(crate::theme_audio::recorded_synth().played.len(), 2);
    crate::theme_audio::clear_synth_voices();
    assert_eq!(crate::theme_audio::recorded_synth().silenced, 1);
}

#[test]
fn a_worlds_voices_stop_at_a_password_prompt() {
    let _secret = crate::polkit::hold_test_secret();
    crate::theme_audio::reset_for_test();
    adopt_theme_personality("sci-fi", false, false, true);
    let mut state = hear_world(click_focus_state(), &[0]);
    assert_eq!(crate::theme_audio::recorded_synth().silenced, 0);
    open_polkit_prompt(&mut state, 852, 102);
    assert!(generation_state(&state).authentication.is_some());
    settle_theme_audio(&state);
    assert_eq!(
        crate::theme_audio::recorded_synth().silenced,
        1,
        "what sounds is cut off at once"
    );
    let _ = hear_world(state, &[0]);
    assert_eq!(crate::theme_audio::recorded_synth().played.len(), 1);
}

#[test]
fn a_worlds_voices_stop_with_event_sounds_the_lock_and_the_screen() {
    let played = || crate::theme_audio::recorded_synth().played.len();
    let silenced = || crate::theme_audio::recorded_synth().silenced;
    crate::theme_audio::reset_for_test();
    adopt_theme_personality("sci-fi", false, false, true);
    let mut state = hear_world(click_focus_state(), &[0]);
    assert_eq!((played(), silenced()), (1, 0));

    adopt_theme_personality("sci-fi", false, false, false);
    settle_theme_audio(&state);
    assert_eq!(silenced(), 1, "Event sounds off cuts them off at once");
    state = hear_world(state, &[0]);
    assert_eq!(played(), 1);

    adopt_theme_personality("sci-fi", false, false, true);
    settle_theme_audio(&state);
    state.power.display_power = seeddesk_core::desktop_protocol::DisplayPower::Blank;
    settle_theme_audio(&state);
    assert_eq!(silenced(), 2);
    sound_synth_voices(&state, &[world_voice(0)]);
    state.power.display_power = seeddesk_core::desktop_protocol::DisplayPower::On;
    sound_synth_voices(&state, &[world_voice(0)]);
    assert_eq!(played(), 2);
    let _ = hear_world(locked_state(), &[0]);
    assert_eq!(played(), 2);
}

#[test]
#[ignore = "opt-in performance workload"]
fn performance_theme_ambient_generation() {
    use seeddesk_ui::appearance::theme::sounds::{Generator, STREAM_RATE};
    let beds = ["paper", "sci-fi", "conversation-pit"].map(|name| {
        seeddesk_ui::appearance::theme::named(name)
            .unwrap()
            .sounds
            .ambient
            .unwrap()
    });
    let seconds = perf_support::scale().min(64);
    // The stream's own turn: at most 20 ms of stereo PCM.
    let mut block = vec![0_i16; STREAM_RATE as usize / 50 * 2];
    let mut seed = 0;
    perf_support::measure(
        || {
            let mut samples = 0;
            for bed in &beds {
                seed += 1;
                let mut generator = Generator::new(Some(bed), seed).unwrap();
                generator.fade_to(1.0, 0.0);
                for _ in 0..seconds * 50 {
                    generator.fill(&mut block);
                    samples += block.len() as u64;
                }
            }
            samples
        },
        seconds * beds.len(),
    );
}
