//! Tests for desktop/window_bend.rs: desktop-switch transitions driven on the manual clock, and
//! that the desktop itself bends no window on its way under Original or reduced motion.
use super::*;
use seeddesk_core::desktop_protocol::{Deformation, WindowVisualTransform};
use seeddesk_ui::appearance::theme::named;

/// `theme` chosen, with reduced motion on or off, for as long as the answer
/// lives. Its particles are left out: they ask for a wake-up of their own,
/// which these tests do not count (`particle_events` does).
fn choosing(theme: &str, reduced_motion: bool) -> AppearanceGuard {
    choosing_whole(theme, reduced_motion, false)
}

fn choosing_whole(theme: &str, reduced_motion: bool, particles: bool) -> AppearanceGuard {
    AppearanceGuard::shipped_theme(theme, reduced_motion, particles)
}

fn woken(state: DesktopState, elapsed_micros: u64) -> DesktopState {
    validated_wake(state, elapsed_micros)
}

fn desktop() -> DesktopState {
    let mut state = click_focus_state();
    state.pointer = Point { x: 500.0, y: 120.0 };
    refresh_scene(&mut state);
    woken(state, 1_000_000)
}

fn arriving(mut state: DesktopState) -> DesktopState {
    let mut window = state.windows[0].clone();
    window.id = 7;
    window.rectangle = rect(360, 120, 300, 200);
    state.windows.push(window);
    refresh_scene(&mut state);
    state
}

fn transform_of(state: &DesktopState, window: u64) -> Option<WindowVisualTransform> {
    state
        .appearance
        .gpu_scene
        .windows
        .iter()
        .find(|transform| transform.window == window)
        .cloned()
}

fn bend_of(state: &DesktopState, window: u64) -> Option<Deformation> {
    transform_of(state, window)?.deform
}

fn every_bend(state: &DesktopState) -> Vec<Deformation> {
    let scene = &state.appearance.gpu_scene;
    scene
        .windows
        .iter()
        .filter_map(|transform| transform.deform.clone())
        .chain(
            scene
                .scene_presentations
                .iter()
                .chain(&scene.capture_presentations)
                .filter_map(|run| run.deform.clone()),
        )
        .collect()
}

#[test]
fn original_and_reduced_motion_bend_nothing() {
    for (theme, reduced) in [
        ("original", false),
        ("paper", true),
        ("sci-fi", true),
        ("conversation-pit", true),
    ] {
        let _theme = choosing(theme, reduced);
        let state = arriving(desktop());
        assert!(every_bend(&state).is_empty(), "{theme}");
        let mut state = desktop();
        minimize_window(&mut state, 1);
        refresh_scene(&mut state);
        assert!(every_bend(&state).is_empty(), "{theme}");
        let state = dragged(desktop(), [80, 30]);
        assert!(every_bend(&state).is_empty(), "{theme} wobbles nothing");
        let state = switched(theme_desks(), 1);
        assert!(every_bend(&state).is_empty(), "{theme} turns no desktop");
        assert!(
            state.appearance.gpu_scene.windows.is_empty(),
            "{theme} switches desktops at once"
        );
    }
}

fn dragged(mut state: DesktopState, by: [i32; 2]) -> DesktopState {
    begin_window_drag(&mut state, 1, 272, None, None);
    refresh_scene(&mut state);
    for _ in 0..4 {
        let window = state
            .windows
            .iter_mut()
            .find(|window| window.id == 1)
            .expect("the window");
        window.rectangle.x += by[0] / 4;
        window.rectangle.y += by[1] / 4;
        refresh_scene(&mut state);
    }
    state
}

fn theme_desks() -> DesktopState {
    let mut state = desktop();
    move_window_to_desktop(&mut state, 2, 1);
    refresh_scene(&mut state);
    woken(state, 1_000_000)
}

fn switched(state: DesktopState, desktop: usize) -> DesktopState {
    let mut state = state;
    switch_virtual_desktop(&mut state, desktop);
    refresh_scene(&mut state);
    state
}

