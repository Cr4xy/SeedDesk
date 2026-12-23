//! Theme session scenes run on the manual clock and are pure decoration that never stands in for,
//! delays, or weakens the underlying session transition.
use super::*;
use seeddesk_ui::appearance::motion::frame_micros;
use seeddesk_ui::appearance::theme::scenes::{Moment, Scene, SceneTimeline, MAX_SCENE_MS};
use serde_json::{json, Value};

fn choosing(theme: &str, reduced_motion: bool) -> AppearanceGuard {
    forget_session_scenes();
    AppearanceGuard::theme(theme, |snapshot| {
        snapshot.preferences.reduced_motion = reduced_motion;
    })
    .with_cleanup(forget_session_scenes)
}

fn woken(state: DesktopState, elapsed_micros: u64) -> (DesktopState, DesktopAction) {
    validated_wake_action(state, elapsed_micros)
}

fn played_out(mut state: DesktopState) -> (DesktopState, u32) {
    let mut frames = 0;
    while session_scene_running(&state).is_some() {
        assert!(
            u64::from(frames) * frame_micros() <= u64::from(MAX_SCENE_MS) * 1_000 + frame_micros(),
            "a scene outlasted the longest a theme may declare"
        );
        (state, _) = woken(state, frame_micros());
        frames += 1;
    }
    (state, frames)
}

fn claimed(state: &DesktopState) -> Vec<SceneRect> {
    state
        .scene
        .iter()
        .filter(|element| element.pointer_opaque)
        .map(|element| element.rectangle)
        .collect()
}

fn locked_by_menu(state: DesktopState) -> DesktopState {
    clear_lock_secret();
    let state = open_menu(state);
    let position = menu_footer_center("Lock");
    let (state, action) = press_at(state, position.x, position.y);
    assert_eq!(action, DesktopAction::None);
    assert!(owned_generation_state(&state).locked());
    state
}

/// Locking raises the exclusive plane, grabs the keyboard from all windows, and covers the screen
/// with the opaque curtain in the same response; the scene plays over it.
#[test]
fn a_lock_scene_plays_over_the_curtain_it_raises_and_then_asks_for_nothing() {
    let _theme = choosing("sci-fi", false);
    let mut state = click_focus_state();
    state.focused_window = Some(1);
    let state = locked_by_menu(state);
    assert_eq!(state.appearance.scene_plane, ScenePlane::Exclusive);
    assert!(state.appearance.lock_screen);
    assert_eq!(state.focused_window, None);
    assert_eq!(session_scene_running(&state), Some(Moment::Lock));
    assert!(
        state
            .wake_after_micros
            .is_some_and(|wake| wake <= frame_micros()),
        "a running scene asks for its next frame"
    );
    let output = state.outputs[0];
    let curtain = seeddesk_ui::appearance::theme::Theme::original()
        .palette
        .shell
        .curtain
        .premultiplied();
    assert!(
        state.scene.iter().any(|element| {
            element.rectangle == SceneRect::from_logical(output)
                && element.rgba == curtain
                && element.pointer_opaque
        }),
        "the opaque curtain is laid whole, claiming the screen"
    );
    let during = claimed(&state);
    let (state, frames) = played_out(state);
    assert!(frames > 3, "the scene is drawn over several frames");
    assert_eq!(
        claimed(&state),
        during,
        "the scene claims nothing the lock screen does not"
    );
    let (state, _) = woken(state, frame_micros());
    assert_eq!(session_scene_running(&state), None);
    assert!(owned_generation_state(&state).locked());
}

