//! What a theme's world module may learn of a session, and what it may make
//! heard: numbers, rectangles and clicks, never a title, an application, a key
//! or anything while a private field, a card or the lock screen shows.

use super::probe::*;
use super::*;
use crate::compositor::hardware_outputs::{daemon_output_shape, render_daemon_frame_request};
use crate::compositor::hardware_world_input::{world_display, VIRTUAL_WORLD_OUTPUT as OUTPUT};
use crate::compositor::rendering::daemon_host::tests::mock_daemon_running_world;
use crate::compositor::rendering::daemon_host::{RenderDaemonHost, SwapchainBacking};
use crate::compositor::rendering::world_feed::{WorldDisplay, WorldFacts};
use crate::desktop_protocol::{
    ActiveThemeHint, GpuScene, PresentationSample, PresentationTrack, ShellInputPolicy,
    ShellInputRegion, ThemeSynthVoice, WindowEffect, WindowFrame, WindowVisualTransform,
    MAX_THEME_SYNTH_VOICES,
};
use crate::generation_primitives::builders;
use crate::performance::BrokerFrameReason;
use seeddesk_core::renderer_protocol::{RendererMessage, WireWorldEvent};

fn facts(session: &mut HeadlessSession) -> WorldFacts {
    let display = WorldDisplay {
        output_id: OUTPUT,
        bounds: [0.0, 0.0, 1920.0, 1080.0],
        scale: 1.0,
    };
    let at = crate::clock::behaviour();
    session.runtime.world_facts(vec![display], at, true)
}

fn theme(reference: &str, event_sounds: bool) -> Option<ActiveThemeHint> {
    Some(ActiveThemeHint {
        reference: reference.to_owned(),
        event_sounds,
        ..ActiveThemeHint::default()
    })
}

fn hear_events(session: &mut HeadlessSession, event_sounds: bool) {
    let scene = &mut session.runtime.wayland.desktop_appearance.gpu_scene;
    scene.theme_hint = theme("sci-fi", event_sounds);
}

fn sound(session: &mut HeadlessSession, voices: Vec<ThemeSynthVoice>) {
    let theme = session.runtime.wayland.world_theme();
    session.runtime.sound_world_voices(theme, voices);
}

/// How many voices wait in each event the generation has not been sent.
fn waiting(session: &HeadlessSession) -> Vec<usize> {
    let events = session.runtime.desktop_work.queued_events();
    let voices = events.iter().filter_map(|event| match event {
        DesktopEvent::ThemeSynthVoices { voices } => Some(voices.len()),
        _ => None,
    });
    voices.collect()
}

fn type_on_screen(session: &mut HeadlessSession, shown: bool) {
    let keyboard = ShellInputRegion {
        id: 1,
        epoch: 1,
        rectangle: Rect {
            x: 0,
            y: 800,
            width: 900,
            height: 280,
        },
    };
    let policy = ShellInputPolicy {
        regions: shown.then_some(keyboard).into_iter().collect(),
    };
    session.runtime.configure_shell_input(policy).unwrap();
}

/// What the world is told of the pointer by the next frame's step.
fn pointer_step(session: &mut HeadlessSession) -> (Vec<WireWorldEvent>, bool) {
    let facts = facts(session);
    let host = session.runtime.virtual_world.as_mut().unwrap();
    let (message, _) = host.world_mut().step(&facts);
    let Some(RendererMessage::WorldStepInput {
        events,
        pointer_withheld,
        ..
    }) = message
    else {
        return (Vec::new(), false);
    };
    let events = events.into_iter().filter(|event| {
        matches!(
            event,
            WireWorldEvent::PointerMoved { .. } | WireWorldEvent::PointerButton { .. }
        )
    });
    (events.collect(), pointer_withheld)
}

fn owes_a_frame(session: &HeadlessSession) -> bool {
    let mut outputs = session.runtime.virtual_outputs.values();
    outputs.any(|surface| surface.flip.may_render())
}

fn voices(count: usize) -> Vec<ThemeSynthVoice> {
    let voice = ThemeSynthVoice {
        waveform: 0,
        frequency_hz: 440.0,
        duration_ms: 100.0,
        gain: 0.5,
        attack_ms: 1.0,
        decay_ms: 50.0,
        brightness: 0.5,
        pan: 0.0,
    };
    vec![voice; count]
}

