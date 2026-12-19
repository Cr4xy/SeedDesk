//! Tests for desktop/window_physics.rs (swinging and throwing). Drag motions carry no timestamps,
//! so physics reads the pointer clock, which these tests advance manually alongside wake-ups.
use super::*;
use crate::desktop::window_physics::flying_windows;
use std::time::{Duration, Instant};

thread_local! {
    static CLOCK: Cell<Option<Instant>> = const { Cell::new(None) };
}

fn tick(micros: u64) {
    let now = CLOCK.with(|clock| {
        let now = clock.get().unwrap_or_else(seeddesk_core::clock::behaviour)
            + Duration::from_micros(micros);
        clock.set(Some(now));
        now
    });
    fix_pointer_clock(now);
}
use seeddesk_core::desktop_protocol::{Deformation, WindowVisualTransform};
use seeddesk_ui::appearance::WindowFun;

fn choosing(
    fun: WindowFun,
    adjust: impl FnOnce(&mut seeddesk_ui::appearance::Snapshot),
) -> AppearanceGuard {
    AppearanceGuard::theme("original", |snapshot| {
        snapshot.preferences.window_fun = fun;
        adjust(snapshot);
    })
}

fn swinging() -> WindowFun {
    WindowFun {
        swing: true,
        ..WindowFun::STANDARD
    }
}

fn woken(state: DesktopState, elapsed_micros: u64) -> DesktopState {
    tick(elapsed_micros);
    validated_wake(state, elapsed_micros)
}