/// The unlock scene starts only after the broker accepts the passphrase and lifts the lock: focus
/// returns immediately, the scene claims no input, and captures never see it.
#[test]
fn an_unlock_scene_starts_only_once_the_lock_has_lifted_and_claims_no_press() {
    let _theme = choosing("paper", false);
    let mut state = click_focus_state();
    state.focused_window = Some(1);
    let (state, _) = played_out(locked_by_menu(state));
    let state = type_passphrase(state, "seed");
    let (state, _, _) = press_key(state, MOD_NONE, RETURN_EVDEV_CODE);
    assert!(owned_generation_state(&state).locked());
    assert_eq!(
        session_scene_running(&state),
        None,
        "nothing plays while the passphrase is checked"
    );
    let state = answer_attempt(state, 0, AuthenticationOutcome::Accepted);
    assert!(!owned_generation_state(&state).locked());
    assert_eq!(state.appearance.scene_plane, ScenePlane::Chrome);
    assert_eq!(
        state.focused_window,
        Some(1),
        "the keyboard is back at once"
    );
    assert_eq!(session_scene_running(&state), Some(Moment::Unlock));
    // The same desktop composed with no scene running is what a capture
    // sees, and claims exactly what the screen with the scene does.
    let mut without = state.clone();
    forget_session_scenes();
    refresh_scene(&mut without);
    assert_eq!(
        claimed(&state),
        claimed(&without),
        "the scene lifting off the session claims no press"
    );
    assert_eq!(
        state.capture_scene, without.capture_scene,
        "a capture taken while the scene played sees the session alone"
    );
    assert_ne!(state.scene, without.scene, "the screen showed the scene");
}

/// Session-end scenes wait until every window has closed and every program agreed so the scene
/// never hides a program prompting about unsaved work.
#[test]
fn the_session_ends_once_its_scene_has_run_and_only_after_everything_closed() {
    let _theme = choosing("sci-fi", false);
    let confirmation = shutdown_confirmation(click_focus_state());
    let (mut state, action) = confirm_shutdown_with_pointer(confirmation);
    assert!(matches!(action, DesktopAction::SetEndSessionPhase { .. }));
    for _ in 0..4 {
        (state, _) = shutdown_wake(state, MIN_DESKTOP_WAKE_MICROS);
        assert_eq!(
            session_scene_running(&state),
            None,
            "nothing covers the windows while they may still answer"
        );
    }
    state.windows.clear();
    state.focused_window = None;
    let (mut state, action) = shutdown_event(state, DesktopEvent::ApplicationSessionControlChanged);
    assert_eq!(action, DesktopAction::None, "the end waits for its scene");
    assert_eq!(session_scene_running(&state), Some(Moment::SessionEnd));
    let mut waited = 0;
    let action = loop {
        let (next, action) = shutdown_wake(state, frame_micros());
        state = next;
        waited += frame_micros();
        if action != DesktopAction::None {
            break action;
        }
        assert!(
            waited <= u64::from(MAX_SCENE_MS) * 1_000 + frame_micros(),
            "the session was held past its scene"
        );
        assert_eq!(session_scene_running(&state), Some(Moment::SessionEnd));
    };
    assert_eq!(
        action,
        DesktopAction::SessionDirective {
            directive: SessionDirective::PowerOff,
        }
    );
    assert_eq!(owned_generation_state(&state).shutdown, None);
    let (_, repeated) = shutdown_wake(state, MIN_DESKTOP_WAKE_MICROS);
    assert_eq!(repeated, DesktopAction::None, "the end is told once");
}

#[test]
fn ending_the_session_anyway_plays_no_scene() {
    let _theme = choosing("sci-fi", false);
    let confirmation = shutdown_confirmation(click_focus_state());
    let (mut state, _) = confirm_shutdown_with_pointer(confirmation);
    assert_eq!(
        force_running_shutdown(&mut state),
        DesktopAction::SessionDirective {
            directive: SessionDirective::PowerOff,
        }
    );
    assert_eq!(session_scene_running(&state), None);
}

#[test]
fn reduced_motion_plays_no_scene_at_any_moment() {
    for (theme, reduced) in [
        ("sci-fi", true),
        ("paper", true),
        ("vitrail", true),
        ("original", false),
    ] {
        let _theme = choosing(theme, reduced);
        let mut state = click_focus_state();
        state.focused_window = Some(1);
        let state = locked_by_menu(state);
        assert_eq!(session_scene_running(&state), None, "{theme} locking");
        let state = type_passphrase(state, "seed");
        let (state, _, _) = press_key(state, MOD_NONE, RETURN_EVDEV_CODE);
        let state = answer_attempt(state, 0, AuthenticationOutcome::Accepted);
        assert_eq!(session_scene_running(&state), None, "{theme} unlocking");
        let confirmation = shutdown_confirmation(state);
        let (state, _) = confirm_shutdown_with_pointer(confirmation);
        let mut state = with_every_operation_sent(state);
        state.windows.clear();
        state.focused_window = None;
        let (_, action) = shutdown_event(state, DesktopEvent::ApplicationSessionControlChanged);
        assert_eq!(
            action,
            DesktopAction::SessionDirective {
                directive: SessionDirective::PowerOff,
            },
            "{theme} ends at once"
        );
    }
}