#[test]
fn a_world_sees_windows_as_numbers_and_nothing_while_something_private_shows() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_default();
    let (mut program, window) = session.open_window_as(
        ProbeIdentity::new("secret-application", 1),
        "Confidential title",
        (400, 300),
    );
    let id = session.window_id("Confidential title");
    let (mut host, told) = mock_daemon_running_world(OUTPUT);

    let open = facts(&mut session);
    assert!(!open.withheld && !open.host_card_shown);
    let seen = open.windows.iter().find(|window| window.id == id).unwrap();
    assert!(seen.shown && seen.focused && !seen.minimized);
    host.send_world_step(&open).unwrap();
    let sent = serde_json::to_string(&told()).unwrap();
    assert!(!sent.contains("Confidential") && !sent.contains("secret-application"));
    assert!(matches!(
        &told()[..],
        [RendererMessage::WorldStepInput { windows, allow_window_geometry: true, pointer_withheld: false, .. }]
            if windows.len() == open.windows.len()
                && windows.iter().all(|window| u32::try_from(window.id).is_ok())
    ));

    program.set_sensitive_input(window, true);
    program.draw(&mut session, window);
    let private = facts(&mut session);
    assert!(private.withheld && private.host_card_shown && private.windows.is_empty());
    host.send_world_step(&private).unwrap();
    assert!(matches!(
        told().last().unwrap(),
        RendererMessage::WorldStepInput {
            events,
            windows,
            lattice_requests,
            audio_enabled: false,
            allow_window_geometry: false,
            allow_window_deform: false,
            pointer_withheld: true,
            host_card_shown: true,
            ..
        } if events.is_empty() && windows.is_empty() && lattice_requests.is_empty()
    ));
    program.set_sensitive_input(window, false);
    program.draw(&mut session, window);
    assert!(!facts(&mut session).withheld);

    let appearance = &mut session.runtime.wayland.desktop_appearance;
    appearance.credential_prompt = true;
    assert!(facts(&mut session).withheld);
    let appearance = &mut session.runtime.wayland.desktop_appearance;
    appearance.credential_prompt = false;
    appearance.scene_plane = ScenePlane::Exclusive;
    assert!(facts(&mut session).withheld);
}

/// A theme's bend reaches a window through a window effect and with its title
/// bar, where the daemon draws the two as one, and is told where the window goes.
#[test]
fn a_window_bends_with_its_title_bar_only_where_the_daemon_carries_that() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_default();
    let (_program, _window) = session.open_window("Framed", (400, 300));
    let id = session.window_id("Framed");
    let record = |session: &mut HeadlessSession| {
        let windows = &mut session.runtime.wayland.windows;
        let index = windows.iter().position(|window| window.id == id).unwrap();
        (index, windows[index].rectangle)
    };
    let told = |session: &mut HeadlessSession, carries: bool| {
        let at = crate::clock::behaviour();
        let facts = session.runtime.world_facts(Vec::new(), at, carries);
        let window = facts.windows.into_iter().find(|window| window.id == id);
        window.expect("the window is told of")
    };
    let (index, outer) = record(&mut session);
    session.runtime.wayland.windows[index].presentation.frame = WindowFrame::NONE;
    assert!(told(&mut session, false).surface.is_some(), "all its own");
    session.runtime.wayland.windows[index].presentation.frame = WindowFrame::top(32);
    assert!(told(&mut session, false).surface.is_none(), "it would tear");
    assert!(told(&mut session, true).surface.is_some());

    // On its way to its button, faded and through a program of its theme's.
    let unit = SCENE_UNITS_PER_PIXEL;
    let sample = |opacity, down: i32| PresentationSample {
        opacity,
        scale: [1000, 1000],
        translation: [0, down * unit],
        progress: 0,
    };
    let leaving = WindowVisualTransform {
        opacity: 600,
        translation: [0, 40 * unit],
        track: Some(PresentationTrack {
            id: 77,
            step_micros: 20_000,
            samples: vec![sample(600, 40); 2],
        }),
        toward: Some([-200 * unit, 350 * unit]),
        ..builders::window_transform(id)
    };
    let scene = |visual: WindowVisualTransform| GpuScene {
        windows: vec![visual],
        retained_scene: Some(crate::desktop_protocol::RetainedScenePayload {
            scene_id: 1,
            revision: 1,
            is_full_reset: true,
            has_active_animations: false,
            delta_bytes: std::sync::Arc::from([1u8]),
            chrome_windows: vec![id],
        }),
        ..GpuScene::default()
    };
    let through_effect = WindowVisualTransform {
        effect: Some(WindowEffect {
            progress: 500,
            frame: [outer.x, outer.y, outer.width, outer.height].map(|length| length * unit),
            time_ms: 0,
            material: Some(crate::desktop_protocol::WindowEffectMaterial {
                shader: 0x5eb5_0000_0000_0042,
                uniforms: [0; crate::desktop_protocol::WINDOW_EFFECT_UNIFORM_COUNT],
                margin: None,
                reads_backdrop: false,
                quality_cost: 1,
            }),
            morph: None,
        }),
        ..leaving.clone()
    };
    session.adopt_gpu_scene(scene(through_effect)).unwrap();
    session.runtime.wayland.windows[index].presentation.frame = WindowFrame::top(32);
    let window = told(&mut session, true);
    assert!(window.surface.is_some(), "an effect does not stop a bend");
    let transition = window.transition.expect("it is on its way");
    assert_eq!(transition.toward, Some([-200.0, 350.0]));

    // The placement of its own surface says where its title bar goes, to any
    // daemon supporting window chrome.
    session.adopt_gpu_scene(scene(leaving)).unwrap();
    session.runtime.wayland.windows[index].presentation.frame = WindowFrame::top(32);
    let output = session.layout()[0];
    let (mut host, _) = mock_daemon_running_world(OUTPUT);
    assert!(host.moves_window_chrome());
    let placed = session
        .runtime
        .plan_headless_daemon_frame(&mut host, output)
        .expect("the daemon draws it");
    let named: Vec<_> = placed.iter().filter_map(|placed| placed.chrome).collect();
    let [chrome] = named[..] else {
        panic!("one surface carries its window's chrome: {named:?}");
    };
    assert_eq!(chrome.window, id);
    assert_eq!(
        chrome.frame,
        [outer.x, outer.y, outer.width, outer.height].map(|length| length as f32)
    );
    assert_eq!((chrome.scale, chrome.translation), ([1.0; 2], [0.0, 40.0]));
}

