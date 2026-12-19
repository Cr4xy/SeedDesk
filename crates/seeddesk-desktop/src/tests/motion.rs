//! The desktop's transitions on the manual clock: the wake-ups a test hands
//! the desktop are the only time that passes.
use super::*;
use seeddesk_core::desktop_protocol::{ScenePresentation, WindowVisualTransform};
use seeddesk_ui::appearance::theme::motion::{
    Curve, Easing, Flourish, Minimise, Motion, Reveal, Steps,
};
use seeddesk_ui::appearance::theme::named;

/// `theme` chosen, with reduced motion on or off, for as long as the answer
/// lives: sending no particles flying, whose wake-ups these tests do not
/// count (`particle_events` does).
fn choosing(theme: &str, reduced_motion: bool) -> AppearanceGuard {
    AppearanceGuard::shipped_theme(theme, reduced_motion, false)
}

/// Baseline Paper motion before unroll, burn, and sticky-note effects were added: 96% fade/scale
/// windows, shrink-to-button minimise, and sliding notifications.
fn calm() -> Motion {
    let mut motion = named("paper").expect("Paper ships").motion;
    motion.notification = Some(Reveal::plain(
        200,
        Easing::CubicBezier([0.2, 0.0, 0.0, 1.0]),
        0.0,
        1.0,
        [24.0, 0.0],
    ));
    motion.window_open = Some(Reveal::plain(
        160,
        Easing::CubicBezier([0.2, 0.0, 0.0, 1.0]),
        0.0,
        0.96,
        [0.0, 0.0],
    ));
    motion.window_close = Some(Reveal::plain(
        120,
        Easing::Curve(Curve::EaseOutQuad),
        0.0,
        0.96,
        [0.0, 0.0],
    ));
    motion.window_minimise = Some(Minimise {
        duration_ms: 180,
        easing: Easing::Curve(Curve::EaseOutCubic),
        opacity: 0.0,
        scale: 0.5,
        toward_button: 1.0,
        steps: Steps::NONE,
        effect: None,
        flourish: Flourish::None,
        deform: None,
    });
    motion.window_unminimise = None;
    motion.window_maximise = None;
    motion.window_restore = None;
    motion
}

fn choosing_calm(reduced_motion: bool) -> AppearanceGuard {
    let mut theme = named("paper").expect("Paper ships");
    theme.motion = calm();
    theme.reactions = seeddesk_ui::appearance::theme::Reactions::NONE;
    theme.particles = Default::default();
    AppearanceGuard::published(theme, |snapshot| {
        snapshot.preferences.reduced_motion = reduced_motion;
    })
}

fn woken(state: DesktopState, elapsed_micros: u64) -> (DesktopState, DesktopAction) {
    validated_wake_action(state, elapsed_micros)
}

/// A desktop with its one window, the pointer on the bare desktop, composed
/// once so that what it holds is what every transition starts from.
fn desktop() -> DesktopState {
    let mut state = click_focus_state();
    state.pointer = Point { x: 500.0, y: 120.0 };
    refresh_scene(&mut state);
    state
}

/// The desktop's own menu, opened where the pointer stands, with the pointer
/// then taken off it so no row is pointed at.
fn with_desktop_menu(mut state: DesktopState) -> (DesktopState, Rect) {
    assert_eq!(open_desktop_menu_at(&mut state), DesktopAction::None);
    let (_, layout) = open_desktop_menu(&state).expect("the menu opened");
    state.pointer = Point { x: 700.0, y: 20.0 };
    refresh_scene(&mut state);
    (state, layout.panel)
}

fn cover_over(state: &DesktopState, area: Rect) -> u64 {
    let area = SceneRect::from_logical(rect(
        area.x - 16,
        area.y - 16,
        area.width + 32,
        area.height + 32,
    ));
    compose_scene(state, None, SceneDetail::FULL)
        .elements
        .iter()
        .filter(|element| {
            i64::from(element.rectangle.x) < area.right()
                && element.rectangle.right() > i64::from(area.x)
                && i64::from(element.rectangle.y) < area.bottom()
                && element.rectangle.bottom() > i64::from(area.y)
        })
        .map(|element| u64::from(element.rgba[3]))
        .sum()
}

fn presentation_over(state: &DesktopState, area: Rect) -> Option<ScenePresentation> {
    let area = SceneRect::from_logical(area);
    state
        .appearance
        .gpu_scene
        .scene_presentations
        .iter()
        .find(|presentation| {
            let [start, end] = presentation.solid_elements.map(|value| value as usize);
            state.scene[start..end]
                .iter()
                .any(|solid| solid.rectangle.overlaps(area))
        })
        .cloned()
}

fn answered_cover_over(state: &DesktopState, area: Rect) -> u64 {
    let area = SceneRect::from_logical(area);
    state
        .scene
        .iter()
        .filter(|element| element.rectangle.overlaps(area))
        .map(|element| u64::from(element.rgba[3]))
        .sum()
}

/// `state` once every face it eased in from its first composition stands,
/// so the only wake-ups it asks for afterwards are the ones a test starts.
fn settled(state: DesktopState) -> DesktopState {
    let (state, _) = woken(state, 1_000_000);
    assert_eq!(state.wake_after_micros, None, "the desktop stands still");
    state
}

fn still(state: &DesktopState) -> (Vec<SolidSceneElement>, usize) {
    let composed = compose_scene(state, None, SceneDetail::FULL);
    (composed.elements, composed.rasters.len())
}

#[test]
fn original_moves_at_exactly_the_pace_the_desktop_always_moved_at() {
    let original = Motion::ORIGINAL;
    let float = original
        .menu_button
        .expect("Original floats the Menu button's mark");
    assert_eq!(float.rise.duration_micros(), FLOAT_RISE_MICROS);
    assert_eq!(u64::from(float.breath_ms) * 1_000, FLOAT_PERIOD_MICROS);
    let flash = original
        .attention
        .expect("Original flashes a waiting window's button");
    assert_eq!(u64::from(flash.flashes), ATTENTION_FLASHES);
    assert_eq!(flash.half_micros(), ATTENTION_FLASH_HALF_MICROS);
    assert_eq!(flash.micros(), ATTENTION_FLASH_MICROS);
    let handover = original
        .launch_outline
        .expect("Original's frames fade into their windows");
    assert_eq!(handover.duration_micros(), LAUNCH_HANDOVER_MICROS);
    let growth = original.pointer_growth.expect("Original's arrow settles");
    assert_eq!(growth.half_life_seconds(), CURSOR_SHAKE_HALF_LIFE);
}

#[test]
fn under_original_a_menu_opens_and_closes_at_once_and_nothing_asks_to_be_woken() {
    let _theme = choosing("original", false);
    let (mut state, _) = with_desktop_menu(desktop());
    assert_eq!(
        state.wake_after_micros, None,
        "an open menu standing still costs nothing"
    );
    assert!(state.appearance.gpu_scene.windows.is_empty());
    assert!(
        state.appearance.gpu_scene.scene_presentations.is_empty()
            && state.appearance.gpu_scene.capture_presentations.is_empty(),
        "nothing of Original's is presented apart"
    );
    update_generation_state(&mut state, |generation| generation.desktop_menu = None);
    refresh_scene(&mut state);
    assert_eq!(state.wake_after_micros, None);
    assert_eq!(
        still(&state),
        still(&desktop()),
        "the closed menu is gone at once"
    );
}

