//! What a theme draws around the pointer, on the manual clock: the wake-ups
//! a test hands the desktop are the only time that passes.
use super::*;
use seeddesk_ui::appearance::motion::frame_micros;
use seeddesk_ui::appearance::theme::{named, Color as ThemeColor};
use seeddesk_ui::appearance::Snapshot;

fn choosing(theme: &str, choose: impl FnOnce(&mut Snapshot)) -> AppearanceGuard {
    let guard = AppearanceGuard::theme(theme, choose).with_cleanup(forget_pointer_flair);
    forget_pointer_flair();
    guard
}

fn answered(state: DesktopState, event: DesktopEvent) -> DesktopState {
    validated_event(state, event)
}

fn woken(state: DesktopState, elapsed_micros: u64) -> DesktopState {
    validated_wake(state, elapsed_micros)
}

fn moved(state: DesktopState, x: f64, y: f64) -> DesktopState {
    answered(state, super::pointer_motion(x, y))
}

fn pressed(state: DesktopState, button_state: DesktopPointerButtonState) -> DesktopState {
    let position = state.pointer;
    answered(state, pointer_button_event(0x110, position, button_state))
}

fn clicked(state: DesktopState) -> DesktopState {
    let state = pressed(state, DesktopPointerButtonState::Pressed);
    pressed(state, DesktopPointerButtonState::Released)
}

/// The desktop with its one window and the pointer on the bare desktop,
/// composed once.
fn desktop() -> DesktopState {
    let mut state = click_focus_state();
    state.pointer = Point { x: 500.0, y: 120.0 };
    refresh_scene(&mut state);
    state
}

/// Wait only for pointer_flair_asks(); background catalog/icon loaders keep general desktop wakes
/// pending.
fn run_down(mut state: DesktopState, longest: u64) -> DesktopState {
    let mut passed = 0;
    while pointer_flair_asks().is_some() {
        assert!(
            passed <= longest,
            "the pointer's decoration is still asking after {passed} µs"
        );
        let asked = state.wake_after_micros.unwrap_or(frame_micros());
        state = woken(state, asked);
        passed += asked;
    }
    state
}

/// How many on-screen solids are drawn in `colour` at any strength, which
/// is how the decoration is told apart from the shell under it.
fn painted_in(solids: &[SolidSceneElement], colour: ThemeColor) -> usize {
    let [red, green, blue] = colour.rgb_channels();
    solids
        .iter()
        .filter(|solid| {
            let [r, g, b, a] = solid.rgba;
            a > 0 && {
                let back = |channel: u8| (u32::from(channel) * 255 / u32::from(a)) as i32;
                (back(r) - i32::from(red)).abs() <= 2
                    && (back(g) - i32::from(green)).abs() <= 2
                    && (back(b) - i32::from(blue)).abs() <= 2
            }
        })
        .count()
}

#[test]
fn original_draws_nothing_around_the_pointer() {
    let _theme = choosing("original", |_| {});
    let pointer = named("original").expect("Original ships").icons.pointer;
    assert_eq!(
        (pointer.click, pointer.trail, pointer.reticle),
        (None, None, None)
    );
    let state = clicked(desktop());
    let state = moved(moved(state, 520.0, 130.0), 560.0, 150.0);
    assert!(state.appearance.gpu_scene.scene_presentations.is_empty());
    assert_eq!(pointer_flair_counts(), (0, 0));
    assert_eq!(
        pointer_flair_asks(),
        None,
        "a still Original pointer asks for nothing"
    );
}

/// How much of the decoration in `colour` the on-screen decorative overlay and
/// the capture scene each draw: placed boxes and solids in that colour.
fn drawn_and_captured(state: &DesktopState, colour: ThemeColor) -> (usize, usize) {
    let overlay = &state.appearance.decorative_overlay;
    let gpu = &state.appearance.gpu_scene;
    (
        overlay.boxes.len() + painted_in(&overlay.elements, colour),
        gpu.capture_boxes.len() + painted_in(&state.capture_scene, colour),
    )
}