#[test]
fn a_worlds_voices_reach_the_desktop_only_while_they_may_be_heard() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_default();
    let stopped = session.stop_generation();
    // The stopped generation is handed the first piece of work; what follows
    // waits behind it.
    session
        .runtime
        .dispatch_desktop_event(DesktopEvent::OperationalNotice {
            summary: "Asked".into(),
            body: "First".into(),
        });
    hear_events(&mut session, false);
    assert!(!facts(&mut session).audio_enabled);
    sound(&mut session, voices(3));
    hear_events(&mut session, true);
    assert!(facts(&mut session).audio_enabled);
    sound(&mut session, Vec::new());
    session.runtime.wayland.desktop_power.lock_required = true;
    assert!(!facts(&mut session).audio_enabled);
    sound(&mut session, voices(3));
    session.runtime.wayland.desktop_power.lock_required = false;
    assert!(waiting(&session).is_empty());

    sound(&mut session, voices(3));
    sound(&mut session, voices(2));
    assert_eq!(
        waiting(&session),
        [5],
        "voices waiting together are one event"
    );
    let mut newest = voices(64);
    newest[0].pan = 1.0;
    sound(&mut session, newest.clone());
    let events = session.runtime.desktop_work.queued_events();
    assert!(
        events.contains(&DesktopEvent::ThemeSynthVoices { voices: newest }),
        "of a burst the newest are kept"
    );
    assert_eq!(waiting(&session), [MAX_THEME_SYNTH_VOICES]);

    // Another theme, or anything no voice may be heard over, ends them all.
    let scene = |reference| GpuScene {
        theme_hint: theme(reference, true),
        ..GpuScene::default()
    };
    let old = session.runtime.wayland.world_theme();
    session.adopt_gpu_scene(scene("sci-fi")).unwrap();
    assert_eq!(waiting(&session).len(), 1, "the same theme goes on");
    session.adopt_gpu_scene(scene("paper")).unwrap();
    assert!(waiting(&session).is_empty());
    session.runtime.sound_world_voices(old, voices(1));
    assert!(waiting(&session).is_empty(), "the theme before is gone");
    sound(&mut session, voices(1));
    assert_eq!(waiting(&session), [1]);
    session.runtime.wayland.desktop_appearance.credential_prompt = true;
    session.adopt_gpu_scene(scene("paper")).unwrap();
    assert!(waiting(&session).is_empty());
    drop(stopped);
    assert!(session.generation_failure().is_none());
}