/// A menu on its way is drawn as it will stand — its words and pictures as
/// images, its boxes with the broker — and handed over as a run presented
/// apart, which the broker fades, scales and moves.
#[test]
fn a_theme_that_animates_menus_fades_one_in_frame_by_frame_and_then_asks_for_nothing() {
    let _theme = choosing_calm(false);
    let reveal = calm()
        .menu_open
        .expect("Paper opens its menus with a transition");
    let (mut state, panel) = with_desktop_menu(desktop());
    assert_eq!(
        state.wake_after_micros,
        Some(seeddesk_ui::appearance::motion::frame_micros())
    );
    let shown = |state: &DesktopState| {
        presentation_over(state, panel).expect("a menu on its way is presented apart")
    };
    let first = shown(&state);
    assert_eq!(
        first.opacity,
        (reveal.opacity * 1000.0).round() as u16,
        "it starts as its theme says it comes in from"
    );
    let mut opacities = vec![first.opacity];
    let moving_rasters = state.scene_rasters.len();
    let mut elapsed = 0;
    while elapsed + seeddesk_ui::appearance::motion::frame_micros()
        < reveal.transition().duration_micros()
    {
        (state, _) = woken(state, seeddesk_ui::appearance::motion::frame_micros());
        elapsed += seeddesk_ui::appearance::motion::frame_micros();
        opacities.push(shown(&state).opacity);
        assert!(
            state.wake_after_micros.is_some(),
            "{elapsed} us in it is still opening"
        );
    }
    assert!(
        opacities.windows(2).all(|pair| pair[0] < pair[1]),
        "the menu comes into view a little more every frame: {opacities:?}"
    );
    (state, _) = woken(state, reveal.transition().duration_micros() - elapsed);
    assert_eq!(
        state.wake_after_micros, None,
        "an opened menu asks for nothing"
    );
    assert_eq!(presentation_over(&state, panel), None);
    assert_eq!(
        state.scene_rasters.len(),
        moving_rasters,
        "on its way it kept every image it has standing still"
    );
    let opened = still(&state);
    let unmoving = {
        let _reduced = choosing_calm(true);
        still(&state)
    };
    assert_eq!(
        opened, unmoving,
        "it ends exactly where a menu that never moved stands"
    );
}

#[test]
fn a_closing_menu_fades_out_claiming_no_press_and_is_then_gone() {
    let _theme = choosing_calm(false);
    let close = calm()
        .menu_close
        .expect("Paper closes its menus with a transition");
    let base = desktop();
    let (state, panel) = with_desktop_menu(base.clone());
    let bare = cover_over(&base, panel);
    let (mut state, _) = woken(state, 1_000_000);
    assert_eq!(presentation_over(&state, panel), None, "it stands");
    update_generation_state(&mut state, |generation| generation.desktop_menu = None);
    refresh_scene(&mut state);
    let leaving = presentation_over(&state, panel).expect("a menu leaving is presented apart");
    let panel_area = SceneRect::from_logical(panel);
    assert!(
        compose_scene(&state, None, SceneDetail::FULL)
            .elements
            .iter()
            .filter(|element| element.rectangle.fits(rect(
                panel.x - 16,
                panel.y - 16,
                panel.width + 32,
                panel.height + 32
            )) && element.rectangle.x >= panel_area.x)
            .all(|element| !element.pointer_opaque),
        "a press reaches what a leaving menu uncovers"
    );
    assert!(state.wake_after_micros.is_some());
    let (state, _) = woken(state, seeddesk_ui::appearance::motion::frame_micros());
    let fading = presentation_over(&state, panel).expect("it is still leaving");
    assert!(
        fading.opacity < leaving.opacity,
        "it fades: {leaving:?} then {fading:?}"
    );
    let (state, _) = woken(state, close.transition().duration_micros());
    assert_eq!(state.wake_after_micros, None);
    assert_eq!(presentation_over(&state, panel), None);
    assert_eq!(cover_over(&state, panel), bare);
}

/// When the broker's textures cannot hold a presented run, menus fall back to the shell's per-frame
/// moved-solids path.
#[test]
fn a_menu_on_a_display_too_large_for_one_texture_moves_as_moved_solids() {
    let _theme = choosing_calm(false);
    let mut state = click_focus_state();
    state.outputs = vec![rect(0, 0, 3840, 2160)];
    rehome_displays(&mut state);
    state.displays[0].scale_percent = 200;
    state.displays[0].mode.width = 7680;
    state.displays[0].mode.height = 4320;
    state.displays[0].modes = vec![state.displays[0].mode];
    state.pointer = Point { x: 500.0, y: 120.0 };
    refresh_scene(&mut state);
    let (state, panel) = with_desktop_menu(state);
    assert!(state.wake_after_micros.is_some(), "the menu is opening");
    assert!(
        state.appearance.gpu_scene.scene_presentations.is_empty()
            && state.appearance.gpu_scene.capture_presentations.is_empty(),
        "no run is presented apart where its texture would not fit"
    );
    let first = answered_cover_over(&state, panel);
    let (state, _) = woken(state, seeddesk_ui::appearance::motion::frame_micros());
    assert!(
        state.appearance.gpu_scene.scene_presentations.is_empty(),
        "nor on the next frame"
    );
    assert!(
        answered_cover_over(&state, panel) > first,
        "the menu fades in as moved solids"
    );
}

#[test]
fn reduced_motion_opens_and_closes_a_menu_at_once_whatever_the_theme_says() {
    let _theme = choosing_calm(true);
    let (mut state, _) = with_desktop_menu(desktop());
    assert_eq!(state.wake_after_micros, None);
    let opened = still(&state);
    assert!(opened.1 > 0, "a still menu sets its words as images");
    update_generation_state(&mut state, |generation| generation.desktop_menu = None);
    refresh_scene(&mut state);
    assert_eq!(state.wake_after_micros, None);
}