#[test]
fn a_press_spreads_a_burst_frame_by_frame_and_takes_it_away_once_it_has_run() {
    for theme in ["paper", "sci-fi", "conversation-pit", "vitrail"] {
        let _theme = choosing(theme, |_| {});
        let click = named(theme)
            .expect("it ships")
            .icons
            .pointer
            .click
            .expect("every playful theme bursts");
        let before = desktop();
        let (resting, resting_capture) = drawn_and_captured(&before, click.colour);
        let state = pressed(before, DesktopPointerButtonState::Pressed);
        assert_eq!(pointer_flair_counts().0, 1, "{theme}: a burst spreads");
        let (shown, captured) = drawn_and_captured(&state, click.colour);
        assert!(shown > resting, "{theme}: and is drawn");
        assert_eq!(captured, resting_capture, "{theme}: but never captured");
        assert!(
            state.appearance.gpu_scene.scene_presentations.is_empty(),
            "{theme}: it costs the broker no texture of its own"
        );
        assert!(
            pointer_flair_asks().is_some_and(|asked| asked <= frame_micros()),
            "{theme}: it is drawn again a frame later"
        );
        let state = woken(state, click.spread.duration_micros() / 2);
        assert_eq!(pointer_flair_counts().0, 1);
        let state = run_down(state, click.spread.duration_micros() + 500_000);
        assert_eq!(pointer_flair_counts().0, 0, "{theme}: it has run");
        assert_eq!(
            drawn_and_captured(&state, click.colour).0,
            resting,
            "{theme}: and is gone"
        );
    }
}

#[test]
fn a_flurry_of_presses_keeps_no_more_bursts_than_the_bound() {
    let _theme = choosing("sci-fi", |_| {});
    let mut state = desktop();
    for step in 0..(MAX_BURSTS + 3) {
        state.pointer = pt(400.0 + 30.0 * step as f64, 120.0);
        state = clicked(state);
    }
    assert_eq!(pointer_flair_counts().0, MAX_BURSTS);
    let _ = state;
}

#[test]
fn the_trail_follows_the_pointer_and_stops_asking_once_it_has_faded() {
    for theme in ["paper", "sci-fi", "conversation-pit", "vitrail"] {
        let _theme = choosing(theme, |_| {});
        let trail = named(theme)
            .expect("it ships")
            .icons
            .pointer
            .trail
            .expect("every playful theme trails");
        let mut state = desktop();
        let resting_scene_id = state.scene_id;
        let resting_boxes = state.appearance.gpu_scene.scene_boxes.clone();
        let resting_rasters = state.scene_rasters.clone();
        let resting = painted_in(&state.appearance.decorative_overlay.elements, trail.colour);
        let resting_capture = painted_in(&state.capture_scene, trail.colour);
        for step in 1..=12 {
            state = moved(
                state,
                500.0 + 9.0 * f64::from(step),
                120.0 + 4.0 * f64::from(step),
            );
        }
        assert!(
            pointer_flair_counts().1 > 1,
            "{theme}: the way is remembered"
        );
        assert!(
            painted_in(&state.appearance.decorative_overlay.elements, trail.colour) > resting,
            "{theme}: and drawn"
        );
        assert_eq!(
            state.scene_id, resting_scene_id,
            "{theme}: pointer trail must not churn standing shell scene identity"
        );
        assert_eq!(
            state.appearance.gpu_scene.scene_boxes, resting_boxes,
            "{theme}: pointer trail must not shift standing shell box indices"
        );
        assert_eq!(
            state.scene_rasters, resting_rasters,
            "{theme}: pointer trail must not shift standing shell raster indices"
        );
        assert!(
            painted_in(&state.capture_scene, trail.colour) <= resting_capture,
            "{theme}: but never captured"
        );
        assert!(
            pointer_flair_asks().is_some_and(|asked| asked <= frame_micros()),
            "{theme}: a fading trail is drawn again a frame later"
        );
        let state = run_down(state, trail.fade_micros() + 500_000);
        assert_eq!(pointer_flair_counts().1, 0, "{theme}: it has faded");
        assert_eq!(
            pointer_flair_asks(),
            None,
            "{theme}: a still pointer costs nothing"
        );
        assert_eq!(
            painted_in(&state.appearance.decorative_overlay.elements, trail.colour),
            resting
        );
    }
}