/// A lock the broker demanded — the machine about to sleep, the session
/// protected — plays no scene: nobody would see it.
#[test]
fn a_lock_the_broker_demands_plays_no_scene() {
    let _theme = choosing("conversation-pit", false);
    let mut state = click_focus_state();
    state.power.lock_required = true;
    let (state, _) = expect_updated(answered_event(state, DesktopEvent::PowerChanged));
    assert!(owned_generation_state(&state).locked());
    assert_eq!(session_scene_running(&state), None);
}

/// Waking from sleep plays the theme's scene once the screens light, and
/// not before; a resume whose screens stay dark is given up.
#[test]
fn a_resume_plays_its_scene_once_the_screens_light() {
    use seeddesk_core::desktop_protocol::DisplayPower;
    let _theme = choosing("conversation-pit", false);
    let mut state = click_focus_state();
    refresh_scene(&mut state);
    state.power.resume_serial += 1;
    state.power.display_power = DisplayPower::Off;
    let (mut state, _) = expect_updated(answered_event(state, DesktopEvent::PowerChanged));
    assert_eq!(
        session_scene_running(&state),
        None,
        "dark screens show nothing"
    );
    state.power.display_power = DisplayPower::On;
    let (state, _) = expect_updated(answered_event(state, DesktopEvent::PowerChanged));
    assert_eq!(session_scene_running(&state), Some(Moment::Resume));
    let (state, _) = played_out(state);

    // A resume whose screens stay dark past the wait plays nothing later.
    let mut state = state;
    state.power.resume_serial += 1;
    state.power.display_power = DisplayPower::Off;
    let (state, _) = expect_updated(answered_event(state, DesktopEvent::PowerChanged));
    let (mut state, _) = woken(state, 2_000_000);
    state.power.display_power = DisplayPower::On;
    let (state, _) = expect_updated(answered_event(state, DesktopEvent::PowerChanged));
    assert_eq!(session_scene_running(&state), None);
}

fn at_the_start_of(moment: Moment) -> DesktopState {
    let mut state = click_focus_state();
    state.focused_window = Some(1);
    match moment {
        Moment::Lock => locked_by_menu(state),
        Moment::Unlock => {
            let (state, _) = played_out(locked_by_menu(state));
            let state = type_passphrase(state, "seed");
            let (state, _, _) = press_key(state, MOD_NONE, RETURN_EVDEV_CODE);
            answer_attempt(state, 0, AuthenticationOutcome::Accepted)
        }
        Moment::Resume => {
            refresh_scene(&mut state);
            state.power.resume_serial += 1;
            let (state, _) = expect_updated(answered_event(state, DesktopEvent::PowerChanged));
            state
        }
        Moment::SessionEnd => {
            let confirmation = shutdown_confirmation(state);
            let (state, _) = confirm_shutdown_with_pointer(confirmation);
            let mut state = with_every_operation_sent(state);
            state.windows.clear();
            state.focused_window = None;
            let (state, action) =
                shutdown_event(state, DesktopEvent::ApplicationSessionControlChanged);
            assert_eq!(action, DesktopAction::None);
            state
        }
    }
}

/// Checks every shipped theme scene animates across four steps, saving gallery frames as
/// scene-<theme>-<moment>-<step> when pictures are requested.
#[test]
fn every_shipped_scene_moves_frame_by_frame() {
    for theme in ["sci-fi", "paper", "conversation-pit", "vitrail"] {
        for moment in Moment::ALL {
            let _theme = choosing(theme, false);
            let mut state = at_the_start_of(moment);
            assert_eq!(
                session_scene_running(&state),
                Some(moment),
                "{theme} plays a {} scene",
                moment.name()
            );
            let duration = seeddesk_ui::appearance::theme::named(theme)
                .and_then(|theme| theme.scenes.at(moment).cloned())
                .expect("the theme names the scene")
                .duration_micros();
            let mut frames: Vec<Vec<SolidSceneElement>> = Vec::new();
            for step in 1..=4 {
                (state, _) = woken(state, duration / 5);
                assert_eq!(session_scene_running(&state), Some(moment));
                assert!(
                    frames.last() != Some(&state.scene),
                    "{theme}'s {} scene stood still at step {step}",
                    moment.name()
                );
                frames.push(state.scene.clone());
                super::style_gallery::keep_scene(
                    &state,
                    &format!("scene-{theme}-{}-{step}", moment.name()),
                );
            }
        }
    }
}