fn desktop() -> DesktopState {
    tick(0);
    let mut state = click_focus_state();
    state.pointer = Point { x: 40.0, y: 20.0 };
    refresh_scene(&mut state);
    woken(state, 1_000_000)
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

fn rectangle_of(state: &DesktopState, window: u64) -> Rect {
    state
        .windows
        .iter()
        .find(|candidate| candidate.id == window)
        .expect("the window")
        .rectangle
}

/// Drags window 1 by steps * by logical pixels one display frame apart without intermediate
/// wake-ups, matching how drag motions compose.
fn dragged(mut state: DesktopState, by: [i32; 2], steps: usize) -> DesktopState {
    begin_window_drag(&mut state, 1, 272, None, None);
    refresh_scene(&mut state);
    for _ in 0..steps {
        let window = state
            .windows
            .iter_mut()
            .find(|window| window.id == 1)
            .expect("the window");
        window.rectangle.x += by[0];
        window.rectangle.y += by[1];
        state.pointer.x += f64::from(by[0]);
        state.pointer.y += f64::from(by[1]);
        tick(16_000);
        refresh_scene(&mut state);
    }
    state
}

fn carried(deform: &Deformation, at: Point) -> [f64; 2] {
    let unit = f64::from(SCENE_UNITS_PER_PIXEL);
    let (moved, _) = deform.displacement([at.x * unit, at.y * unit]);
    [at.x + moved[0] / unit, at.y + moved[1] / unit]
}

#[test]
fn a_dragged_window_turns_about_its_grab_point_keeps_its_input_and_settles_upright() {
    let _choice = choosing(swinging(), |_| {});
    let before = rectangle_of(&desktop(), 1);
    let state = dragged(desktop(), [40, 0], 6);
    assert_eq!(
        rectangle_of(&state, 1),
        Rect {
            x: before.x + 240,
            ..before
        },
        "the window really stands where it was carried"
    );
    let transform = transform_of(&state, 1).expect("a swinging window is presented");
    let deform = transform.deform.clone().expect("turned");
    assert_eq!(deform.lattice, [2, 2]);
    assert!(!deform.smooth, "a turn bends nothing");
    assert!(deform.keeps_input, "a swing never takes the window's input");
    assert!(transform.takes_input());
    assert!(state.appearance.gpu_scene.accepts_window_input(1));
    assert_eq!(transform.translation, [0, 0]);

    let grab = state.pointer;
    let held = carried(&deform, grab);
    assert!(
        (held[0] - grab.x).abs() < 1.0 && (held[1] - grab.y).abs() < 1.0,
        "the point it is held by stays under the pointer: {held:?} for {grab:?}"
    );
    let rectangle = rectangle_of(&state, 1);
    let far = Point {
        x: f64::from(rectangle.right()),
        y: f64::from(rectangle.bottom()),
    };
    let trailing = carried(&deform, far);
    assert!(
        trailing[0] < far.x - 10.0,
        "carried to the right, its far corner trails to the left: {trailing:?} for {far:?}"
    );
    assert!(deform.frames.len() > 1, "it swings on along its track");
    assert!(
        state.wake_after_micros.is_some(),
        "it asks to be looked at again once its swing has run"
    );

    let mut state = state;
    update_generation_state(&mut state, |generation| generation.drag = None);
    refresh_scene(&mut state);
    let mut last = deform;
    let mut tracks = 0;
    while let Some(wake) = state.wake_after_micros {
        assert!(tracks < 20, "a swing comes to rest");
        tracks += 1;
        state = woken(state, wake);
        if let Some(deform) = transform_of(&state, 1).and_then(|transform| transform.deform) {
            last = deform;
        }
    }
    assert!(
        last.frames
            .last()
            .expect("lattices")
            .offsets
            .iter()
            .all(|offset| *offset == [0, 0]),
        "its last track ends upright"
    );
    assert_eq!(transform_of(&state, 1), None, "settled, it hangs upright");
    assert_eq!(state.wake_after_micros, None, "and asks for nothing more");
    assert_eq!(
        rectangle_of(&state, 1),
        rectangle,
        "it stays where it was let go"
    );
}

#[test]
fn a_swing_goes_on_along_its_track_until_the_window_moves_again() {
    let _choice = choosing(swinging(), |_| {});
    let state = dragged(desktop(), [40, 0], 4);
    let track = transform_of(&state, 1)
        .and_then(|transform| transform.track)
        .expect("a track");
    let state = woken(state, 1_000);
    let again = transform_of(&state, 1)
        .and_then(|transform| transform.track)
        .expect("still swinging");
    assert_eq!(again.id, track.id);
    let state = dragged(state, [40, 0], 1);
    let moved = transform_of(&state, 1)
        .and_then(|transform| transform.track)
        .expect("still swinging");
    assert_ne!(moved.id, track.id, "a move hands the swing on afresh");
}

type Adjust = fn(&mut seeddesk_ui::appearance::Snapshot);

#[test]
fn a_window_hangs_still_by_default_and_wherever_decoration_is_kept_still() {
    let cases: [(&str, WindowFun, Adjust); 4] = [
        ("by default", WindowFun::STANDARD, |_| {}),
        ("under Reduce motion", swinging(), |snapshot| {
            snapshot.preferences.reduced_motion = true;
        }),
        ("with Screen effects off", swinging(), |snapshot| {
            snapshot.preferences.screen_effects = false;
        }),
        ("under high contrast", swinging(), |snapshot| {
            snapshot.preferences.high_contrast = true;
        }),
    ];
    for (case, fun, adjust) in cases {
        let _choice = choosing(fun, adjust);
        let state = dragged(desktop(), [40, 0], 6);
        assert_eq!(transform_of(&state, 1), None, "a window hangs still {case}");
    }
}

#[test]
fn a_swinging_window_does_not_also_wobble() {
    let _choice = AppearanceGuard::shipped_theme("conversation-pit", false, false);
    let mut snapshot = seeddesk_ui::appearance::current();
    snapshot.preferences.window_fun = swinging();
    seeddesk_ui::appearance::adopt(snapshot);
    let state = dragged(desktop(), [40, 0], 6);
    let deform = transform_of(&state, 1)
        .and_then(|transform| transform.deform)
        .expect("presented");
    assert_eq!(deform.lattice, [2, 2], "turned, not wobbled");
}

fn throwing() -> WindowFun {
    WindowFun {
        throw: true,
        ..WindowFun::STANDARD
    }
}

fn flung(state: DesktopState, by: [f64; 2], steps: usize, pause_micros: u64) -> DesktopState {
    let at = state.pointer;
    let state = send_event(
        state,
        pointer_button_on(
            PRIMARY_POINTER_BUTTON,
            at,
            DesktopPointerButtonState::Pressed,
            Some(1),
        ),
    )
    .0;
    let mut state = send_event(state, window_move_request(1)).0;
    assert!(
        drag_state(&state).is_some(),
        "the press took hold of the window"
    );
    for _ in 0..steps {
        tick(16_000);
        let to = pt(state.pointer.x + by[0], state.pointer.y + by[1]);
        state = send_event(state, pointer_motion(to.x, to.y)).0;
    }
    tick(pause_micros);
    let at = state.pointer;
    let state = send_event(
        state,
        pointer_button_on(
            PRIMARY_POINTER_BUTTON,
            at,
            DesktopPointerButtonState::Released,
            Some(1),
        ),
    )
    .0;
    assert!(drag_state(&state).is_none(), "letting go ends the drag");
    state
}

/// Logically a thrown window jumps to its resting rectangle immediately while the broker animates
/// it along the flight track (bouncing off screen edges) and suppresses input until it lands.
#[test]
fn a_window_let_go_fast_flies_on_bounces_off_the_edge_and_rests_where_it_lands() {
    let _choice = choosing(throwing(), |_| {});
    let start = rectangle_of(&desktop(), 1);
    let state = flung(desktop(), [30.0, 0.0], 5, 4_000);
    let let_go = Rect {
        x: start.x + 150,
        ..start
    };
    assert_eq!(flying_windows(), [1]);
    let landed = rectangle_of(&state, 1);
    assert_eq!(
        landed.y, let_go.y,
        "thrown sideways, it stays at its height"
    );
    assert!(
        landed.x > let_go.x + 50,
        "it flew on to the right: {landed:?} from {let_go:?}"
    );
    let output = state.outputs[0];
    assert!(landed.right() <= output.right(), "it rests on the screen");

    let transform = transform_of(&state, 1).expect("the flight is presented");
    let track = transform.track.clone().expect("on a track");
    let unit = SCENE_UNITS_PER_PIXEL;
    assert_eq!(
        track.samples[0].translation,
        [(let_go.x - landed.x) * unit, 0],
        "it starts where it was let go of"
    );
    assert_eq!(
        track.samples.last().expect("samples").translation,
        [0, 0],
        "and ends where it really stands"
    );
    let furthest = track
        .samples
        .iter()
        .map(|sample| landed.right() + sample.translation[0] / unit)
        .max()
        .expect("samples");
    assert!(
        furthest > landed.right() && furthest <= output.right(),
        "on its way it went further right, as far as the edge and no further, and came back: \
         {furthest} against {}",
        output.right()
    );
    assert!(
        transform.catch.is_some(),
        "a press on it reaches the desktop"
    );
    assert!(!transform.takes_input());
    assert!(!state.appearance.gpu_scene.accepts_window_input(1));

    let wake = state
        .wake_after_micros
        .expect("it asks to be woken when it lands");
    let state = woken(state, wake);
    assert_eq!(transform_of(&state, 1), None, "landed, it stands still");
    assert!(flying_windows().is_empty());
    assert_eq!(rectangle_of(&state, 1), landed);
    assert!(state.appearance.gpu_scene.accepts_window_input(1));
}

#[test]
fn a_press_on_a_flying_window_catches_it_where_it_is_drawn() {
    let _choice = choosing(throwing(), |_| {});
    let state = flung(desktop(), [30.0, 0.0], 5, 4_000);
    let landed = rectangle_of(&state, 1);
    let track = transform_of(&state, 1)
        .and_then(|transform| transform.track)
        .expect("in flight");
    tick(100_000);
    let drawn_at = track.at(100_000).translation[0] / SCENE_UNITS_PER_PIXEL;
    let drawn = Rect {
        x: landed.x + drawn_at,
        ..landed
    };
    assert_ne!(drawn, landed, "still on its way");
    let inside = pt(
        f64::from(drawn.x) + 20.0,
        f64::from(drawn.y + drawn.height / 2),
    );
    let (state, _) = send_event(state, pointer_down_event(PRIMARY_POINTER_BUTTON, inside));
    assert!(flying_windows().is_empty(), "caught");
    let caught = rectangle_of(&state, 1);
    assert!(
        (caught.x - drawn.x).abs() <= 2 && caught.y == drawn.y,
        "it stops where it was drawn: {caught:?} against {drawn:?}"
    );
    assert!(
        transform_of(&state, 1).is_none_or(|transform| transform.track.is_none()),
        "and stands there"
    );
}

#[test]
fn a_slow_or_stopped_release_leaves_the_window_where_it_was_let_go() {
    let _choice = choosing(throwing(), |_| {});
    let start = rectangle_of(&desktop(), 1);
    let slow = flung(desktop(), [5.0, 0.0], 5, 4_000);
    assert!(flying_windows().is_empty());
    assert_eq!(rectangle_of(&slow, 1).x, start.x + 25);
    assert_eq!(transform_of(&slow, 1), None);
    let stopped = flung(desktop(), [30.0, 0.0], 5, 120_000);
    assert!(flying_windows().is_empty());
    assert_eq!(rectangle_of(&stopped, 1).x, start.x + 150);
    assert_eq!(transform_of(&stopped, 1), None);
}

#[test]
fn snapping_to_an_edge_keeps_its_drop_however_fast_the_drag() {
    let _choice = choosing(throwing(), |_| {});
    let mut state = desktop();
    state.windows.retain(|window| window.id == 1);
    if let Some(window) = state.windows.iter_mut().find(|window| window.id == 1) {
        window.rectangle.x = 300;
    }
    state.pointer = pt(340.0, 20.0);
    refresh_scene(&mut state);
    let state = flung(state, [-68.0, 0.0], 5, 4_000);
    assert!(flying_windows().is_empty(), "no throw");
    assert_eq!(transform_of(&state, 1), None);
    assert_eq!(
        rectangle_of(&state, 1).x,
        state.outputs[0].x,
        "snapped to the left half"
    );
}

#[test]
fn a_window_is_never_thrown_by_default_or_under_reduce_motion() {
    let cases: [(&str, WindowFun, Adjust); 2] = [
        ("by default", WindowFun::STANDARD, |_| {}),
        ("under Reduce motion", throwing(), |snapshot| {
            snapshot.preferences.reduced_motion = true;
        }),
    ];
    for (case, fun, adjust) in cases {
        let _choice = choosing(fun, adjust);
        let start = rectangle_of(&desktop(), 1);
        let state = flung(desktop(), [30.0, 0.0], 5, 4_000);
        assert!(flying_windows().is_empty(), "no throw {case}");
        assert_eq!(rectangle_of(&state, 1).x, start.x + 150, "{case}");
    }
}

#[test]
fn a_thrown_window_swings_as_it_flies() {
    let _choice = choosing(
        WindowFun {
            swing: true,
            throw: true,
            ..WindowFun::STANDARD
        },
        |_| {},
    );
    let state = flung(desktop(), [30.0, 0.0], 5, 4_000);
    let transform = transform_of(&state, 1).expect("in flight");
    assert!(transform.track.is_some() && transform.catch.is_some());
    let deform = transform.deform.expect("turned as it flies");
    assert_eq!(deform.lattice, [2, 2]);
    assert!(deform.frames.len() > 1);
}

/// While a window is moving on its own flight track, caret changes reflect the
/// window's presentation rather than the program moving its cursor, so typing
/// throws and counts nothing until the window has landed.
#[test]
fn typing_into_a_flying_window_throws_no_sparks() {
    let _choice = choosing(throwing(), |snapshot| {
        snapshot.preferences.typing_sparks = seeddesk_ui::appearance::TypingSparks {
            enabled: true,
            combo: false,
        };
    });
    forget_typing_sparks();
    particles::forget_for_tests();
    let state = flung(desktop(), [30.0, 0.0], 5, 4_000);
    assert_eq!(flying_windows(), [1]);
    assert_eq!(state.focused_window, Some(1));

    let caret = rect(200, 300, 2, 20);
    let moved = rect(209, 300, 2, 20);
    let state = typing_spark_events::typed(typing_spark_events::with_caret(state, caret, false));
    let mut state = typing_spark_events::caret_moved(state, moved);
    assert!(typing_spark_events::sparks(&state).is_empty());
    assert_eq!(typing_streak(), 0);

    for _ in 0..32 {
        if flying_windows().is_empty() {
            break;
        }
        let wake = state
            .wake_after_micros
            .expect("flying window asks to be woken until it lands");
        state = woken(state, wake);
    }
    assert!(flying_windows().is_empty(), "window has landed");

    let state = typing_spark_events::typed(typing_spark_events::with_caret(state, caret, false));
    let state = typing_spark_events::caret_moved(state, moved);
    assert_eq!(typing_spark_events::sparks(&state).len(), 1);
    assert_eq!(typing_streak(), 1);
}