#[test]
fn voices_whose_turn_comes_over_a_private_field_are_not_sent() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_default();
    let (mut program, window) =
        session.open_window_as(ProbeIdentity::new("program", 1), "Program", (400, 300));
    program.set_sensitive_input(window, true);
    program.draw(&mut session, window);
    assert!(facts(&mut session).withheld);
    assert!(session.runtime.desktop_work.idle());
    let stopped = session.stop_generation();
    let turn = DesktopEvent::ThemeSynthVoices { voices: voices(2) };
    session.runtime.dispatch_desktop_event(turn.clone());
    let work = &session.runtime.desktop_work;
    assert!(work.idle(), "sent {:?}", work.event_in_flight());

    program.set_sensitive_input(window, false);
    program.draw_without_the_generation(&mut session, window);
    if let Some(hint) = &mut session
        .runtime
        .wayland
        .desktop_appearance
        .gpu_scene
        .theme_hint
    {
        hint.event_sounds = true;
    }
    assert!(facts(&mut session).audio_enabled);
    session.runtime.dispatch_desktop_event(turn);
    assert_eq!(waiting(&session), [2], "they may be heard again");
    drop(stopped);
}

/// Only direct scanout of an ordinary window answers for a display the daemon
/// draws no more. Everything a protection may apply to keeps its lockdown.
#[test]
fn a_display_keeps_its_lockdown_while_anything_protected_may_show() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_default();
    let (mut program, window) =
        session.open_window_as(ProbeIdentity::new("program", 1), "Program", (400, 300));
    let clears = |session: &HeadlessSession, reason| {
        let wayland = &session.runtime.wayland;
        let private = PrivateShown::of(&wayland.window_snapshots(), None, true);
        session.runtime.world_display_unprotected(reason, private)
    };
    let scanout = BrokerFrameReason::DirectScanout;
    assert!(clears(&session, scanout));
    for reason in [
        BrokerFrameReason::SceneParticles,
        BrokerFrameReason::PointerEffects,
        BrokerFrameReason::FrameRejected,
        BrokerFrameReason::DaemonUnavailable,
    ] {
        assert!(!clears(&session, reason), "a dialog may stand there");
    }

    type_on_screen(&mut session, true);
    assert!(!clears(&session, scanout), "the on-screen keyboard");
    type_on_screen(&mut session, false);
    assert!(clears(&session, scanout));

    program.set_sensitive_input(window, true);
    program.draw(&mut session, window);
    assert!(!clears(&session, scanout), "a private field");
    program.set_sensitive_input(window, false);
    program.draw(&mut session, window);
    assert!(clears(&session, scanout));

    // A password prompt stands on the modal plane, not the exclusive one.
    let appearance = &mut session.runtime.wayland.desktop_appearance;
    appearance.scene_plane = ScenePlane::Modal;
    assert!(!clears(&session, scanout), "a modal prompt");
    let appearance = &mut session.runtime.wayland.desktop_appearance;
    appearance.scene_plane = ScenePlane::Chrome;
    appearance.credential_prompt = true;
    assert!(!clears(&session, scanout), "a password prompt");
}

#[test]
fn a_world_is_told_of_clicks_it_may_know_and_lets_go_of_the_rest() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_default();
    session.runtime.virtual_world = Some(mock_daemon_running_world(OUTPUT).0);
    session.move_pointer(point(300.0, 300.0));
    pointer_step(&mut session);
    let settle = |session: &mut HeadlessSession| {
        for surface in session.runtime.virtual_outputs.values_mut() {
            surface.flip.rendered(true);
            surface.flip.flip_completed();
        }
    };

    settle(&mut session);
    session.button(true);
    assert!(owes_a_frame(&session));
    session.button(false);
    let (told, withheld) = pointer_step(&mut session);
    assert!(!withheld);
    assert!(
        matches!(
            told[..],
            [
                WireWorldEvent::PointerButton { pressed: true, .. },
                WireWorldEvent::PointerButton { pressed: false, .. }
            ]
        ),
        "{told:?}"
    );

    // Nobody told the world that this one is down.
    let runtime = &mut session.runtime;
    let pointer = runtime.model.pointer();
    assert!(!runtime.note_world_pointer_button(273, false, pointer));

    // Held as the keyboard comes up, and let go of behind it.
    session.button(true);
    assert_eq!(pointer_step(&mut session).0.len(), 1);
    type_on_screen(&mut session, true);
    let runtime = &mut session.runtime;
    assert!(!runtime.note_world_pointer_button(272, false, pointer));
    assert!(!runtime.note_world_pointer_button(272, true, pointer));
    session.move_pointer(point(310.0, 850.0));
    assert_eq!(pointer_step(&mut session), (Vec::new(), true));
    session.button(false);
    type_on_screen(&mut session, false);
    assert!(pointer_step(&mut session).0.is_empty());

    // The display leaves the daemon: what is shown there is not its to guard.
    let host = session.runtime.virtual_world.as_mut().unwrap();
    host.output_left_daemon(OUTPUT, false);
    session.move_pointer(point(320.0, 320.0));
    session.button(true);
    session.button(false);
    assert!(pointer_step(&mut session).0.is_empty());
}