#[test]
fn a_resting_hand_leaves_no_trail() {
    for theme in ["paper", "conversation-pit"] {
        let _theme = choosing(theme, |_| {});
        let state = moved(moved(desktop(), 500.5, 120.5), 500.0, 121.0);
        assert!(
            pointer_flair_counts().1 <= 1,
            "{theme}: a twitch lays no way"
        );
        // Once what it laid has faded, a hand that rested and twitches lays
        // nothing new: the step is measured from where the trail last was.
        let state = run_down(state, 1_500_000);
        assert_eq!(pointer_flair_counts().1, 0, "{theme}: it has faded");
        let _ = moved(state, 501.0, 121.0);
        assert_eq!(pointer_flair_counts().1, 0, "{theme}: a twitch after rest");
        assert_eq!(pointer_flair_asks(), None, "{theme}: draws nothing");
    }
}

#[test]
fn reduced_motion_high_contrast_and_no_screen_effects_keep_the_pointer_plain() {
    type Setting = fn(&mut Snapshot);
    let plain: [(&str, Setting); 3] = [
        ("reduced motion", |snapshot| {
            snapshot.preferences.reduced_motion = true;
        }),
        ("high contrast", |snapshot| {
            snapshot.preferences.high_contrast = true;
        }),
        ("no screen effects", |snapshot| {
            snapshot.preferences.screen_effects = false;
        }),
    ];
    for (setting, choose) in plain {
        let _theme = choosing("sci-fi", choose);
        let state = clicked(desktop());
        let state = moved(moved(state, 540.0, 140.0), 580.0, 160.0);
        assert!(
            state.appearance.gpu_scene.scene_presentations.is_empty(),
            "{setting}: no burst"
        );
        assert_eq!(pointer_flair_counts(), (0, 0), "{setting}: no trail");
        let _ = state;
        assert_eq!(
            pointer_flair_asks(),
            None,
            "{setting}: nothing to draw again"
        );
    }
}

/// Finds a bar control closest to the bar's midpoint, avoiding the display edges and the Menu
/// button (whose hover mark persists while rested on it).
fn on_a_bar_control(state: &mut DesktopState) -> Point {
    let bar = bar_rect(shell(state.outputs[0]));
    let middle = bar.x + bar.width / 2;
    let outward = (0..bar.width / 2)
        .step_by(6)
        .flat_map(|offset| [middle + offset, middle - offset]);
    for x in outward {
        state.pointer = pt(f64::from(x), f64::from(bar.y + bar.height / 2));
        if shell_widget_inspection(state)
            .and_then(|inspection| inspection.nodes.last().cloned())
            .is_some_and(|node| node.interactive)
        {
            return state.pointer;
        }
    }
    panic!("the bar has a control a press lands on");
}

#[test]
fn the_reticle_closes_on_the_shell_control_under_the_pointer() {
    for theme in ["sci-fi", "vitrail"] {
        let _theme = choosing(theme, |_| {});
        let reticle = named(theme)
            .expect("it ships")
            .icons
            .pointer
            .reticle
            .expect("it aims");
        let mut state = desktop();
        let bare = painted_in(
            &state.appearance.decorative_overlay.elements,
            reticle.colour,
        );
        let bare_capture = painted_in(&state.capture_scene, reticle.colour);
        let control = on_a_bar_control(&mut state);
        let state = moved(state, control.x, control.y);
        assert!(
            pointer_flair_asks().is_some(),
            "{theme}: the reticle travels in a frame at a time"
        );
        let state = run_down(state, 1_000_000);
        let closed = painted_in(
            &state.appearance.decorative_overlay.elements,
            reticle.colour,
        );
        assert!(
            closed >= bare + 8,
            "{theme}: four corners of arms stand around it"
        );
        assert!(
            painted_in(&state.capture_scene, reticle.colour) <= bare_capture,
            "{theme}: a capture never shows it"
        );
        let state = moved(state, 500.0, 120.0);
        assert_eq!(
            painted_in(
                &state.appearance.decorative_overlay.elements,
                reticle.colour
            ),
            bare,
            "{theme}: off the control it is gone"
        );
    }
}