fn arriving_window(mut state: DesktopState) -> DesktopState {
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

#[test]
fn a_new_window_fades_in_through_the_broker_s_presentation_and_takes_input_once_it_stands() {
    let _theme = choosing_calm(false);
    let opening = calm()
        .window_open
        .expect("Paper opens windows with a transition");
    let state = arriving_window(desktop());
    let first = transform_of(&state, 7).expect("a window drawn for the first time opens");
    assert_eq!(first.opacity, 0);
    assert_eq!(first.scale, [960, 960]);
    assert!(
        !state.appearance.gpu_scene.accepts_window_input(7),
        "a window on its way takes no input"
    );
    assert_eq!(
        transform_of(&state, 1),
        None,
        "a window already there does not move"
    );
    let (state, _) = woken(state, seeddesk_ui::appearance::motion::frame_micros());
    let second = transform_of(&state, 7).expect("still opening");
    assert!(second.opacity > first.opacity && second.scale[0] > first.scale[0]);
    let (state, _) = woken(state, opening.transition().duration_micros());
    assert_eq!(transform_of(&state, 7), None);
    assert!(state.appearance.gpu_scene.accepts_window_input(7));
    assert_eq!(state.wake_after_micros, None);
}

#[test]
fn under_original_and_under_reduced_motion_a_new_window_simply_appears() {
    for (theme, reduced) in [("original", false), ("paper", true)] {
        let _theme = choosing(theme, reduced);
        let state = arriving_window(desktop());
        assert!(state.appearance.gpu_scene.windows.is_empty(), "{theme}");
        assert_eq!(state.wake_after_micros, None, "{theme}");
    }
}

#[test]
fn a_reload_finds_its_windows_standing_and_opens_none_of_them() {
    let _theme = choosing_calm(false);
    let mut state = click_focus_state();
    let mut window = state.windows[0].clone();
    window.id = 7;
    state.windows.push(window);
    refresh_scene(&mut state);
    assert!(state.appearance.gpu_scene.windows.is_empty());
}

#[test]
fn a_close_the_desktop_asks_for_runs_its_transition_before_the_program_is_asked() {
    let _theme = choosing_calm(false);
    let closing = calm()
        .window_close
        .expect("Paper closes windows with a transition");
    let state = settled(desktop());
    let (state, action, _) = press_key(state, alt(), CLOSE_WINDOW_EVDEV_CODE);
    assert_eq!(
        action,
        DesktopAction::None,
        "the program is asked once the window has left"
    );
    let leaving = transform_of(&state, 1).expect("it is handed to the broker on its way out");
    assert_eq!(
        (leaving.opacity, leaving.scale),
        (1_000, [1_000, 1_000]),
        "it starts exactly where it stands"
    );
    let track = leaving.track.expect("on a track the broker follows");
    assert!(lasts(&track, closing.transition().duration_micros()));
    assert_eq!(track.samples.last().expect("samples").opacity, 0);
    assert_eq!(
        state.wake_after_micros,
        Some(closing.transition().duration_micros()),
        "and asks only for the moment it has left"
    );
    let (state, action) = woken(state, seeddesk_ui::appearance::motion::frame_micros());
    assert_eq!(action, DesktopAction::None);
    assert!(transform_of(&state, 1).expect("still leaving").opacity < 1_000);
    let (state, action) = woken(state, closing.transition().duration_micros());
    assert_eq!(
        action,
        DesktopAction::RequestWindow {
            window: 1,
            request: WindowRequest::Close,
        },
        "closing is still the program's to do or refuse"
    );
    assert_eq!(
        transform_of(&state, 1).expect("held while it goes").opacity,
        0
    );
    // A program that keeps its window — it asks about unsaved work first —
    // has it back as it was.
    let (state, action) = woken(state, CLOSE_HOLD_MICROS);
    assert_eq!(action, DesktopAction::None);
    assert_eq!(transform_of(&state, 1), None);
    assert_eq!(state.wake_after_micros, None);
}

#[test]
fn a_program_that_takes_its_window_away_ends_its_closing_transition() {
    let _theme = choosing_calm(false);
    let closing = calm()
        .window_close
        .expect("Paper closes windows with a transition");
    let (state, _, _) = press_key(desktop(), alt(), CLOSE_WINDOW_EVDEV_CODE);
    let (mut state, _) = woken(state, closing.transition().duration_micros());
    state.windows.clear();
    state.focused_window = None;
    refresh_scene(&mut state);
    assert!(state.appearance.gpu_scene.windows.is_empty());
    assert_eq!(state.wake_after_micros, None);
}

#[test]
fn under_reduced_motion_a_close_goes_to_the_program_at_once() {
    let _theme = choosing_calm(true);
    let (_, action, _) = press_key(desktop(), alt(), CLOSE_WINDOW_EVDEV_CODE);
    assert_eq!(
        action,
        DesktopAction::RequestWindow {
            window: 1,
            request: WindowRequest::Close,
        }
    );
}

#[test]
fn a_minimised_window_stays_drawn_on_its_way_to_its_button_and_is_then_put_away() {
    let _theme = choosing_calm(false);
    let minimise = calm()
        .window_minimise
        .expect("Paper minimises with a transition");
    let mut state = desktop();
    assert!(window_has_button(&state, 1), "the bar lists the window");
    minimize_window(&mut state, 1);
    refresh_scene(&mut state);
    assert_ne!(
        state.focused_window,
        Some(1),
        "the keyboard moves on at once"
    );
    assert!(
        state.windows[0].presentation.shown,
        "it is still drawn on its way"
    );
    let starting = transform_of(&state, 1).expect("it is handed to the broker on its way");
    assert_eq!(
        (starting.opacity, starting.scale, starting.translation),
        (1_000, [1_000, 1_000], [0, 0]),
        "it starts exactly where it stood"
    );
    let (state, _) = woken(state, seeddesk_ui::appearance::motion::frame_micros());
    let first = transform_of(&state, 1).expect("it leaves");
    let (state, _) = woken(state, seeddesk_ui::appearance::motion::frame_micros());
    let second = transform_of(&state, 1).expect("still leaving");
    assert!(second.opacity < first.opacity && second.scale[0] < first.scale[0]);
    assert!(
        second.translation[1] > 0,
        "it travels down toward its button on the bar"
    );
    let (state, _) = woken(state, minimise.transition().duration_micros());
    assert!(!state.windows[0].presentation.shown, "it is put away");
    assert_eq!(transform_of(&state, 1), None);
    assert_eq!(state.wake_after_micros, None);
}

/// Minimising windows remain shown by the broker until their transition ends; omitting them causes
/// the broker to reject the semantic UI inventory for a window-count mismatch.
#[test]
fn an_inventory_asked_while_a_window_leaves_collects_the_window_still_shown() {
    let _theme = choosing_calm(false);
    let mut state = desktop();
    minimize_window(&mut state, 1);
    refresh_scene(&mut state);
    let (state, _) = woken(state, seeddesk_ui::appearance::motion::frame_micros());
    assert!(
        state.windows[0].presentation.shown,
        "the broker shows the window on its way"
    );
    let shown = state
        .windows
        .iter()
        .filter(|window| window.mapped && window.presentation.shown)
        .map(|window| window.id)
        .collect::<Vec<_>>();
    assert!(shown.contains(&1));
    let (state, _) = expect_updated(answered_event(
        state,
        DesktopEvent::UiInventoryRequested { request: 3 },
    ));
    let pending = owned_generation_state(&state)
        .ui_inventory
        .expect("the collection waits for the windows' programs");
    assert_eq!(
        pending
            .windows
            .iter()
            .map(|window| window.window)
            .collect::<Vec<_>>(),
        shown,
        "the collection is of the windows the broker shows, the leaving one among them"
    );
    assert_eq!(pending.sources_total, shown.len() + 1);
}

#[test]
fn a_window_brought_back_while_it_leaves_stands_where_it_was() {
    let _theme = choosing_calm(false);
    let mut state = desktop();
    minimize_window(&mut state, 1);
    refresh_scene(&mut state);
    let (mut state, _) = woken(state, seeddesk_ui::appearance::motion::frame_micros());
    restore_window(&mut state, 1);
    refresh_scene(&mut state);
    assert!(state.windows[0].presentation.shown);
    assert_eq!(transform_of(&state, 1), None);
}

#[test]
fn under_original_a_minimised_window_is_put_away_at_once() {
    let _theme = choosing("original", false);
    let mut state = desktop();
    minimize_window(&mut state, 1);
    refresh_scene(&mut state);
    assert!(!state.windows[0].presentation.shown);
    assert!(state.appearance.gpu_scene.windows.is_empty());
}

#[test]
fn a_notification_slides_in_and_then_stands_still() {
    let _theme = choosing_calm(false);
    let arrival = calm().notification.expect("Paper brings notifications in");
    let mut state = desktop();
    add_notification(&mut state, published_notification(1, "Arrived", &[]), true);
    refresh_scene(&mut state);
    let card = notification_popup_layouts(&state)[0].card.panel;
    assert!(state.wake_after_micros.is_some());
    let first = presentation_over(&state, card).expect("a card arriving is presented apart");
    let (state, _) = woken(state, seeddesk_ui::appearance::motion::frame_micros());
    let second = presentation_over(&state, card).expect("it is still on its way");
    assert!(
        second.translation[0] < first.translation[0] && second.opacity > first.opacity,
        "it slides in from the side and comes into view: {first:?} then {second:?}"
    );
    let (state, _) = woken(state, arrival.transition().duration_micros());
    assert_eq!(presentation_over(&state, card), None);
    let settled = cover_over(&state, card);
    let _still = choosing_calm(true);
    assert_eq!(cover_over(&state, card), settled);
}

/// Cards arriving together move alike, so they reach the broker as one run
/// presented apart, which costs its textures one run rather than one a card.
#[test]
fn notifications_arriving_together_are_presented_as_one_run() {
    let _theme = choosing_calm(false);
    let mut state = desktop();
    for id in 1..=2 {
        add_notification(&mut state, published_notification(id, "Arrived", &[]), true);
    }
    refresh_scene(&mut state);
    assert_eq!(notification_popup_layouts(&state).len(), 2);
    assert_eq!(state.appearance.gpu_scene.scene_presentations.len(), 1);
    let (state, _) = woken(state, seeddesk_ui::appearance::motion::frame_micros());
    assert_eq!(
        state.appearance.gpu_scene.scene_presentations.len(),
        1,
        "they still arrive as one"
    );
}

#[test]
fn under_reduced_motion_nothing_floats_flashes_or_travels() {
    let _theme = choosing("original", true);
    let button = menu_button_rect(shell(output()));
    let mut state = click_focus_state();
    state.pointer = pt(f64::from(button.x) + 2.0, f64::from(button.y) + 2.0);
    refresh_scene(&mut state);
    assert_eq!(
        generation_state(&state).float,
        None,
        "the mark stays where it rests"
    );
    assert_eq!(state.wake_after_micros, None);
    assert!(attention_flash().is_none());
    assert!(
        attention_lit(&generation_state(&state), 1),
        "a waiting button is simply lit"
    );
    assert!(launch_outline().is_none());
    assert!(!cursor_settles());
    assert_eq!(
        cursor_growth_for(CURSOR_RESTING_SHAKE * 1.01),
        CURSOR_SIZE_STEPS
    );
    assert_eq!(cursor_growth_for(CURSOR_RESTING_SHAKE), 0);
}

#[test]
fn a_grown_arrow_that_does_not_settle_asks_once_for_the_moment_it_is_back_at_rest() {
    let _theme = choosing("original", true);
    forget_pointer_motion();
    let start = seeddesk_core::clock::behaviour();
    fix_pointer_clock(start);
    let mut state = click_focus_state();
    for step in 0..40 {
        let x = if step % 2 == 0 { 160.0 } else { 100.0 };
        fix_pointer_clock(start + Duration::from_millis(8 * step));
        set_cursor_growth(
            &mut state,
            cursor_growth_for(note_pointer_motion(Point { x, y: 100.0 })),
        );
    }
    assert_eq!(
        cursor_growth(&state),
        CURSOR_SIZE_STEPS,
        "a shake grows it all at once"
    );
    let wait = cursor_growth_wake(&state).expect("a grown arrow has somewhere to go");
    assert!(
        wait > CURSOR_ANIMATION_MICROS,
        "one wake-up, not a step of a settling"
    );
    fix_pointer_clock(start + Duration::from_millis(8 * 39) + Duration::from_micros(wait));
    settle_cursor_growth(&mut state);
    assert_eq!(
        cursor_growth(&state),
        0,
        "back at rest at the very moment it was asked for"
    );
    forget_pointer_motion();
}

#[test]
fn hovering_a_menu_row_eases_its_face_under_a_theme_that_eases_faces() {
    let _theme = choosing_calm(false);
    let hover = calm().hover.expect("Paper eases its faces");
    let (state, _) = with_desktop_menu(desktop());
    let (mut state, _) = woken(state, 1_000_000);
    let (_, layout) = open_desktop_menu(&state).expect("open");
    let row = layout.rows[0].rectangle;
    let before = still(&state);
    state.pointer = pt(
        f64::from(row.x + row.width / 2),
        f64::from(row.y + row.height / 2),
    );
    refresh_scene(&mut state);
    assert_eq!(
        still(&state),
        before,
        "the frame the pointer arrives shows the face it had"
    );
    assert!(state.wake_after_micros.is_some());
    let (state, _) = woken(state, hover.duration_micros() / 2);
    let halfway = still(&state);
    assert_ne!(halfway, before);
    let (state, _) = woken(state, hover.duration_micros());
    assert_ne!(still(&state), halfway);
    assert_eq!(
        state.wake_after_micros, None,
        "a settled face asks for nothing"
    );
    assert!(motion_now() > 0, "the wake-ups moved the desktop's clock");
}

fn rounded_and_moving() -> AppearanceGuard {
    use seeddesk_ui::appearance::theme::{Color, RadiusScale, Shadow, Theme};
    let mut theme = Theme::original();
    theme.name = "rounded-moving".to_owned();
    theme.label = "Rounded and moving".to_owned();
    theme.shape.shell.radius = RadiusScale {
        small: 4,
        medium: 8,
        large: 12,
    };
    theme.elevation.shell.menu = Shadow {
        offset: [0, 4],
        blur: 12,
        spread: 0,
        color: Color::rgba(0, 0, 0, 140),
    };
    theme.motion = calm();
    AppearanceGuard::published(theme, |_| {})
}

fn handed_boxes(state: &DesktopState) -> usize {
    let scene = &state.appearance.gpu_scene;
    scene
        .scene
        .iter()
        .filter(|primitive| {
            matches!(
                primitive,
                seeddesk_core::desktop_protocol::ScenePrimitive::Box(_)
            )
        })
        .count()
        + scene.scene_boxes.len()
}

#[test]
fn a_moving_menu_hands_its_boxes_to_the_broker_inside_the_run_it_moves_as() {
    let _theme = rounded_and_moving();
    let base = desktop();
    let shell = handed_boxes(&base);
    let (state, panel) = with_desktop_menu(base);
    assert!(state.wake_after_micros.is_some(), "the menu is opening");
    let run = presentation_over(&state, panel).expect("the menu is presented apart");
    let [start, end] = run.solid_elements;
    let inside = state
        .appearance
        .gpu_scene
        .scene_boxes
        .iter()
        .filter(|placed| start < placed.solid_elements_before && placed.solid_elements_before < end)
        .count();
    assert!(inside > 0, "its plate is a box inside the run");
    assert_eq!(handed_boxes(&state), shell + inside);
    let (state, _) = woken(state, 1_000_000);
    assert_eq!(presentation_over(&state, panel), None);
    assert_eq!(
        handed_boxes(&state),
        shell + inside,
        "a menu standing still hands the broker the same boxes"
    );
}

fn glowing_and_moving() -> AppearanceGuard {
    use seeddesk_ui::appearance::theme::{Color, Shadow, Theme};
    let mut theme = Theme::original();
    theme.name = "glowing-moving".to_owned();
    theme.label = "Glowing and moving".to_owned();
    theme.elevation.shell.window = Shadow {
        offset: [0, 3],
        blur: 8,
        spread: 0,
        color: Color::rgba(0, 220, 255, 150),
    };
    theme.motion = calm();
    AppearanceGuard::published(theme, |_| {})
}

/// Glowing window chrome is a broker-clipped box around the window, so its plate and ring must
/// share the window's track and pivot to stay aligned at every refresh.
#[test]
fn an_opening_window_s_chrome_goes_on_along_the_window_s_own_track() {
    let _theme = glowing_and_moving();
    let opening = calm()
        .window_open
        .expect("Paper opens windows with a transition");
    let cut = |state: &DesktopState| {
        state
            .appearance
            .gpu_scene
            .scene_boxes
            .iter()
            .filter(|placed| !placed.clip.is_empty())
            .count()
    };
    let mut state = framed_state();
    refresh_scene(&mut state);
    let standing = cut(&state);
    assert!(
        standing > 0,
        "a standing window's bar is a box cut round it"
    );
    let mut arriving = state.windows[0].clone();
    arriving.id = 7;
    arriving.rectangle = rect(1000, 600, 500, 300);
    let bar = window_title_bar(&arriving).expect("the window has a title bar");
    let state = arrive(state, arriving);
    assert_eq!(
        state.focused_window,
        Some(7),
        "the new window holds the keyboard"
    );
    let window = transform_of(&state, 7).expect("the new window is on its way");
    let chrome = presentation_over(&state, bar).expect("its chrome is presented apart");
    assert_eq!(
        chrome.track, window.track,
        "the chrome goes on along the window's own track"
    );
    assert_eq!(chrome.pivot, window.pivot, "sized about the same point");
    let [start, end] = chrome.solid_elements;
    assert!(
        state
            .appearance
            .gpu_scene
            .scene_boxes
            .iter()
            .any(
                |placed| start < placed.solid_elements_before && placed.solid_elements_before < end
            ),
        "its plate is a box inside the run"
    );
    let ring = SceneRect::from_logical(rect(bar.x - 16, bar.bottom() + 40, bar.width + 32, 20));
    assert!(
        state.scene[start as usize..end as usize]
            .iter()
            .any(|solid| solid.rectangle.overlaps(ring)),
        "the ring round it moves with it"
    );
    let (state, _) = woken(state, opening.transition().duration_micros());
    assert_eq!(transform_of(&state, 7), None);
    assert_eq!(presentation_over(&state, bar), None);
    assert!(
        cut(&state) > standing,
        "a window standing still hands its bar's plate to the broker cut round it"
    );
}

fn boxes(state: &DesktopState) -> usize {
    state.appearance.gpu_scene.scene_boxes.len()
}

#[test]
fn sci_fi_closes_a_window_to_a_line_of_light_and_then_to_a_point() {
    let _theme = choosing("sci-fi", false);
    let closing = named("sci-fi")
        .expect("Sci-Fi ships")
        .motion
        .window_close
        .expect("Sci-Fi closes windows with a transition");
    let state = desktop();
    let (state, action, _) = press_key(state, alt(), CLOSE_WINDOW_EVDEV_CODE);
    assert_eq!(action, DesktopAction::None);
    let duration = closing.transition().duration_micros();
    // Its curve eases out: the height goes in the first moments.
    let (state, _) = woken(state, duration / 10);
    let flattening = transform_of(&state, 1).expect("leaving");
    assert_eq!(
        flattening.scale[0], 1_000,
        "its width stays while its height goes"
    );
    assert!(flattening.scale[1] < 1_000);
    let (state, _) = woken(state, duration / 2);
    let narrowing = transform_of(&state, 1).expect("still leaving");
    assert!(narrowing.scale[0] < 1_000, "then its width goes");
    assert!(narrowing.scale[1] <= 20, "as a line");
    let unit = SCENE_UNITS_PER_PIXEL;
    assert!(
        state.appearance.gpu_scene.scene_boxes.iter().any(|placed| {
            let rectangle = placed.value.shape.rectangle;
            rectangle.height <= 8 * unit && rectangle.width >= 10 * unit
        }),
        "the line of light is drawn over where the window was"
    );
    let (_, action) = woken(state, duration);
    assert_eq!(
        action,
        DesktopAction::RequestWindow {
            window: 1,
            request: WindowRequest::Close,
        }
    );
}

#[test]
fn paper_unrolls_a_new_window_through_the_wipe_effect_with_a_roll_at_its_front() {
    use seeddesk_ui::appearance::window_effect::Kind;
    let _theme = choosing("paper", false);
    let opening = named("paper")
        .expect("Paper ships")
        .motion
        .window_open
        .expect("Paper opens windows with a transition");
    let state = desktop();
    let standing = boxes(&state);
    let state = arriving_window(state);
    let (state, _) = woken(state, opening.transition().duration_micros() / 3);
    let transform = transform_of(&state, 7).expect("opening");
    let effect = transform.effect.expect("drawn through the wipe");
    assert_eq!(
        state.appearance.gpu_scene.window_effects,
        [Kind::Wipe.source()]
    );
    assert_eq!(effect.program, 0);
    assert!(effect.progress > 0 && effect.progress < 1_000);
    assert_eq!(transform.scale, [1_000, 1_000], "unrolled, not squeezed");
    assert!(boxes(&state) > standing, "the roll rides the front");
    let (state, _) = woken(state, opening.transition().duration_micros() / 3);
    let later = transform_of(&state, 7).expect("still opening");
    assert!(later.effect.expect("still wiping").progress > effect.progress);
    let (state, _) = woken(state, opening.transition().duration_micros());
    assert_eq!(transform_of(&state, 7), None);
    assert!(state.appearance.gpu_scene.window_effects.is_empty());
    assert_eq!(boxes(&state), standing);
}

/// Pre-declaring theme window effects lets the broker compile programs upfront instead of
/// stuttering on the first close frame; afterwards, responses reference them by handle.
#[test]
fn the_themes_window_effects_are_handed_over_before_their_first_transition() {
    use seeddesk_ui::appearance::window_effect::Kind;
    let _theme = choosing("paper", false);
    let paper = named("paper").expect("Paper ships").motion;
    let state = desktop();
    assert!(
        state.appearance.gpu_scene.windows.is_empty(),
        "nothing moves"
    );
    assert_eq!(
        state.appearance.gpu_scene.window_effects,
        paper.window_effect_sources(),
        "every program a Paper transition draws through, in one answer"
    );
    assert!(state
        .appearance
        .gpu_scene
        .window_effects
        .contains(&Kind::Burn.source()));
    let (state, _) = woken(state, 16_000);
    assert!(state.appearance.gpu_scene.window_effects.is_empty());
}

/// Paper burns a window it closes: its surfaces through the burn effect, and
/// the title bar the desktop draws for it cut into pieces the same burn
/// recolours and takes away, as the broker takes the window's own.
#[test]
fn paper_burns_a_window_it_closes_title_bar_and_all() {
    use seeddesk_ui::appearance::window_effect::Kind;
    let _theme = choosing("paper", false);
    let closing = named("paper")
        .expect("Paper ships")
        .motion
        .window_close
        .expect("Paper closes windows with a transition");
    let state = desktop();
    let (state, _, _) = press_key(state, alt(), CLOSE_WINDOW_EVDEV_CODE);
    let (state, _) = woken(state, closing.transition().duration_micros() / 2);
    let effect = transform_of(&state, 1)
        .and_then(|transform| transform.effect)
        .expect("burning");
    assert_eq!(
        state.appearance.gpu_scene.window_effects,
        [Kind::Burn.source()]
    );
    assert!(effect.progress < 1_000);
    let (_, action) = woken(state, closing.transition().duration_micros());
    assert_eq!(
        action,
        DesktopAction::RequestWindow {
            window: 1,
            request: WindowRequest::Close,
        }
    );
}

/// Flames start at the close button synced to the track clock and are drawn once—by the chrome run
/// in front of title bar and window when present, otherwise by the window's transform.
#[test]
fn paper_sets_its_fire_off_at_the_close_button_and_draws_its_flames_once() {
    let _theme = choosing("paper", false);
    let closing = named("paper")
        .expect("Paper ships")
        .motion
        .window_close
        .expect("Paper closes windows with a transition");
    let mut state = desktop();
    for window in &mut state.windows {
        if window.id == 1 {
            window.decoration = WindowDecoration::Server;
        }
    }
    let mut state = migrate_state(state);
    refresh_scene(&mut state);
    let (state, _, _) = press_key(state, alt(), CLOSE_WINDOW_EVDEV_CODE);
    let (state, _) = woken(state, closing.transition().duration_micros() / 3);
    let transform = transform_of(&state, 1).expect("burning");
    let effect = transform.effect.clone().expect("burning");
    let window = state
        .windows
        .iter()
        .find(|window| window.id == 1)
        .expect("the window stands");
    let bar = window_title_bar(window).expect("a title bar");
    let (_, close) = title_controls(bar)
        .into_iter()
        .find(|(control, _)| *control == TitleControl::Close)
        .expect("a close button");
    let [left, top, width, height] = effect.frame.map(|value| value as f32 / 1024.0);
    let origin = [
        effect.more_parameters[6] as f32 / 1024.0,
        effect.more_parameters[7] as f32 / 1024.0,
    ];
    let at = [left + origin[0] * width, top + origin[1] * height];
    assert!(
        (at[0] - (close.x as f32 + close.width as f32 / 2.0)).abs() <= 1.0
            && (at[1] - (close.y as f32 + close.height as f32 / 2.0)).abs() <= 1.0,
        "the fire starts at {at:?}, not at the close button {close:?}"
    );
    assert!(effect.more_parameters[1] > 0, "it burns with flames");
    let track = transform.track.as_ref().expect("on a track");
    assert!(track.samples.len() > 1);
    assert!(effect.time_ms <= 1, "its clock starts with its track");
    let scene = &state.appearance.gpu_scene;
    let carried_by_runs = scene
        .scene_presentations
        .iter()
        .filter(|run| {
            run.effect
                .as_ref()
                .is_some_and(|effect| effect.overlay.is_some())
        })
        .count();
    let carried_by_window = usize::from(effect.overlay.is_some());
    assert_eq!(
        carried_by_runs + carried_by_window,
        1,
        "the flames are drawn exactly once"
    );
    let margins = scene
        .scene_presentations
        .iter()
        .filter_map(|run| run.effect.as_ref()?.overlay)
        .chain(effect.overlay)
        .next()
        .expect("an overlay");
    assert!(
        margins[1] > 100 * 1024,
        "the flames reach past the top: {margins:?}"
    );
}

#[test]
fn a_burn_takes_pieces_of_the_chrome_away_and_lights_its_front() {
    use seeddesk_ui::appearance::window_effect::Effect;
    let burn: Effect = serde_json::from_value(serde_json::json!({
        "name": "burn",
        "parameters": { "ember": "#ffb347", "scorch": "#3a2414", "edge": 0.12, "grain": 24 }
    }))
    .expect("a burn");
    let unit = SCENE_UNITS_PER_PIXEL;
    let mut solids = vec![SolidSceneElement {
        rectangle: SceneRect {
            x: 0,
            y: 0,
            width: 300 * unit,
            height: 200 * unit,
        },
        rgba: [230, 220, 200, 255],
        pointer_opaque: true,
    }];
    let frame = [0.0, 0.0, f64::from(300 * unit), f64::from(200 * unit)];
    affect_solids_for_tests(&mut solids, 0, burn, 0.5, frame, [300.0, 200.0]);
    let covered: i64 = solids
        .iter()
        .map(|solid| i64::from(solid.rectangle.width) * i64::from(solid.rectangle.height))
        .sum();
    let whole = i64::from(300 * unit) * i64::from(200 * unit);
    assert!(covered < whole, "pieces are gone");
    assert!(covered > 0, "pieces still stand");
    assert!(
        solids
            .iter()
            .any(|solid| solid.rgba[0] > 240 && solid.rgba[2] < 150),
        "the front glows"
    );
}

#[test]
fn conversation_pit_grows_a_new_window_up_from_its_bottom_edge() {
    let _theme = choosing("conversation-pit", false);
    let state = arriving_window(desktop());
    let transform = transform_of(&state, 7).expect("opening");
    let window = state
        .windows
        .iter()
        .find(|window| window.id == 7)
        .expect("arrived");
    assert_eq!(
        transform.pivot[1],
        window.rectangle.bottom() * SCENE_UNITS_PER_PIXEL,
        "anchored at its bottom edge"
    );
}

/// Window close sounds play once on the user request—never again when forwarded to the program, and
/// never during session exit (which plays its own sound).
#[test]
fn window_sounds_play_once_for_each_window_opened_and_each_close_asked_for() {
    let _theme = choosing("paper", false);
    let closing = named("paper")
        .expect("Paper ships")
        .motion
        .window_close
        .expect("Paper closes windows with a transition");
    let state = arriving_window(desktop());
    assert_eq!(crate::sound::played(), ["window_open"]);
    let (state, _, _) = press_key(state, alt(), CLOSE_WINDOW_EVDEV_CODE);
    assert_eq!(crate::sound::played(), ["window_open", "window_close"]);
    let (_, action) = woken(state, closing.transition().duration_micros());
    assert!(matches!(action, DesktopAction::RequestWindow { .. }));
    assert_eq!(crate::sound::played(), ["window_open", "window_close"]);
    let _original = choosing("original", false);
    let _ = arriving_window(desktop());
    assert_eq!(crate::sound::played(), ["window_open", "window_close"]);
}

/// Launch placeholder frames have no separate motion: when the real window replaces the frame
/// mid-open, it continues on the exact same broker track, pivot, and effect without re-opening or
/// re-sounding.
#[test]
fn every_theme_opens_a_launch_s_frame_as_its_window_and_the_window_goes_on_from_it() {
    for shipped in seeddesk_ui::appearance::theme::SHIPPED {
        let name = shipped.name;
        // A thread of its own each, as the desktop's motion is the thread's.
        std::thread::spawn(move || {
            let _theme = choosing(name, false);
            let opening = named(name).expect("shipped").motion.window_open;
            // A desktop composed before anything is launched, as every
            // session's is.
            let _ = desktop();
            let catalog = type_ahead_terminal();
            let (state, context, rectangle) = launched_terminal(&catalog);
            let frame = frame_run(&state, rectangle);
            let Some(reveal) = opening else {
                assert_eq!(frame, None, "{name} opens its windows and frames at once");
                return;
            };
            let frame = frame.unwrap_or_else(|| panic!("{name}: the frame opens on a run"));
            let track = frame
                .track
                .clone()
                .unwrap_or_else(|| panic!("{name}: on a track the broker follows"));
            assert!(
                lasts(&track, reveal.transition().duration_micros()),
                "{name}: for as long as a window opens"
            );
            let started = reveal.at(0.0);
            assert_eq!(
                track.samples[0].opacity,
                (started.opacity * 1_000.0).round() as u16,
                "{name}: from where a window's opening starts"
            );
            let unit = SCENE_UNITS_PER_PIXEL as f32;
            assert_eq!(
                frame.pivot,
                [
                    ((rectangle.x as f32 + rectangle.width as f32 * started.anchor[0]) * unit)
                        .round() as i32,
                    ((rectangle.y as f32 + rectangle.height as f32 * started.anchor[1]) * unit)
                        .round() as i32,
                ],
                "{name}: about the point its window would be sized about"
            );
            let played = crate::sound::played().len();
            let state = wake(state, reveal.transition().duration_micros() / 2);
            let state = arrive(state, window_of_launch(40, context, rectangle, true));
            let window = transform_of(&state, 40)
                .unwrap_or_else(|| panic!("{name}: the window goes on opening"));
            assert_eq!(
                window.track,
                Some(track),
                "{name}: along the very track its frame was opening on"
            );
            assert_eq!(window.pivot, frame.pivot, "{name}: about the same point");
            assert_eq!(
                window
                    .effect
                    .map(|effect| (effect.parameters, effect.frame)),
                frame.effect.map(|effect| (effect.parameters, effect.frame)),
                "{name}: through the same effect over the same frame"
            );
            assert_eq!(
                crate::sound::played().len(),
                played,
                "{name}: a window that goes on from its frame does not sound again"
            );
            let fading = frame_run(&state, rectangle)
                .unwrap_or_else(|| panic!("{name}: the frame fades into its window"));
            let fade = fading
                .track
                .unwrap_or_else(|| panic!("{name}: on a track the broker follows"));
            let handover = named(name)
                .expect("shipped")
                .motion
                .launch_outline
                .unwrap_or_else(|| panic!("{name} hands its frames over"));
            assert!(
                lasts(&fade, handover.duration_micros()),
                "{name}: for as long as the theme hands a frame over"
            );
            assert_eq!(
                fade.samples.last().map(|sample| sample.opacity),
                Some(0),
                "{name}: it ends faded out"
            );
            assert_eq!(
                placeholder_elements(&state, rectangle),
                0,
                "{name}: and claims no press over the window"
            );
        })
        .join()
        .unwrap_or_else(|_| panic!("{name} failed"));
    }
}

/// Broker-tracked transitions ask for a single wake-up at completion; shell-drawn overlays
/// (Sci-Fi's line of light, Conversation Pit's cushion after landing) request per-frame wakes only
/// while drawn.
#[test]
fn a_transition_on_a_track_asks_to_be_woken_only_when_it_has_run() {
    let paper = {
        let _theme = choosing("paper", false);
        let opening = named("paper")
            .expect("Paper ships")
            .motion
            .window_open
            .expect("it opens windows with a transition");
        let state = arriving_window(settled(desktop()));
        (
            state.wake_after_micros,
            opening.transition().duration_micros(),
        )
    };
    assert_eq!(paper.0, Some(paper.1));
    let pit = {
        let _theme = choosing("conversation-pit", false);
        let opening = named("conversation-pit")
            .expect("Conversation Pit ships")
            .motion
            .window_open
            .expect("it opens windows with a transition");
        let state = arriving_window(settled(desktop()));
        (
            state.wake_after_micros,
            opening.transition().duration_micros(),
        )
    };
    assert_eq!(
        pit.0,
        Some((pit.1 as f32 * 0.45) as u64),
        "the cushion asks for the moment its window lands"
    );
    std::thread::spawn(|| {
        let _theme = choosing("sci-fi", false);
        let closing = named("sci-fi")
            .expect("Sci-Fi ships")
            .motion
            .window_close
            .expect("Sci-Fi closes windows with a transition");
        let (state, _, _) = press_key(settled(desktop()), alt(), CLOSE_WINDOW_EVDEV_CODE);
        let duration = closing.transition().duration_micros();
        let (state, _) = woken(state, duration / 2);
        assert_eq!(
            state.wake_after_micros,
            Some(FLOURISH_FRAME_MICROS),
            "the line of light is drawn afresh"
        );
        let (state, _) = woken(state, duration / 2 + 1);
        assert_ne!(state.wake_after_micros, Some(FLOURISH_FRAME_MICROS));
    })
    .join()
    .expect("Sci-Fi's close");
}

fn window_of(state: &DesktopState, id: u64) -> DesktopWindow {
    state
        .windows
        .iter()
        .find(|window| window.id == id)
        .cloned()
        .expect("the window stands")
}

fn changed(mut state: DesktopState, change: impl FnOnce(&mut DesktopState)) -> DesktopState {
    change(&mut state);
    refresh_scene(&mut state);
    state
}

/// The desktop once the program of `window` has drawn it at the size it now
/// stands at, as the broker reports while the window moves apart.
fn caught_up(state: DesktopState, window: u64) -> DesktopState {
    let standing = window_of(&state, window);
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

#[test]
fn under_original_and_under_reduced_motion_windows_change_places_at_once() {
    for (theme, reduced) in [("original", false), ("sci-fi", true)] {
        let _theme = choosing(theme, reduced);
        let state = settled(desktop());
        let state = changed(state, |state| maximize_window(state, 1));
        assert!(state.windows[0].presentation.maximized, "{theme}");
        assert!(state.appearance.gpu_scene.windows.is_empty(), "{theme}");
        assert_eq!(state.wake_after_micros, None, "{theme}");
        let state = changed(state, |state| unmaximize_window(state, 1));
        assert!(state.appearance.gpu_scene.windows.is_empty(), "{theme}");
        let state = changed(state, |state| minimize_window(state, 1));
        let state = changed(state, |state| restore_window(state, 1));
        assert!(state.windows[0].presentation.shown, "{theme}");
        assert!(state.appearance.gpu_scene.windows.is_empty(), "{theme}");
        assert_eq!(state.wake_after_micros, None, "{theme}");
    }
}

/// Sci-Fi holds a maximised window at its old rect (with its old title bar on its own track) while
/// the client redraws, fades out the projection, then widens a crop to full screen.
#[test]
fn sci_fi_holds_a_maximised_window_where_it_stood_then_projects_it_into_its_new_place() {
    use seeddesk_ui::appearance::window_effect;
    let _theme = choosing("sci-fi", false);
    let maximise = named("sci-fi")
        .expect("Sci-Fi ships")
        .motion
        .window_maximise
        .expect("Sci-Fi moves a window growing to fill its screen");
    let state = settled(desktop());
    let before = window_of(&state, 1);
    let state = caught_up(changed(state, |state| maximize_window(state, 1)), 1);
    let after = window_of(&state, 1);
    assert!(after.presentation.maximized && after.rectangle != before.rectangle);
    let unit = SCENE_UNITS_PER_PIXEL;
    let start = transform_of(&state, 1).expect("it is handed to the broker on its way");
    assert!(
        !state.appearance.gpu_scene.accepts_window_input(1),
        "a window on its way takes no input"
    );
    let (from, to) = (
        before.presentation.frame.inset(before.rectangle),
        after.presentation.frame.inset(after.rectangle),
    );
    assert_eq!(start.scale, [1_000, 1_000]);
    assert_eq!(
        start.translation,
        [(from.x - to.x) * unit, (from.y - to.y) * unit]
    );
    let effect = start.effect.expect("drawn through the morph's program");
    assert_eq!(
        state.appearance.gpu_scene.window_effects[effect.program as usize],
        window_effect::morph_source(maximise.effect, maximise.stagger)
    );
    assert!(window_effect::morph_decoded(f32::from(effect.progress) / 1_000.0).0);
    assert!(effect.parameters[6] < 1_024 && effect.parameters[7] < 1_024);
    assert!(
        held_window(&state, 1).is_some_and(|held| held.rectangle == before.rectangle),
        "its old title bar stands where it stood"
    );
    let track = start.track.expect("on a track the broker follows");
    assert!(lasts(&track, maximise.duration_micros()));
    let (state, _) = woken(state, maximise.hold_micros() + 40_000);
    let travelling = transform_of(&state, 1).expect("travelling");
    let progress = travelling.effect.expect("still drawn through it").progress;
    assert!(!window_effect::morph_decoded(f32::from(progress) / 1_000.0).0);
    assert!(held_window(&state, 1).is_none());
    let (state, _) = woken(state, maximise.duration_micros());
    assert_eq!(transform_of(&state, 1), None);
    assert!(state.appearance.gpu_scene.accepts_window_input(1));
    assert!(state.appearance.gpu_scene.window_effects.is_empty());
    assert_eq!(state.wake_after_micros, None);
}

/// If a client is slow to redraw after maximize, the window holds past the theme's hold duration
/// until caught up—or gives up and proceeds after a bounded wait.
#[test]
fn a_maximised_window_waits_for_a_slow_program_before_it_travels() {
    use seeddesk_ui::appearance::window_effect;
    let _theme = choosing("sci-fi", false);
    let maximise = named("sci-fi")
        .expect("Sci-Fi ships")
        .motion
        .window_maximise
        .expect("Sci-Fi moves a window growing to fill its screen");
    let holding = |state: &DesktopState| {
        let effect = transform_of(state, 1)
            .and_then(|transform| transform.effect)
            .expect("on its way, through the morph's program");
        window_effect::morph_decoded(f32::from(effect.progress) / 1_000.0).0
    };
    let state = changed(settled(desktop()), |state| maximize_window(state, 1));
    // Its theme's own hold has run and its travel would be half done, but
    // its program has drawn nothing new: it still holds.
    let (state, _) = woken(
        state,
        maximise.hold_micros() + maximise.duration_micros() / 2,
    );
    assert!(holding(&state), "it waits for its program");
    let state = caught_up(state, 1);
    let (state, _) = woken(state, 40_000);
    assert!(!holding(&state), "its program caught up, it travels");
    let (state, _) = woken(state, maximise.duration_micros());
    assert_eq!(transform_of(&state, 1), None);
    let state = changed(settled(state), |state| unmaximize_window(state, 1));
    let (state, _) = woken(state, 1_000_000);
    assert_eq!(transform_of(&state, 1), None, "it went back anyway");
    assert_eq!(state.wake_after_micros, None);
}

#[test]
fn a_window_going_back_is_stretched_from_the_screen_it_filled_onto_its_place() {
    let _theme = choosing("paper", false);
    let restore = named("paper")
        .expect("Paper ships")
        .motion
        .window_restore
        .expect("Paper moves a window going back");
    let state = settled(changed(settled(desktop()), |state| {
        maximize_window(state, 1)
    }));
    let state = caught_up(changed(state, |state| unmaximize_window(state, 1)), 1);
    assert!(!state.windows[0].presentation.maximized);
    let start = transform_of(&state, 1).expect("on its way back");
    assert!(start.scale.iter().all(|share| *share > 1_000), "{start:?}");
    let effect = start.effect.expect("drawn through the morph's program");
    assert_eq!(effect.parameters[6..], [1_024, 1_024]);
    let (state, _) = woken(state, restore.duration_micros());
    assert_eq!(transform_of(&state, 1), None);
    assert_eq!(state.wake_after_micros, None);
}

#[test]
fn a_window_coming_back_from_its_button_grows_out_of_it() {
    let _theme = choosing("sci-fi", false);
    let motion = named("sci-fi").expect("Sci-Fi ships").motion;
    let (minimise, unminimise) = (
        motion.window_minimise.expect("Sci-Fi minimises"),
        motion
            .window_unminimise
            .expect("Sci-Fi brings windows back"),
    );
    let state = changed(settled(desktop()), |state| minimize_window(state, 1));
    let (state, _) = woken(state, minimise.transition().duration_micros());
    assert!(!state.windows[0].presentation.shown);
    let state = changed(state, |state| restore_window(state, 1));
    let start = transform_of(&state, 1).expect("it comes back on its way");
    assert!(start.scale[0] < 300, "it starts small at its button");
    assert!(start.translation[1] > 0, "below, where the bar is");
    assert!(start.effect.is_some(), "it materialises");
    let (state, _) = woken(state, unminimise.transition().duration_micros() / 2);
    let half = transform_of(&state, 1).expect("on its way");
    assert!(half.scale[0] > start.scale[0] && half.translation[1] < start.translation[1]);
    let (state, _) = woken(state, unminimise.transition().duration_micros());
    assert_eq!(transform_of(&state, 1), None);
    assert_eq!(state.wake_after_micros, None);
}

#[test]
fn a_window_brought_back_while_it_leaves_turns_back_from_where_it_is() {
    let _theme = choosing("sci-fi", false);
    let minimise = named("sci-fi")
        .expect("Sci-Fi ships")
        .motion
        .window_minimise
        .expect("Sci-Fi minimises");
    let state = changed(settled(desktop()), |state| minimize_window(state, 1));
    let (state, _) = woken(state, minimise.transition().duration_micros() / 4);
    let leaving = transform_of(&state, 1).expect("leaving");
    let state = changed(state, |state| restore_window(state, 1));
    let back = transform_of(&state, 1).expect("turning back");
    assert!(state.windows[0].presentation.shown);
    assert!(
        back.scale[0] > 500 && back.scale[0].abs_diff(leaving.scale[0]) < 400,
        "{leaving:?} {back:?}"
    );
    let (state, _) = woken(state, 1_000_000);
    assert_eq!(transform_of(&state, 1), None);
}

#[test]
fn each_change_of_a_window_s_state_sounds_once() {
    let mut theme = named("paper").expect("Paper ships");
    let click = theme.sounds.window_open.clone();
    theme.sounds.window_maximise = click.clone();
    theme.sounds.window_restore = click.clone();
    theme.sounds.window_minimise = click.clone();
    theme.sounds.window_unminimise = click;
    // Particles ask for a wake-up of their own, which this test does not
    // count (`particle_events` does).
    theme.particles = Default::default();
    let _restore = AppearanceGuard::published(theme, |_| {});
    let state = settled(desktop());
    let earlier = crate::sound::played().len();
    let state = settled(changed(state, |state| maximize_window(state, 1)));
    let state = settled(changed(state, |state| unmaximize_window(state, 1)));
    let state = settled(changed(state, |state| minimize_window(state, 1)));
    let _ = settled(changed(state, |state| restore_window(state, 1)));
    assert_eq!(
        crate::sound::played()[earlier..],
        [
            "window_maximise",
            "window_restore",
            "window_minimise",
            "window_unminimise"
        ]
    );
}

#[test]
fn every_theme_s_window_changes_of_state_run_and_end_standing() {
    for shipped in seeddesk_ui::appearance::theme::SHIPPED {
        let name = shipped.name;
        std::thread::spawn(move || {
            let _theme = choosing(name, false);
            let mut state = settled(desktop());
            let steps: [fn(&mut DesktopState, u64); 4] = [
                maximize_window,
                unmaximize_window,
                minimize_window,
                restore_window,
            ];
            for step in steps {
                state = caught_up(changed(state, |state| step(state, 1)), 1);
                for _ in 0..12 {
                    let (next, _) = woken(state, 60_000);
                    state = next;
                }
                assert_eq!(transform_of(&state, 1), None, "{name}");
                assert_eq!(state.wake_after_micros, None, "{name}");
            }
            assert!(state.windows[0].presentation.shown, "{name}");
        })
        .join()
        .expect("every theme's changes run");
    }
}