/// Sample between the track and lattice keys too. Even next to the edge
/// where a face vanishes, columns of a window must never change order.
fn check_cube_faces(state: &DesktopState, leaving: u64, arriving: u64) {
    for (id, start, end) in [(leaving, 1000, 0), (arriving, 0, 1000)] {
        let window = transform_of(state, id).expect("the window turns");
        let track = window.track.as_ref().expect("the switch runs");
        let duration = track.duration_micros();
        for time in [0, duration / 8] {
            assert_eq!(track.at(time).opacity, start);
            assert_eq!(track.at(duration - time).opacity, end);
        }
        assert_eq!(track.at(duration / 2).opacity, 1000);
        let bend = window.deform.as_ref().expect("the face is projected");
        let [left, top, width, _] = bend.frame.map(f64::from);
        for time in (0..duration).step_by(1_000) {
            let pose = bend.at(time);
            let projected = |i: i32| {
                let x = left + width * f64::from(i) / 32.0;
                x + pose.displacement([x, top]).0[0]
            };
            for i in 0..32 {
                assert!(
                    projected(i) <= projected(i + 1) + 1.0,
                    "window {id} folds back at {time} microseconds"
                );
            }
        }
    }
}

/// Conversation Pit cube switch keeps both leaving and arriving windows drawn and perspective-bent
/// during the turn, leaving only the new desktop's window afterward.
#[test]
fn a_cube_turns_one_desktop_s_windows_away_and_the_next_s_in() {
    let _theme = choosing("conversation-pit", false);
    let state = switched(theme_desks(), 1);
    let window = |state: &DesktopState, id: u64| {
        state
            .windows
            .iter()
            .find(|window| window.id == id)
            .cloned()
            .expect("a window")
    };
    assert!(
        window(&state, 1).presentation.shown,
        "the leaving window is drawn on its way"
    );
    assert!(window(&state, 2).presentation.shown);
    let leaving = bend_of(&state, 1).expect("turned away");
    let arriving = bend_of(&state, 2).expect("turned in");
    assert!(leaving.frames.len() > 2 && arriving.frames.len() > 2);
    assert!(
        arriving.frames[0]
            .offsets
            .iter()
            .any(|offset| offset[0].abs() > 100 * SCENE_UNITS_PER_PIXEL),
        "the next desktop's window starts turned away"
    );
    assert!(!state.appearance.gpu_scene.accepts_window_input(1));
    assert!(!state.appearance.gpu_scene.accepts_window_input(2));
    check_cube_faces(&state, 1, 2);
    let switch = named("conversation-pit")
        .expect("ships")
        .motion
        .desktop_switch
        .expect("it turns desktops");
    let state = woken(state, switch.transition().duration_micros());
    assert!(!window(&state, 1).presentation.shown, "it is gone");
    assert!(window(&state, 2).presentation.shown);
    assert!(state.appearance.gpu_scene.windows.is_empty());
    assert_eq!(state.wake_after_micros, None);
    let state = switched(state, 0);
    check_cube_faces(&state, 2, 1);
    let state = woken(state, switch.transition().duration_micros());
    assert!(window(&state, 1).presentation.shown);
    assert!(!window(&state, 2).presentation.shown);
}

/// The broker shares one ID-keyed start-time table for presentation tracks and particle emitters; a
/// colliding ID made a desktop switch inherit an emitter's timestamp and skip the cube turn.
#[test]
fn a_switch_while_particles_fly_shares_no_identity_with_them() {
    let _theme = choosing_whole("conversation-pit", false, true);
    let state = arriving(theme_desks());
    let flying = state
        .appearance
        .gpu_scene
        .particles
        .iter()
        .map(|emitter| emitter.id)
        .collect::<BTreeSet<_>>();
    assert!(
        !flying.is_empty(),
        "the window's opening sends particles flying"
    );
    let state = switched(state, 1);
    let scene = &state.appearance.gpu_scene;
    let tracks = scene
        .windows
        .iter()
        .filter_map(|transform| transform.track.as_ref())
        .chain(
            scene
                .scene_presentations
                .iter()
                .filter_map(|run| run.track.as_ref()),
        )
        .map(|track| track.id)
        .collect::<BTreeSet<_>>();
    assert!(
        bend_of(&state, 1).is_some() && bend_of(&state, 2).is_some(),
        "the desktops turn"
    );
    let emitters = scene
        .particles
        .iter()
        .map(|emitter| emitter.id)
        .chain(flying)
        .collect::<BTreeSet<_>>();
    assert!(
        tracks.is_disjoint(&emitters),
        "tracks {tracks:?} and emitters {emitters:?} share an identity"
    );
}

