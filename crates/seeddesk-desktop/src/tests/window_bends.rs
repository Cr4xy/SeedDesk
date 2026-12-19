//! Tests for desktop/window_bend.rs: theme window/chrome deformers, drag wobble, and desktop-switch
//! transitions driven on the manual clock.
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

/// A window opening under Conversation Pit lands like jelly: its bend rides
/// the window's own track, changes on its way, ends flat, takes no input,
/// and the title bar drawn for it is bent alike on the same track.
#[test]
fn an_opening_window_is_bent_on_its_own_track_with_its_chrome() {
    let _theme = choosing("conversation-pit", false);
    let opening = named("conversation-pit")
        .expect("Conversation Pit ships")
        .motion
        .window_open
        .expect("it opens windows with a transition");
    assert!(opening.deform.is_some(), "it bends them");
    let mut state = framed_state();
    refresh_scene(&mut state);
    let mut window = state.windows[0].clone();
    window.id = 7;
    window.rectangle = rect(1000, 600, 500, 300);
    let state = arrive(state, window);
    let transform = transform_of(&state, 7).expect("the new window opens");
    let track = transform.track.clone().expect("on a track");
    let deform = transform.deform.clone().expect("bent on its way");
    assert!(deform.frames.len() > 2, "the bend changes on its way");
    assert!(deform.duration_micros() <= track.duration_micros() + u64::from(deform.step_micros));
    assert!(!deform.keeps_input);
    assert!(!state.appearance.gpu_scene.accepts_window_input(7));
    let last = deform.frames.last().expect("lattices");
    assert!(
        last.offsets.iter().all(|offset| *offset == [0, 0]),
        "it ends standing flat"
    );
    assert!(
        deform.frames[0]
            .offsets
            .iter()
            .any(|offset| *offset != [0, 0]),
        "it starts bent"
    );
    let chrome = state
        .appearance
        .gpu_scene
        .scene_presentations
        .iter()
        .find(|run| run.track.as_ref().is_some_and(|run| run.id == track.id))
        .expect("its title bar goes along the window's own track");
    assert_eq!(chrome.deform.as_ref(), Some(&deform), "bent alike");
    let state = woken(state, opening.transition().duration_micros());
    assert_eq!(transform_of(&state, 7), None);
    assert!(every_bend(&state).is_empty());
    assert_eq!(state.wake_after_micros, None);
}

#[test]
fn every_playful_theme_bends_its_windows_on_their_way() {
    for theme in ["paper", "sci-fi", "conversation-pit"] {
        let _theme = choosing(theme, false);
        let state = arriving(desktop());
        assert!(
            bend_of(&state, 7).is_some(),
            "{theme} bends an opening window"
        );
        let (state, _, _) = press_key(desktop(), alt(), CLOSE_WINDOW_EVDEV_CODE);
        assert!(
            bend_of(&state, 1).is_some(),
            "{theme} bends a closing window"
        );
        let mut state = desktop();
        minimize_window(&mut state, 1);
        refresh_scene(&mut state);
        let minimising = bend_of(&state, 1).expect("{theme} bends a minimising window");
        let state = woken(state, seeddesk_ui::appearance::motion::frame_micros() * 4);
        assert!(
            bend_of(&state, 1).is_some(),
            "{theme} still bends it on its way"
        );
        assert!(minimising.frames.len() > 1);
    }
}