#[test]
fn leaving_the_vt_lets_go_of_a_held_button() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_default();
    session.runtime.virtual_world = Some(mock_daemon_running_world(OUTPUT).0);
    session.move_pointer(point(300.0, 300.0));
    session.button(true);
    assert!(!pointer_step(&mut session).0.is_empty());
    session.runtime.pause_session();
    assert_eq!(
        pointer_step(&mut session),
        (Vec::new(), true),
        "a release nobody will see is made up for"
    );
}

/// A mirror is one more display of the daemon's, standing where its source
/// does. Whatever becomes of it, the source stays the world's and stays
/// guarded.
#[test]
fn a_mirror_stands_where_its_source_does_and_leaves_without_taking_it_along() {
    const MIRROR: u32 = OUTPUT + 1;
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start(&[
        VirtualDisplay::new("Virtual-1", 800, 600),
        VirtualDisplay::with_modes("Virtual-2", &[(1000, 700, 50)]),
    ]);
    let alone = session.display_configurations();
    let mut mirrored = alone.clone();
    mirrored[0].scale_percent = 125;
    (mirrored[1].x, mirrored[1].y) = (mirrored[0].x, mirrored[0].y);
    mirrored[1].mirror_of = Some("Virtual-1".to_owned());
    let (mut host, told) = mock_daemon_running_world(OUTPUT);
    let draw = |session: &HeadlessSession, host: &mut RenderDaemonHost| {
        let runtime = &session.runtime;
        let surface = runtime
            .virtual_outputs
            .values()
            .find(|surface| surface.output.name() == "Virtual-2")
            .unwrap();
        let shape = daemon_output_shape(surface);
        let backing = SwapchainBacking::allocate_memfd_shm(shape.width, shape.height, None);
        host.configure_output_swapchain(MIRROR, shape, backing.unwrap())
            .unwrap();
        let pointer = runtime.model.pointer();
        let request = render_daemon_frame_request(&runtime.wayland, &[], pointer, false, MIRROR, 0);
        host.submit_frame(request).unwrap();
        (shape.width, shape.height)
    };

    session
        .runtime
        .apply_display_configuration(&mirrored)
        .unwrap();
    let displays = session
        .runtime
        .virtual_outputs
        .values()
        .map(|surface| world_display(0, surface))
        .collect::<Vec<_>>();
    assert_eq!(displays.len(), 2);
    for display in &displays {
        assert_eq!(display.bounds, [0.0, 0.0, 640.0, 480.0]);
        assert_eq!(display.scale, 1.25);
    }
    assert_eq!(draw(&session, &mut host), (800, 600));
    assert!(host.drew_output(MIRROR) && host.drew_output(OUTPUT));

    // The broker draws the mirror alone for something private: its lockdown
    // stays, and so does all of the source's.
    assert!(!host.output_left_daemon(MIRROR, false));
    assert!(!host.drew_output(MIRROR) && host.drew_output(OUTPUT));

    session.runtime.apply_display_configuration(&alone).unwrap();
    assert_eq!(draw(&session, &mut host), (1000, 700));
    let before = told().len();
    host.remove_output_swapchain(MIRROR);
    assert!(!host.drew_output(MIRROR) && host.drew_output(OUTPUT));
    assert!(
        matches!(
            &told()[before..],
            [RendererMessage::DropOutput { output_id: MIRROR }]
        ),
        "only the mirror goes, its lockdown with it"
    );
    host.shutdown();
}