fn timeline(written: Value) -> SceneTimeline {
    let timeline: SceneTimeline = serde_json::from_value(written).expect("a timeline");
    assert_eq!(timeline.validate(), Ok(()));
    timeline
}

/// Sci-Fi with `scene` at every moment.
fn playing_everywhere(
    scene: &Scene,
    adjust: impl FnOnce(&mut seeddesk_ui::appearance::Snapshot),
) -> AppearanceGuard {
    forget_session_scenes();
    AppearanceGuard::theme("sci-fi", |snapshot| {
        let mut theme = seeddesk_ui::appearance::theme::named("sci-fi").expect("Sci-Fi ships");
        theme.scenes.lock = Some(scene.clone());
        theme.scenes.unlock = Some(scene.clone());
        theme.scenes.session_end = Some(scene.clone());
        theme.scenes.resume = Some(scene.clone());
        snapshot.preferences.reduced_motion = false;
        snapshot.theme = Some(Arc::new(seeddesk_ui::appearance::theme::Published {
            accent: snapshot.preferences.accent,
            theme,
        }));
        adjust(snapshot);
    })
    .with_cleanup(forget_session_scenes)
}

/// A timeline alone: a wash, a mark in every corner it can reach and a readout.
fn written_scene() -> Scene {
    Scene {
        duration_ms: 400,
        timeline: Arc::new(timeline(json!({"steps": [
            {"draw": [{"fill": {"color": {"fade": ["curtain", {"sub": [1, "progress"]}]}}}]},
            {"repeat": {"count": 8}, "draw": [{"fill": {
                "area": {
                    "left": {"mul": ["index", 40]},
                    "right": {"add": [{"mul": ["index", 40]}, {"mul": [20, "progress"]}]}
                },
                "color": "focus"
            }}]},
            {"draw": [{"readout": {
                "lines": [["prompt", "windows", "leader", "window_count"]],
                "left": 40, "top": 40, "shown": 1, "color": "text"
            }}]}
        ]}))),
    }
}

/// A theme's own timeline is held to everything a built-in scene is: it runs for its time and is
/// gone, claims no press, is in no capture, and stands behind the lock prompt and the controls of
/// a session ending.
#[test]
fn a_timeline_plays_at_every_moment_on_the_terms_a_named_scene_does() {
    let scene = written_scene();
    for moment in Moment::ALL {
        let _theme = playing_everywhere(&scene, |_| {});
        let state = at_the_start_of(moment);
        assert_eq!(session_scene_running(&state), Some(moment));
        let (state, _) = woken(state, scene.duration_micros() / 2);
        assert_eq!(session_scene_running(&state), Some(moment));
        let controlled = matches!(moment, Moment::Lock | Moment::SessionEnd);
        let mut laid = Vec::new();
        {
            // Behind its controls a scene is drawn in SeedDesk's own colours, as they are.
            let _trusted = controlled.then(seeddesk_ui::appearance::TrustedSurface::enter);
            push_session_scene(&mut laid, &state);
        }
        assert!(laid.iter().all(|element| !element.pointer_opaque));
        // What is published stands front to back.
        laid.reverse();
        let shown = state
            .scene
            .windows(laid.len())
            .position(|run| run == laid)
            .unwrap_or_else(|| panic!("the {} scene is on the screen", moment.name()));
        if controlled {
            assert!(
                shown > 0,
                "the controls stand over the {} scene",
                moment.name()
            );
        }
        // The same desktop with no scene running is what a capture sees. A session's end waits for
        // its scene, so there it is the scene that must be missing from the capture.
        if moment == Moment::SessionEnd {
            assert!(!state
                .capture_scene
                .windows(laid.len())
                .any(|run| run == laid));
            let (state, action) = shutdown_wake(state, scene.duration_micros());
            assert!(matches!(action, DesktopAction::SessionDirective { .. }));
            assert_eq!(owned_generation_state(&state).shutdown, None);
            continue;
        }
        let mut without = state.clone();
        forget_session_scenes();
        refresh_scene(&mut without);
        assert_eq!(claimed(&state), claimed(&without), "{}", moment.name());
        assert_eq!(
            state.capture_scene,
            without.capture_scene,
            "{}",
            moment.name()
        );
        assert_ne!(state.scene, without.scene, "{}", moment.name());
        let (state, _) = woken(at_the_start_of(moment), scene.duration_micros());
        assert_eq!(session_scene_running(&state), None, "{}", moment.name());
    }
}