/// Paper crumples a window it closes into a creased ball while it burns:
/// facets light and dark, the window drawn in toward its middle.
#[test]
fn paper_crumples_a_window_it_closes() {
    let _theme = choosing("paper", false);
    let (state, _, _) = press_key(desktop(), alt(), CLOSE_WINDOW_EVDEV_CODE);
    let crumpling = bend_of(&state, 1).expect("crumpled on its way");
    let last = crumpling.frames.last().expect("lattices");
    assert!(last.shade.iter().any(|shade| *shade > 100));
    assert!(last.shade.iter().any(|shade| *shade < -100));
    let corner = last.offsets[0];
    assert!(corner[0] > 0 && corner[1] > 0, "its corner is drawn in");
    let transform = transform_of(&state, 1).expect("closing");
    assert!(transform.effect.is_some(), "and still burns");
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

/// Dragged under Conversation Pit, a window wobbles: the parts away from
/// where it is held lag behind on springs, it goes on taking input while it
/// does, and once let go it settles and asks for nothing more.
#[test]
fn a_dragged_window_wobbles_keeps_its_input_and_settles() {
    {
        let _theme = choosing("kintsugi", false);
        let moving = dragged(desktop(), [120, 40]);
        let bend = bend_of(&moving, 1).expect("Kintsugi bends a held window");
        assert_eq!(bend.frames.len(), 4);
        assert!(every_bend(&moving).iter().all(|b| b.frames.len() <= 4));
        let pause = woken(moving, bend.duration_micros());
        let tail = bend_of(&pause, 1).expect("a pause still springs back");
        assert!(tail.frames.len() > bend.frames.len());
        assert!(pause.appearance.gpu_scene.accepts_window_input(1));
        let settled = woken(pause, 2_000_000);
        assert!(bend_of(&settled, 1).is_none());
    }
    let _theme = choosing("conversation-pit", false);
    let state = dragged(desktop(), [120, 40]);
    let transform = transform_of(&state, 1).expect("a wobbling window is presented");
    let deform = transform.deform.clone().expect("bent");
    assert!(
        deform.keeps_input,
        "a wobble never takes the window's input"
    );
    assert!(state.appearance.gpu_scene.accepts_window_input(1));
    assert!(transform.takes_input());
    assert!(deform.frames.len() > 1, "it settles along its track");
    let lagging = deform.frames[0]
        .offsets
        .iter()
        .map(|offset| offset[0].abs())
        .max()
        .expect("points");
    assert!(lagging > 0, "its far side lags behind");
    let last = deform.frames.last().expect("lattices");
    let settled = last
        .offsets
        .iter()
        .map(|offset| offset[0].abs())
        .max()
        .expect("points");
    assert!(settled < lagging, "it springs back");
    assert!(
        state.wake_after_micros.is_some(),
        "it asks to be looked at again once its wobble has run"
    );
    let validated = woken(state.clone(), 1_000);
    let again = transform_of(&validated, 1).expect("still wobbling");
    assert_eq!(
        again.track.as_ref().map(|track| track.id),
        transform.track.as_ref().map(|track| track.id),
        "an answer that moves nothing goes on along the same track"
    );
    let mut state = validated;
    update_generation_state(&mut state, |generation| generation.drag = None);
    refresh_scene(&mut state);
    let state = woken(state, 1_000_000);
    let state = woken(state, 1_000_000);
    assert_eq!(transform_of(&state, 1), None, "settled, it stands");
    assert_eq!(state.wake_after_micros, None);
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

/// Paper's close effect (burn with overflow flames, crumple, and front-riding embers/ash/smoke)
/// must all run on the window's single track and pass broker validation.
#[test]
fn paper_burns_crumples_and_scatters_a_closing_window_on_one_track() {
    let _theme = choosing_whole("paper", false, true);
    let (state, _, _) = press_key(desktop(), alt(), CLOSE_WINDOW_EVDEV_CODE);
    let state = woken(state, 20_000);
    let transform = transform_of(&state, 1).expect("closing");
    let track = transform.track.clone().expect("on the window's own track");
    let effect = transform.effect.expect("it burns");
    let deform = transform.deform.clone().expect("it crumples");
    assert!(deform.duration_micros() <= track.duration_micros() + u64::from(deform.step_micros));
    // Its title bar goes along the same track, bent alike; the flames past
    // the frame stand on exactly one of the two, in front of both.
    let chrome = state
        .appearance
        .gpu_scene
        .scene_presentations
        .iter()
        .find(|run| run.track.as_ref().is_some_and(|run| run.id == track.id));
    if let Some(chrome) = chrome {
        assert_eq!(
            chrome.deform.as_ref(),
            Some(&deform),
            "its title bar is bent alike"
        );
    }
    let overlays = std::iter::once(&effect)
        .chain(chrome.and_then(|chrome| chrome.effect.as_ref()))
        .filter(|effect| effect.overlay.is_some())
        .count();
    assert_eq!(overlays, 1, "its flames stand past its frame, drawn once");
    let riding = state
        .appearance
        .gpu_scene
        .particles
        .iter()
        .filter_map(|emitter| emitter.carrier.as_ref())
        .collect::<Vec<_>>();
    assert!(!riding.is_empty(), "particles ride the burn");
    for carrier in riding {
        assert_eq!(carrier.pivot, transform.pivot, "carried as the window is");
        assert_eq!(carrier.track.step_micros, track.step_micros);
        assert_eq!(
            carrier.track.samples.len(),
            track.samples.len(),
            "sampled along the window's own way"
        );
    }
}

/// The desktop once the program of `window` has drawn it at the size it now
/// stands at, as the broker reports while the window moves apart.
fn caught_up(state: DesktopState, window: u64) -> DesktopState {
    let standing = state
        .windows
        .iter()
        .find(|candidate| candidate.id == window)
        .cloned()
        .expect("the window stands");
    let client = standing.presentation.frame.inset(standing.rectangle);
    let before = state.clone();
    let (state, _) = expect_updated(answered_event(
        state,
        DesktopEvent::WindowRedrawn {
            window,
            width: client.width,
            height: client.height,
        },
    ));
    validate_migration(&before, &state).expect("the broker adopts what a redraw changes");
    state
}

/// During a Sci-Fi maximize morph, the window stays bent in place even past the theme hold until
/// its program draws the new size, then bends along a new track and ends flat.
#[test]
fn a_bent_morph_waits_for_its_program_and_bends_along_the_track_it_then_travels() {
    let _theme = choosing("sci-fi", false);
    let maximise = named("sci-fi")
        .expect("Sci-Fi ships")
        .motion
        .window_maximise
        .expect("Sci-Fi moves a window growing to fill its screen");
    assert!(maximise.deform.is_some(), "it bends the window on its way");
    let mut state = desktop();
    maximize_window(&mut state, 1);
    refresh_scene(&mut state);
    let held = transform_of(&state, 1).expect("on its way");
    assert!(held.deform.is_some(), "bent from the start");
    let held_track = held.track.expect("on a track");
    let state = woken(
        state,
        maximise.hold_micros() + maximise.duration_micros() / 2,
    );
    let waiting = transform_of(&state, 1).expect("still on its way, waiting");
    assert!(waiting.deform.is_some(), "still bent while it waits");
    let state = caught_up(state, 1);
    let travelling = transform_of(&state, 1).expect("on its way to its new place");
    let track = travelling.track.expect("on a track of its own");
    assert_ne!(track.id, held_track.id, "a new track, for the travel");
    let deform = travelling.deform.expect("bent as it travels");
    assert!(
        deform.duration_micros() <= track.duration_micros() + u64::from(deform.step_micros),
        "its bend rides the new track"
    );
    let state = woken(state, maximise.hold_micros() + maximise.duration_micros());
    assert_eq!(transform_of(&state, 1), None, "it stands in its new place");
    assert!(every_bend(&state).is_empty(), "flat");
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