#[test]
fn paper_slides_desktops_and_sci_fi_warps_them() {
    {
        let _theme = choosing("paper", false);
        let state = switched(theme_desks(), 1);
        let leaving = transform_of(&state, 1).expect("sliding away");
        let track = leaving.track.expect("on a track");
        assert!(
            track.samples.last().expect("samples").translation[0] < 0,
            "toward a later desktop it slides off to the left"
        );
        assert!(leaving.deform.is_none());
    }
    {
        let _theme = choosing("sci-fi", false);
        let state = switched(theme_desks(), 1);
        let leaving = transform_of(&state, 1).expect("warping away");
        assert!(leaving.deform.is_some(), "stretched into the distance");
        assert_eq!(
            leaving
                .track
                .expect("on a track")
                .samples
                .last()
                .expect("samples")
                .opacity,
            0,
            "and gone"
        );
    }
}

/// Paper's close effect (burn with overflow flames and front-riding ash and smoke) must all run on
/// the window's single track, the sheet flat, and pass broker validation.
#[test]
fn paper_burns_a_closing_window_flat_and_scatters_its_ash_on_one_track() {
    let _theme = choosing_whole("paper", false, true);
    let (state, _, _) = press_key(desktop(), alt(), CLOSE_WINDOW_EVDEV_CODE);
    let state = woken(state, 20_000);
    let transform = transform_of(&state, 1).expect("closing");
    let track = transform.track.clone().expect("on the window's own track");
    let effect = transform.effect.expect("it burns");
    assert_eq!(transform.deform, None, "the sheet lies flat as it burns");
    // Its title bar goes along the same track; the flames past the frame
    // are declared once on the window's WGSL burn material.
    let chrome = state
        .appearance
        .gpu_scene
        .scene_presentations
        .iter()
        .find(|run| run.track.as_ref().is_some_and(|run| run.id == track.id));
    let material = effect
        .material
        .as_ref()
        .expect("its flames stand on its WGSL material");
    assert!(
        material
            .margin
            .is_some_and(|margins| margins[1] > 100 * SCENE_UNITS_PER_PIXEL),
        "its flames stand past its frame"
    );
    assert!(
        chrome.is_none_or(|chrome| chrome.effect.is_none()),
        "its title bar carries no duplicate burn effect"
    );
    let riding = state
        .appearance
        .gpu_scene
        .particles
        .iter()
        .filter_map(|emitter| emitter.carrier.as_ref())
        .collect::<Vec<_>>();
    assert!(!riding.is_empty(), "particles ride the burn");
    for carrier in riding {
        // Opened out round the close button as far as the ring has come.
        let scales = carrier
            .track
            .samples
            .iter()
            .map(|sample| sample.scale[0])
            .collect::<Vec<_>>();
        assert!(scales.is_sorted(), "the ring only grows: {scales:?}");
        assert!(
            scales[0] <= 1 && *scales.last().expect("samples") >= 900,
            "from where it was lit to the far corner: {scales:?}"
        );
        assert!(
            carrier.pivot[0] > transform.pivot[0] && carrier.pivot[1] < transform.pivot[1],
            "round the top right: {:?}",
            carrier.pivot
        );
        assert_eq!(carrier.track.step_micros, track.step_micros);
        assert_eq!(
            carrier.track.samples.len(),
            track.samples.len(),
            "sampled along the window's own way"
        );
    }
}