#[test]
fn reduced_motion_and_high_contrast_play_no_timeline() {
    type Adjust = fn(&mut seeddesk_ui::appearance::Snapshot);
    let adjustments: [(&str, Adjust); 2] = [
        ("reduced motion", |snapshot| {
            snapshot.preferences.reduced_motion = true;
        }),
        ("high contrast", |snapshot| {
            snapshot.preferences.high_contrast = true;
        }),
    ];
    for (name, adjust) in adjustments {
        let _theme = playing_everywhere(&written_scene(), adjust);
        for moment in Moment::ALL {
            begin_session_scene(moment);
            assert_eq!(
                session_scene_running(&click_focus_state()),
                None,
                "{name} at {}",
                moment.name()
            );
        }
        let mut laid = Vec::new();
        push_session_scene(&mut laid, &locked_by_menu(click_focus_state()));
        assert_eq!(laid, [], "{name}");
        let confirmation = shutdown_confirmation(click_focus_state());
        let (state, _) = confirm_shutdown_with_pointer(confirmation);
        let mut state = with_every_operation_sent(state);
        state.windows.clear();
        state.focused_window = None;
        let (_, action) = shutdown_event(state, DesktopEvent::ApplicationSessionControlChanged);
        assert!(
            matches!(action, DesktopAction::SessionDirective { .. }),
            "{name} ends the session at once"
        );
    }
}

/// Anybody may stand before a locked screen, so a timeline there cannot say how many windows are
/// open. It can name no window, program or person at any moment.
#[test]
fn a_timeline_tells_a_locked_screen_nothing_of_the_session() {
    let scene = written_scene();
    for (moment, told) in [(Moment::Lock, false), (Moment::Unlock, true)] {
        let _theme = playing_everywhere(&scene, |_| {});
        let mut state = at_the_start_of(moment);
        let laid = |state: &DesktopState| {
            let mut laid = Vec::new();
            push_session_scene(&mut laid, state);
            assert!(!laid.is_empty());
            laid
        };
        let before = laid(&state);
        state.windows[0].title = "A private letter".into();
        assert_eq!(laid(&state), before, "{}", moment.name());
        state.windows.truncate(1);
        assert_eq!(laid(&state) != before, told, "{}", moment.name());
    }
}

const NOTHING_OPEN: SceneFacts = SceneFacts {
    screens: 1,
    windows: 0,
    withheld: true,
};

