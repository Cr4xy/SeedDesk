//! Several windows on their way at once over three displays whose textures
//! cannot hold every window's chrome: the composition falls back to moved
//! solids, and what it answers with is always something the broker adopts.
use super::*;
use seeddesk_core::desktop_protocol::is_premultiplied;

/// `theme` chosen for as long as the answer lives, sending no particles
/// flying, whose wake-ups these tests do not count.
fn choosing(theme: &str) -> AppearanceGuard {
    AppearanceGuard::shipped_theme(theme, false, false)
}

fn three_displays() -> DesktopState {
    let mut state = click_focus_state();
    state.outputs = vec![
        rect(0, 0, 1966, 823),
        rect(0, 823, 1920, 1080),
        rect(1920, 823, 1920, 1080),
    ];
    rehome_displays(&mut state);
    for (display, (width, height, scale)) in
        state
            .displays
            .iter_mut()
            .zip([(3440, 1440, 175), (3840, 2160, 200), (1920, 1080, 100)])
    {
        display.mode = mode(width, height, 60_000);
        display.modes = vec![display.mode];
        display.scale_percent = scale;
    }
    state.windows.truncate(1);
    state.windows[0].rectangle = state.outputs[1];
    state.focused_window = Some(1);
    state.pointer = pt(3000.0, 1000.0);
    let mut state = migrate_state(state);
    refresh_scene(&mut state);
    state
}

fn arriving(mut state: DesktopState, count: usize) -> DesktopState {
    for (index, x) in [100, 720, 1340].into_iter().take(count).enumerate() {
        let mut window = state.windows[0].clone();
        window.id = 7 + index as u64;
        window.decoration = WindowDecoration::Server;
        window.title = format!("Window {index}");
        window.rectangle = rect(x, 1066, 580, 590);
        window.presentation = WindowPresentation::default();
        state.windows.push(window);
    }
    state.focused_window = Some(7);
    state
}

fn with_windows(state: DesktopState, count: usize) -> DesktopState {
    let mut state = arriving(state, count);
    refresh_scene(&mut state);
    state
}

fn adopted(label: &str, before: &DesktopState, after: &DesktopState) -> SceneRungs {
    validate_migration(before, after)
        .unwrap_or_else(|error| panic!("{label}: the broker adopts it: {error:#}"));
    for scene in [&after.scene, &after.capture_scene] {
        let drawn = busiest_display_primitives(
            scene,
            &after.scene_rasters,
            &after.background,
            &after.background_rasters,
            &after.outputs,
        );
        assert!(drawn <= SCENE_ELEMENT_BUDGET, "{label}: {drawn} elements");
        assert!(
            scene.iter().all(|solid| is_premultiplied(solid.rgba)),
            "{label}: a solid is brighter than its alpha"
        );
    }
    let rungs = composed_rungs().expect("composed");
    assert_eq!(
        SceneRungs {
            chrome: MovingChrome::Whole,
            ..rungs
        },
        SceneRungs::TOP,
        "{label}: nothing but the moving chrome gave anything up"
    );
    rungs
}

/// The moments of a transition looked at, in microseconds since the one
/// before: 60, 120, 200, 300, 450 and 700 milliseconds into it.
const STEPS: [u64; 6] = [60_000, 60_000, 80_000, 100_000, 150_000, 250_000];

fn run(
    label: &str,
    before: &DesktopState,
    mut state: DesktopState,
    fallback: bool,
) -> MovingChrome {
    let lower = |one: MovingChrome, other: MovingChrome| {
        if !one.takes_effect() || !other.takes_effect() {
            MovingChrome::Plain
        } else if !one.glows() || !other.glows() {
            MovingChrome::WithoutGlow
        } else {
            MovingChrome::Whole
        }
    };
    let mut lowest = adopted(label, before, &state).chrome;
    let mut as_solids = moving_chrome_was_drawn();
    for (step, elapsed_micros) in STEPS.into_iter().enumerate() {
        let held = state.clone();
        state = woken(state, elapsed_micros);
        lowest = lower(
            lowest,
            adopted(&format!("{label}, step {step}"), &held, &state).chrome,
        );
        as_solids |= moving_chrome_was_drawn();
    }
    if fallback {
        assert!(as_solids, "{label}: the chrome was drawn as moved solids");
    }
    lowest
}

fn woken(state: DesktopState, elapsed_micros: u64) -> DesktopState {
    let (state, _) = expect_updated(answered_event(state, DesktopEvent::Wake { elapsed_micros }));
    state
}