#[test]
fn under_reduced_motion_the_reticle_stands_without_travelling() {
    let _theme = choosing("sci-fi", |snapshot| {
        snapshot.preferences.reduced_motion = true;
    });
    let mut state = desktop();
    let control = on_a_bar_control(&mut state);
    let state = moved(state, control.x, control.y);
    let _ = state;
    assert_eq!(pointer_flair_asks(), None, "it stands at once");
}

/// Captures style gallery frames of pointer trail and click-spread on a bar control. Skipped
/// outside "text-100" (high contrast disables flair) and for themes without flair (keeping
/// Original's gallery unchanged).
pub(super) fn keep_gallery_frames(profile: &str) {
    if profile != "text-100" || std::env::var_os("SEEDDESK_APP_FRAME_DIR").is_none() {
        return;
    }
    let pointer = seeddesk_ui::appearance::theme::with(|theme| theme.icons.pointer.clone());
    if pointer.click.is_none() && pointer.trail.is_none() && pointer.reticle.is_none() {
        return;
    }
    gallery_press(|state, target, name| {
        let label = format!("{name}-{profile}");
        if seeddesk_ui::appearance::theme::probe::style_gallery_keeps(&label) {
            super::style_gallery::keep_scene_around(state, &label, target, 110, 3);
        }
    });
}

/// Release off-control so activated tray controls (e.g. OSK) don't swallow subsequent gallery
/// presses on this thread.
fn gallery_press(mut keep: impl FnMut(&DesktopState, Point, &str)) -> DesktopState {
    forget_pointer_flair();
    let _unpresented = UnpresentedScope::enter();
    let mut state = ticked_desk_state();
    refresh_scene(&mut state);
    let target = on_a_bar_control(&mut state);
    // From the side of the control nearer the display's middle, so the whole
    // sweep stays on the display.
    let output = state.outputs[0];
    let middle = f64::from(output.x) + f64::from(output.width) / 2.0;
    let start = pt(
        (target.x + if target.x > middle { -150.0 } else { 150.0 })
            .clamp(f64::from(output.x) + 1.0, f64::from(output.right()) - 1.0),
        (target.y - 170.0).max(f64::from(output.y) + 1.0),
    );
    state.pointer = start;
    refresh_scene(&mut state);
    // A sweep that curves in onto the control, a frame of a sixty-hertz
    // display apart.
    for step in 1..=14 {
        let t = f64::from(step) / 14.0;
        let eased = 1.0 - (1.0 - t) * (1.0 - t);
        let at = pt(
            start.x + (target.x - start.x) * eased,
            start.y + (target.y - start.y) * t,
        );
        state = moved(state, at.x, at.y);
        state = woken(state, frame_micros());
    }
    keep(&state, target, "pointer-trail");
    state = pressed(state, DesktopPointerButtonState::Pressed);
    let mut passed = 0;
    for (frame, at) in [0_u64, 60, 130, 220, 340, 520].into_iter().enumerate() {
        let micros = at * 1_000;
        if micros > passed {
            state = woken(state, micros - passed);
            passed = micros;
        }
        keep(&state, target, &format!("pointer-press-{frame}"));
    }
    state = moved(state, start.x, start.y);
    state = pressed(state, DesktopPointerButtonState::Released);
    forget_pointer_flair();
    state
}

#[test]
fn the_pictured_press_is_taken_back_and_leaves_the_next_click_working() {
    let _theme = choosing("conversation-pit", |_| {});
    let state = gallery_press(|_, _, _| {});
    assert!(
        open_menu_output(&state).is_none() && tray_menu_state().is_none(),
        "a press taken back off its control opens nothing"
    );
    let state = open_desk_menu(ticked_desk_state());
    assert!(open_menu_output(&state).is_some());
    reset_menu_session();
}