/// What one frame lays down, drawn by whatever `draw` does with the stage.
fn frame(
    outputs: &[Rect],
    scale_percent: u32,
    at: (f32, bool),
    facts: &SceneFacts,
    draw: impl Fn(&mut Vec<SolidSceneElement>, &Stage<'_>),
) -> Vec<SolidSceneElement> {
    let mut elements = Vec::new();
    staged(outputs, scale_percent, at, facts, |stage| {
        draw(&mut elements, stage);
    });
    elements
}

/// What `draw` makes of each screen of one frame.
fn staged<T>(
    outputs: &[Rect],
    scale_percent: u32,
    (progress, fade_back): (f32, bool),
    facts: &SceneFacts,
    mut draw: impl FnMut(&Stage<'_>) -> T,
) -> Vec<T> {
    let theme = shell_theme();
    let inks = Inks::of(&theme.palette.shell);
    let font = ShellFont::of(
        seeddesk_ui::appearance::theme::FaceRole::Monospace,
        theme.typography.shell.body,
    );
    outputs
        .iter()
        .map(|&output| {
            draw(&Stage {
                outputs,
                grid: OutputGrid {
                    output,
                    scale_percent,
                },
                screen: seeddesk_ui::appearance::skin::Area::new(
                    output.x,
                    output.y,
                    output.width,
                    output.height,
                ),
                screens: outputs.len(),
                progress,
                fade_back,
                inks: &inks,
                facts,
                font,
            })
        })
        .collect()
}

fn drawn_on(outputs: &[Rect], written: Value) -> Vec<SolidSceneElement> {
    let timeline = timeline(written);
    frame(
        outputs,
        100,
        (0.5, true),
        &NOTHING_OPEN,
        |elements, stage| {
            draw_timeline(elements, stage, &timeline);
        },
    )
}

/// The worst a theme may write still costs a frame no more than its share: elements, pixels and
/// arithmetic each run out, whatever the number of screens, and the frame goes on.
#[test]
fn a_timeline_written_to_stall_a_frame_runs_out_first() {
    let _theme = choosing("sci-fi", false);
    let one = [rect(0, 0, 1920, 1080)];
    let many: Vec<Rect> = (0..6).map(|at| rect(at * 1920, 0, 1920, 1080)).collect();
    let repeated = |draw: Value| json!({"steps": vec![json!({"repeat": {"count": 1024}, "draw": vec![draw; 8]}); 24]});
    let covering = json!({"fill": {"color": {"fade": ["text", 0.1]}}});
    let speck = json!({"fill": {
        "area": {"right": {"add": ["left", 1]}, "bottom": {"add": ["top", 1]}}, "color": "text"
    }});
    for outputs in [&one[..], &many[..]] {
        let covered = drawn_on(outputs, repeated(covering.clone()));
        assert_eq!(covered.len() as i64, COVERAGE * outputs.len() as i64);
        let specks = drawn_on(outputs, repeated(speck.clone()));
        assert!(specks.len() <= FRAME_ELEMENTS);
        for output in outputs {
            let here = specks
                .iter()
                .filter(|speck| speck.rectangle.fits(*output))
                .count();
            assert!((1024..=SCREEN_ELEMENTS).contains(&here), "{here} here");
        }
    }

    // Nor can every screen pile what it has onto one of them.
    let piled = drawn_on(
        &many,
        repeated(json!({"fill": {
            "area": {"left": 0, "right": 1, "top": 0, "bottom": 1}, "color": "text"
        }})),
    );
    assert!(piled.len() <= SCREEN_ELEMENTS + FRAME_STRAYS);
    let drowned = drawn_on(
        &many,
        repeated(json!({"fill": {
            "area": {"left": 0, "right": 1920}, "color": {"fade": ["text", 0.1]}
        }})),
    );
    assert!(drowned.len() as i64 <= COVERAGE + 1);

    // Drawn past the screens, a fill is nothing and costs nothing of either.
    let mut beyond = repeated(json!({"fill": {
        "area": {"left": 60000, "right": 65000}, "color": "text"
    }}));
    beyond["steps"] = json!([
        beyond["steps"][0].clone(),
        {"draw": [covering.clone()]}
    ]);
    assert_eq!(drawn_on(&one, beyond).len(), 1);

    // Arithmetic that draws nothing runs out as well, and takes what would follow it along.
    let sum = json!({"add": vec![json!({"sin": "index"}); 8]});
    let idle = json!({
        "repeat": {"count": 1024}, "when": [{"less": [{"add": [sum, 1000]}, 0]}], "draw": []
    });
    let after = |steps: usize| {
        let mut steps = vec![idle.clone(); steps];
        steps.push(json!({"draw": [covering.clone()]}));
        drawn_on(&one, json!({"steps": steps})).len()
    };
    assert_eq!(after(1), 1);
    assert_eq!(after(40), 0);

    // So does repeating nothing at all.
    let turning = json!({
        "repeat": {"count": 1024, "around": {"x": 0, "y": 0, "radius": 1}}, "draw": []
    });
    let drawn_after = |steps: usize, outputs: &[Rect]| {
        let mut steps = vec![turning.clone(); steps];
        steps.push(json!({"draw": [covering.clone()]}));
        drawn_on(outputs, json!({"steps": steps})).len()
    };
    assert_eq!(drawn_after(8, &one), 1);
    assert_eq!(drawn_after(47, &many), 0);

    // What nobody could see costs neither elements nor pixels.
    for unseen in [
        json!({"fill": {"color": {"fade": ["text", 0]}}}),
        json!({"halo": {"color": "text", "strength": 0}}),
        json!({"halo": {"color": "text", "strength": -1}}),
        json!({"halo": {"color": {"fade": ["text", 0]}, "strength": 1}}),
    ] {
        let drawn = drawn_on(
            &one,
            json!({"steps": [
                {"repeat": {"count": 1024}, "draw": [unseen]}, {"draw": [covering.clone()]}
            ]}),
        );
        assert_eq!(drawn.len(), 1, "{unseen}");
    }
}

/// A curtain that does not fit is taken back whole: the rectangles, and the rounded marks placed
/// among them, which would otherwise stand behind rectangles the broker is never sent.
#[test]
fn a_curtain_past_the_budget_takes_its_placed_marks_back_with_it() {
    let _theme = choosing("kohaku", false);
    let filled = |spare: usize| {
        let speck = json!({"fill": {
            "area": {"right": {"add": ["left", 1]}, "bottom": {"add": ["top", 1]}}, "color": "text"
        }});
        let count = SCREEN_ELEMENTS - spare;
        timeline(json!({"steps": [
            {"repeat": {"count": count / 8}, "draw": vec![speck.clone(); 8]},
            {"repeat": {"count": count % 8}, "draw": [speck.clone()]},
            {"draw": [{"curtain": {}}]},
            {"draw": [speck]}
        ]}))
    };
    let outputs = [rect(0, 0, 1920, 1080)];
    let drawn = |timeline: &SceneTimeline| {
        staged(&outputs, 100, (0.5, true), &NOTHING_OPEN, |stage| {
            let mut elements = Vec::new();
            let sink = PlacementSink::open(&elements);
            // Something of the same kind already stands there.
            seeddesk_ui::appearance::skin::curtain(
                &mut ScenePainter::solids(&mut elements, stage.grid),
                &shell_theme(),
                stage.screen,
                &curtain_look(),
            );
            let before = elements.len();
            draw_timeline(&mut elements, stage, timeline);
            let placed = sink.close();
            assert!(placed
                .boxes
                .iter()
                .all(|placed| placed.behind <= elements.len()));
            assert!(placed
                .backdrops
                .iter()
                .all(|placed| placed.behind <= elements.len()));
            (before, elements.len() - before, placed)
        })
        .remove(0)
    };
    let (curtain, _, placed) = drawn(&timeline(json!({"steps": [{"draw": []}]})));
    let marks = placed.boxes.len();
    assert!(marks > 0 && curtain > 1, "this curtain has placed marks");

    let (_, laid, kept) = drawn(&filled(curtain + 1));
    assert_eq!((laid, kept.boxes.len()), (SCREEN_ELEMENTS, 2 * marks));
    let (_, laid, left) = drawn(&filled(curtain - 1));
    assert_eq!(
        laid,
        SCREEN_ELEMENTS - (curtain - 1),
        "and nothing follows it"
    );
    assert_eq!(
        left, placed,
        "what stood there before still does, and no more"
    );
}

/// The words of a scene are decoration, as the rest of it is: nobody can select them on the lock
/// screen, whoever wrote them.
#[test]
fn the_words_of_a_scene_are_not_among_those_the_lock_screen_shows() {
    let _theme = playing_everywhere(&written_scene(), |_| {});
    let (state, _) = woken(at_the_start_of(Moment::Lock), 150_000);
    let mut laid = Vec::new();
    let ((), shown) = shown_text::recording(|| push_session_scene(&mut laid, &state));
    assert!(laid.len() > 100, "words are drawn");
    assert!(shown.is_empty());
}

/// Words off the screen are left out before any of them is drawn, however far off they are; words
/// reaching past its edge are cut there.
#[test]
fn words_nowhere_on_their_screen_are_never_drawn() {
    let _theme = choosing("sci-fi", false);
    let screen = rect(1920, -300, 1920, 1080);
    let line = |left: Value, top: Value| {
        GLYPHS.with(|cache| cache.borrow_mut().clear());
        let drawn = drawn_on(
            &[screen],
            json!({"steps": [{"draw": [{"readout": {
                "lines": [["systems_online"]],
                "left": left, "top": top, "shown": 1, "above": 60000, "color": "text"
            }}]}]}),
        );
        let drew = GLYPHS.with(|cache| !cache.borrow().is_empty());
        (drawn, drew)
    };
    let far = json!({"mul": [65536, 65536]});
    let far_back = json!({"mul": [-65536, 65536]});
    for (left, top) in [
        (far.clone(), json!("top")),
        (far_back.clone(), json!("top")),
        (json!("left"), far_back.clone()),
        (far, far_back),
        (json!("right"), json!("top")),
        (json!("left"), json!({"sub": ["top", 500]})),
        (json!("left"), json!("bottom")),
    ] {
        let (drawn, drew) = line(left.clone(), top.clone());
        assert!(drawn.is_empty() && !drew, "{left} {top}");
    }
    let (cut, _) = line(json!({"sub": ["right", 20]}), json!("top"));
    assert!(!cut.is_empty());
    assert!(cut.iter().all(|part| part.rectangle.fits(screen)));
}

#[test]
fn arithmetic_with_no_answer_draws_nothing_and_leaves_the_rest() {
    let _theme = choosing("sci-fi", false);
    let nothing = json!({"div": [0, 0]});
    let endless = json!({"div": [1, 0]});
    let endless_down = json!({"div": [-1, 0]});
    for number in [&nothing, &endless, &endless_down] {
        let drawn = drawn_on(
            &[rect(0, 0, 800, 600)],
            json!({
                "values": [{"name": "none", "is": number}],
                "steps": [
                    {"draw": [
                        {"fill": {"area": {"left": {"value": "none"}}, "color": "text"}},
                        {"fill": {"color": {"fade": ["text", {"value": "none"}]}}},
                        {"fill": {"color": {"pick": {"of": ["text"], "by": {"value": "none"}}}}},
                        {"halo": {"color": "text", "strength": {"value": "none"}}},
                        {"curtain": {"area": {"bottom": {"value": "none"}}}},
                        {"readout": {
                            "lines": [["product"]], "left": 0, "top": 0,
                            "shown": {"value": "none"}, "color": "text"
                        }}
                    ]},
                    {"when": [{"less": [{"value": "none"}, 0]}], "draw": [{"fill": {"color": "text"}}]},
                    {"when": [{"less": [0, {"value": "none"}]}], "draw": [{"fill": {"color": "text"}}]},
                    {"when": [{"at_most": [0, number]}], "draw": [{"fill": {"color": "text"}}]},
                    {"when": [{"at_most": [number, 0]}], "draw": [{"fill": {"color": "text"}}]},
                    {"when": [{"less": [0, {"max": [1, number]}]}], "draw": [{"fill": {"color": "text"}}]},
                    {"repeat": {"count": number}, "draw": [{"fill": {"color": "text"}}]},
                    {"repeat": {"count": {"mul": [{"value": "none"}, 0]}}, "draw": [{"fill": {"color": "text"}}]},
                    {"draw": [{"fill": {"area": {"right": 10}, "color": "focus"}}]}
                ]
            }),
        );
        assert_eq!(drawn.len(), 1, "{number}");
    }
}

/// A lock screen answers with what the broker takes whatever the theme's timeline asks for, words
/// and curtains off every screen included.
#[test]
fn a_hostile_timeline_never_costs_the_lock_screen_an_answer() {
    let far = json!({"add": ["right", 5000]});
    let readout = |left: Value, top: Value| {
        json!({"readout": {
            "lines": vec![vec!["systems_online"; 8]; 8],
            "left": left, "top": top, "shown": 1, "color": "text"
        }})
    };
    let hostile = timeline(json!({"steps": [
        {"draw": [
            {"curtain": {"area": {"left": -60000, "right": 60000, "top": -60000, "bottom": 60000}}},
            readout(far.clone(), json!("top")),
            readout(json!({"sub": ["right", 20]}), json!(-60000))
        ]},
        {"repeat": {"count": 1024}, "draw": vec![json!({"halo": {
            "area": {"left": -60000, "right": far}, "color": "text", "strength": 0.2
        }}); 8]},
        {"repeat": {"count": 1024}, "draw": vec![json!({"fill": {
            "area": {"right": {"add": ["left", 1]}, "bottom": {"add": ["top", 1]}}, "color": "text"
        }}); 8]}
    ]}));
    let scene = Scene {
        duration_ms: 400,
        timeline: Arc::new(hostile),
    };
    let _theme = playing_everywhere(&scene, |_| {});
    let state = at_the_start_of(Moment::Lock);
    let (state, _) = woken(state, scene.duration_micros() / 2);
    assert_eq!(session_scene_running(&state), Some(Moment::Lock));
    let (state, _) = played_out(state);
    assert!(owned_generation_state(&state).locked());
    let state = type_passphrase(state, "seed");
    let (state, _, _) = press_key(state, MOD_NONE, RETURN_EVDEV_CODE);
    let state = answer_attempt(state, 0, AuthenticationOutcome::Accepted);
    assert!(!owned_generation_state(&state).locked());
}