/// Three misaligned screens (wide top, large finely scaled bottom-right, third beside it) with
/// three SSD-framed windows on desktop 1 (one maximized on the large screen) and one maximized
/// there on desktop 2.
fn misaligned_desks() -> DesktopState {
    let mut state = click_focus_state();
    state.outputs = vec![
        rect(0, 0, 1966, 823),
        rect(4, 823, 1920, 1080),
        rect(1924, 823, 1920, 1080),
    ];
    rehome_displays(&mut state);
    let large = &mut state.displays[1];
    for mode in std::iter::once(&mut large.mode).chain(&mut large.modes) {
        mode.width = 3840;
        mode.height = 2160;
    }
    large.scale_percent = 200;
    state.pointer = pt(1000.0, 400.0);
    let template = state.windows[0].clone();
    let maximized = rect(4, 857, 1920, 1046);
    let small = |x| Rect {
        x,
        y: 1000,
        width: 900,
        height: 600,
    };
    state.windows = [maximized, small(1000), small(2200), maximized]
        .into_iter()
        .zip(1..)
        .map(|(rectangle, id)| DesktopWindow {
            id,
            rectangle,
            decoration: WindowDecoration::Server,
            title: format!("Window {id}"),
            ..template.clone()
        })
        .collect();
    let mut state = migrate_state(state);
    refresh_scene(&mut state);
    let mut state = woken(state, 1_000_000);
    move_window_to_desktop(&mut state, 4, 1);
    refresh_scene(&mut state);
    woken(state, 1_000_000)
}

/// When texture limits force turning chrome to move as solids across misaligned screens, parts
/// carried past a screen edge or seam must be cut so no solid falls outside an output and fails
/// broker validation.
#[test]
fn a_cube_turning_across_misaligned_screens_keeps_moved_chrome_on_them() {
    let _theme = choosing("conversation-pit", false);
    let mut state = switched(misaligned_desks(), 1);
    assert!(
        bend_of(&state, 1).is_some() && bend_of(&state, 4).is_some(),
        "both desktops' windows turn"
    );
    assert!(
        state.appearance.gpu_scene.scene_presentations.len() < 4,
        "the chrome of some of the four is moved as solids"
    );
    let duration = named("conversation-pit")
        .expect("ships")
        .motion
        .desktop_switch
        .expect("it turns desktops")
        .transition()
        .duration_micros();
    // A frame of a sixty-hertz display at a time, each answer checked.
    let mut elapsed = 0;
    while elapsed < duration {
        state = woken(state, 16_667);
        elapsed += 16_667;
    }
    assert!(
        state.appearance.gpu_scene.windows.is_empty(),
        "the turn has run"
    );
}

#[test]
fn vitrail_triptych_desktop_switch_swings_and_settles_flat() {
    let _theme = choosing("vitrail", false);
    let state = switched(theme_desks(), 1);
    let window = |state: &DesktopState, id: u64| {
        state
            .windows
            .iter()
            .find(|window| window.id == id)
            .cloned()
            .expect("a window")
    };
    let leaving = bend_of(&state, 1).expect("leaving window swings on its triptych hinge");
    let arriving = bend_of(&state, 2).expect("arriving window glides forward from the nave");
    assert_eq!(leaving.lattice, [9, 3]);
    assert_eq!(arriving.lattice, [9, 3]);
    assert!(leaving.frames.len() > 2 && arriving.frames.len() > 2);
    assert!(
        arriving.frames[0]
            .offsets
            .iter()
            .any(|offset| offset[0].abs() > 20 * SCENE_UNITS_PER_PIXEL),
        "the incoming desktop starts swung into perspective"
    );
    assert!(
        leaving
            .frames
            .last()
            .expect("last sample")
            .offsets
            .iter()
            .any(|offset| offset[0].abs() > 20 * SCENE_UNITS_PER_PIXEL),
        "the leaving desktop swings open as an altarpiece door"
    );
    assert!(!state.appearance.gpu_scene.accepts_window_input(1));
    assert!(!state.appearance.gpu_scene.accepts_window_input(2));
    let switch = named("vitrail")
        .expect("ships")
        .motion
        .desktop_switch
        .expect("vitrail switches desktops");
    let state = woken(state, switch.transition().duration_micros());
    assert!(!window(&state, 1).presentation.shown);
    assert!(window(&state, 2).presentation.shown);
    assert!(state.appearance.gpu_scene.windows.is_empty());
    assert_eq!(state.wake_after_micros, None);
}