fn run_every_way(theme: &str) -> Vec<(String, MovingChrome)> {
    let _theme = choosing(theme);
    let mut ran = Vec::new();
    // Two windows and more give up their runs by themselves; one does only
    // where the fallback is forced.
    for (forced, counts) in [(false, [2, 3].as_slice()), (true, [1].as_slice())] {
        let _unpresented = forced.then(UnpresentedScope::enter);
        for count in counts.iter().copied() {
            let fallback = forced || count >= 2;
            let label = |way: &str| format!("{theme}, {count} {way}, forced {forced}");
            let before = arriving(three_displays(), count);
            let mut opening = before.clone();
            refresh_scene(&mut opening);
            let opened = label("opening");
            ran.push((opened.clone(), run(&opened, &before, opening, fallback)));

            let standing = || {
                let mut state = with_windows(three_displays(), count);
                for _ in 0..6 {
                    state = woken(state, 500_000);
                }
                state
            };
            let before = standing();
            let mut leaving = before.clone();
            for window in 0..count as u64 {
                minimize_window(&mut leaving, 7 + window);
            }
            refresh_scene(&mut leaving);
            let minimised = label("minimising");
            ran.push((
                minimised.clone(),
                run(&minimised, &before, leaving, fallback),
            ));

            let before = standing();
            let mut leaving = before.clone();
            for window in 0..count as u64 {
                hold_window_closes(
                    &mut leaving,
                    DesktopAction::RequestWindow {
                        window: 7 + window,
                        request: WindowRequest::Close,
                    },
                );
            }
            refresh_scene(&mut leaving);
            let closing = label("closing");
            ran.push((closing.clone(), run(&closing, &before, leaving, fallback)));
        }
    }
    ran
}

/// Sci-Fi's glow is the first thing a composition gives up, and it is enough:
/// the hologram stays on the chrome of every window, and no colour of it is
/// brighter than its alpha.
#[test]
fn sci_fi_windows_moving_together_give_up_their_glow_and_nothing_else() {
    let ran = run_every_way("sci-fi");
    assert!(
        ran.iter().all(|(_, chrome)| chrome.takes_effect()),
        "the effect stays: {ran:?}"
    );
    assert!(
        ran.iter().any(|(_, chrome)| !chrome.glows()),
        "three windows opening together are more than a display draws: {ran:?}"
    );
    assert!(
        ran.iter().any(|(_, chrome)| chrome.glows()),
        "a composition that fits keeps its glow: {ran:?}"
    );
}

/// Paper's shadows and effects cost far less, so everything fits and nothing
/// is given up, however many windows move and however they are drawn.
#[test]
fn paper_windows_moving_together_keep_their_shadow_and_their_effect() {
    let ran = run_every_way("paper");
    assert!(
        ran.iter().all(|(_, chrome)| *chrome == MovingChrome::Whole),
        "{ran:?}"
    );
}

/// Two windows opening together are more runs than the broker's textures
/// hold here, so Paper's title bars and its ring are drawn as solids through
/// its effect: the same composition without the effect is another picture.
#[test]
fn paper_s_fallback_draws_its_effect_on_the_chrome() {
    let _theme = choosing("paper");
    let before = three_displays();
    let state = with_windows(before, 2);
    let state = woken(state, 60_000);
    assert!(
        state.appearance.gpu_scene.scene_presentations.is_empty(),
        "the broker's textures are too small for the runs"
    );
    let _unpresented = UnpresentedScope::enter();
    let drawn = |chrome| {
        let composed = compose_scene_at(
            &state,
            None,
            SceneRungs {
                chrome,
                ..SceneRungs::TOP
            },
            state.appearance.scene_plane,
        );
        composed.finalized().0
    };
    let whole = drawn(MovingChrome::Whole);
    let without_effect = drawn(MovingChrome::Plain);
    assert_ne!(whole, without_effect, "the effect is drawn on the chrome");
    for solid in &whole {
        assert!(
            state.scene.contains(solid),
            "what the answer carries is the chrome through its effect"
        );
    }
}

/// The ladder leaves out the glow, then the effect, then goes on to what
/// stands still, and changes nothing where no chrome moves.
#[test]
fn the_ladder_sheds_moving_chrome_before_anything_standing() {
    let heavy = SceneCost {
        busiest: SCENE_ELEMENT_BUDGET + 1,
        elements: SCENE_ELEMENT_BUDGET + 1,
        rasters: 0,
        raster_bytes: 0,
    };
    let moving = Moving {
        surfaces: true,
        chrome: true,
    };
    let mut rungs = SceneRungs::TOP;
    let mut walked = Vec::new();
    while let Some(lower) = rungs.below(heavy, moving) {
        rungs = lower;
        walked.push((rungs.chrome, rungs.moving, rungs.standing));
    }
    assert_eq!(walked[0].0, MovingChrome::WithoutGlow);
    assert_eq!(walked[1].0, MovingChrome::Plain);
    assert!(walked[..2].iter().all(
        |(_, moving, standing)| *standing == SceneRungs::TOP.standing
            && *moving == SceneRungs::TOP.moving
    ));
    assert!(walked[2..]
        .iter()
        .all(|(chrome, _, _)| *chrome == MovingChrome::Plain));
    assert_eq!(walked[2].2, SceneRungs::TOP.standing, "a menu goes next");
    assert_eq!(
        SceneRungs::TOP
            .below(
                heavy,
                Moving {
                    surfaces: false,
                    chrome: false
                }
            )
            .map(|rungs| rungs.chrome),
        Some(MovingChrome::Whole)
    );
}
