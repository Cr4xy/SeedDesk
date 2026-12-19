/// The two screens of `arrangement_state`, holding one window per rectangle
/// given, stacked in that order with the last in front, and the first one
/// holding the keyboard.
fn windows_at(rectangles: &[Rect]) -> DesktopState {
    let mut state = arrangement_state();
    let template = state.windows[0].clone();
    state.windows = rectangles
        .iter()
        .enumerate()
        .map(|(index, rectangle)| DesktopWindow {
            id: index as u64 + 1,
            rectangle: *rectangle,
            ..template.clone()
        })
        .collect();
    state.focused_window = Some(1);
    state
}

/// Presses one key with these modifiers held. Every window key belongs to
/// the desktop, asks the broker for nothing, and leaves a desktop the
/// broker's own migration rules accept.
fn chord(state: DesktopState, modifiers: ShortcutModifiers, evdev_code: u32) -> DesktopState {
    let state = physical_key_state(state, modifiers);
    let before = state.clone();
    let (after, action, consumed) = press_key(state, modifiers, evdev_code);
    assert_eq!(
        action,
        DesktopAction::None,
        "window keys ask the broker for nothing"
    );
    assert!(consumed, "this key is the desktop's own");
    validate_migration(&before, &after).expect("the desktop left behind is a valid migration");
    after
}

const SUPER: ShortcutModifiers = MOD_SUPER;
const SUPER_ALT: ShortcutModifiers = ShortcutModifiers { alt: true, ..SUPER };
const SUPER_CTRL: ShortcutModifiers = ShortcutModifiers {
    ctrl: true,
    ..SUPER
};
const PLAIN: ShortcutModifiers = MOD_NONE;
const SHIFT: ShortcutModifiers = ShortcutModifiers {
    shift: true,
    ..PLAIN
};

fn rectangle_of(state: &DesktopState, id: u64) -> Rect {
    state
        .windows
        .iter()
        .find(|window| window.id == id)
        .expect("no window key loses a window")
        .rectangle
}

fn front_window(state: &DesktopState) -> u64 {
    state.windows.last().expect("a window is open").id
}

fn resizing(state: &DesktopState) -> bool {
    generation_state(state).keyboard_resize.is_some()
}

/// The left screen's 1920-wide work area moves its divider in twelfths of
/// 160 and its 1046-tall one in twelfths of 87.
const WIDER_LEFT: Rect = rect(0, 0, 1120, 1046);
const NARROWER_RIGHT: Rect = rect(1120, 0, 800, 1046);

#[test]
fn super_alt_with_an_arrow_moves_the_keyboard_to_the_nearest_window_that_way() {
    let state = windows_at(&[LEFT_HALF, RIGHT_HALF, BESIDE_LEFT_HALF]);
    let state = chord(state, SUPER_ALT, RIGHT_EVDEV_CODE);
    assert_eq!(
        state.focused_window,
        Some(2),
        "the right half is next to the left"
    );
    let state = chord(state, SUPER_ALT, RIGHT_EVDEV_CODE);
    assert_eq!(
        state.focused_window,
        Some(3),
        "the walk crosses onto the next screen"
    );
    let state = chord(state, SUPER_ALT, RIGHT_EVDEV_CODE);
    assert_eq!(
        state.focused_window,
        Some(3),
        "nothing stands further right, so the keyboard stays"
    );
    let state = chord(state, SUPER_ALT, LEFT_EVDEV_CODE);
    assert_eq!(state.focused_window, Some(2));
    assert_eq!(
        rectangle_of(&state, 2),
        RIGHT_HALF,
        "moving the keyboard moves no window"
    );
}

#[test]
fn a_window_beside_the_focused_one_comes_before_a_nearer_one_off_its_line() {
    let state = windows_at(&[
        rect(0, 0, 400, 300),
        // Nearer along the arrow, but below the focused window's line.
        rect(500, 600, 300, 300),
        // Further along, level with it.
        rect(1200, 50, 300, 300),
    ]);
    let state = chord(state, SUPER_ALT, RIGHT_EVDEV_CODE);
    assert_eq!(state.focused_window, Some(3));
    let state = chord(state, SUPER_ALT, DOWN_EVDEV_CODE);
    assert_eq!(
        state.focused_window,
        Some(2),
        "down from the level window, the lower one is the only window below"
    );
}

#[test]
fn the_window_focus_moves_to_comes_out_from_behind_the_others() {
    let state = windows_at(&[
        rect(0, 0, 400, 400),
        rect(600, 0, 400, 400),
        // Covers the second window completely.
        rect(500, 0, 900, 900),
    ]);
    let state = chord(state, SUPER_ALT, RIGHT_EVDEV_CODE);
    assert_eq!(state.focused_window, Some(2), "the nearer centre wins");
    assert_eq!(front_window(&state), 2, "and it is brought to the front");
}

#[test]
fn super_ctrl_with_an_arrow_swaps_two_halves() {
    let state = windows_at(&[LEFT_HALF, RIGHT_HALF]);
    let state = chord(state, SUPER_CTRL, RIGHT_EVDEV_CODE);
    assert_eq!(rectangle_of(&state, 1), RIGHT_HALF);
    assert_eq!(rectangle_of(&state, 2), LEFT_HALF);
    assert_eq!(
        state.focused_window,
        Some(1),
        "the keyboard stays with the window it was in"
    );
    let state = chord(state, SUPER_CTRL, RIGHT_EVDEV_CODE);
    assert_eq!(
        rectangle_of(&state, 1),
        RIGHT_HALF,
        "nothing stands to the right on this screen's other half"
    );
}

#[test]
fn a_free_window_swapped_into_a_slot_keeps_the_size_it_goes_back_to() {
    let free = rect(1200, 300, 500, 400);
    let mut state = windows_at(&[FLOATING, free]);
    // Snap the second window to the right half by key, so it remembers the
    // size it stood free at.
    state.focused_window = Some(2);
    let mut state = chord(state, SUPER, RIGHT_EVDEV_CODE);
    assert_eq!(rectangle_of(&state, 2), RIGHT_HALF);
    state.focused_window = Some(1);
    let state = chord(state, SUPER_CTRL, RIGHT_EVDEV_CODE);
    assert_eq!(
        rectangle_of(&state, 1),
        RIGHT_HALF,
        "the free window takes the half"
    );
    assert_eq!(
        rectangle_of(&state, 2),
        rect(400, 250, 500, 400),
        "the snapped one stands free at its own size where the other stood"
    );
    // Down from a half is its bottom quarter, and down from there lets go.
    let state = chord(state, SUPER, DOWN_EVDEV_CODE);
    let state = chord(state, SUPER, DOWN_EVDEV_CODE);
    assert_eq!(
        rectangle_of(&state, 1),
        FLOATING,
        "letting the slot go gives the free window its own rectangle back"
    );
}

#[test]
fn super_r_moves_the_divider_between_two_halves_and_both_follow() {
    let state = windows_at(&[LEFT_HALF, RIGHT_HALF]);
    let state = chord(state, SUPER, RESIZE_EVDEV_CODE);
    assert!(resizing(&state));
    let state = chord(state, PLAIN, RIGHT_EVDEV_CODE);
    assert_eq!(rectangle_of(&state, 1), WIDER_LEFT);
    assert_eq!(
        rectangle_of(&state, 2),
        NARROWER_RIGHT,
        "the neighbour gives up exactly what the window took"
    );
    let state = chord(state, PLAIN, UP_EVDEV_CODE);
    assert_eq!(
        rectangle_of(&state, 1),
        WIDER_LEFT,
        "a half has no divider across it"
    );
    let state = chord(state, PLAIN, RETURN_EVDEV_CODE);
    assert!(!resizing(&state));
    assert_eq!(rectangle_of(&state, 1), WIDER_LEFT, "Return keeps the size");

    // Both still count as snapped: Super+Down takes the left one down to
    // its bottom quarter rather than letting it go.
    let state = chord(state, SUPER, DOWN_EVDEV_CODE);
    assert_eq!(rectangle_of(&state, 1), rect(0, 523, 1120, 523));
}

#[test]
fn escape_gives_the_dividers_back() {
    let state = windows_at(&[LEFT_HALF, RIGHT_HALF]);
    let state = chord(state, SUPER, RESIZE_EVDEV_CODE);
    let state = chord(state, PLAIN, RIGHT_EVDEV_CODE);
    let state = chord(state, PLAIN, RIGHT_EVDEV_CODE);
    assert_ne!(rectangle_of(&state, 1), LEFT_HALF);
    let state = chord(state, PLAIN, ESCAPE_EVDEV_CODE);
    assert!(!resizing(&state));
    assert_eq!(rectangle_of(&state, 1), LEFT_HALF);
    assert_eq!(rectangle_of(&state, 2), RIGHT_HALF);
    assert!(generation_state(&state).dividers.is_empty());
}

#[test]
fn a_window_snapped_later_fills_what_the_divider_leaves() {
    let state = windows_at(&[LEFT_HALF, RIGHT_HALF, FLOATING]);
    let state = chord(state, SUPER, RESIZE_EVDEV_CODE);
    let state = chord(state, PLAIN, RIGHT_EVDEV_CODE);
    let mut state = chord(state, PLAIN, RETURN_EVDEV_CODE);
    state.focused_window = Some(3);
    let state = chord(state, SUPER, RIGHT_EVDEV_CODE);
    assert_eq!(rectangle_of(&state, 3), NARROWER_RIGHT);
}

#[test]
fn the_divider_goes_back_to_the_middle_once_nothing_is_snapped_against_it() {
    let state = windows_at(&[LEFT_HALF, RIGHT_HALF]);
    let state = chord(state, SUPER, RESIZE_EVDEV_CODE);
    let state = chord(state, PLAIN, RIGHT_EVDEV_CODE);
    let state = chord(state, PLAIN, RETURN_EVDEV_CODE);
    assert_eq!(generation_state(&state).dividers.len(), 1);
    // Both fill the work area instead, which no divider runs through: up
    // from a half is its top quarter, and up from there fills the area.
    let state = chord(state, SUPER, UP_EVDEV_CODE);
    let mut state = chord(state, SUPER, UP_EVDEV_CODE);
    state.focused_window = Some(2);
    let state = chord(state, SUPER, UP_EVDEV_CODE);
    let mut state = migrate_state(chord(state, SUPER, UP_EVDEV_CODE));
    assert!(
        generation_state(&state).dividers.is_empty(),
        "nothing is snapped against the divider any more"
    );
    state.focused_window = Some(1);
    let state = chord(state, SUPER, LEFT_EVDEV_CODE);
    assert_eq!(
        rectangle_of(&state, 1),
        LEFT_HALF,
        "a new half is a half again"
    );
}

#[test]
fn the_divider_stops_where_a_neighbour_would_be_smaller_than_its_program_allows() {
    let mut state = windows_at(&[LEFT_HALF, RIGHT_HALF]);
    state.windows[1].size_limits.min = Some(WindowSize {
        width: 700,
        height: 100,
    });
    let state = chord(state, SUPER, RESIZE_EVDEV_CODE);
    let state = chord(state, PLAIN, RIGHT_EVDEV_CODE);
    let state = chord(state, PLAIN, RIGHT_EVDEV_CODE);
    assert_eq!(rectangle_of(&state, 1).width, 1220);
    assert_eq!(rectangle_of(&state, 2).width, 700);
}

#[test]
fn a_free_window_grows_by_twelfths_and_tab_turns_to_the_other_edges() {
    let state = windows_at(&[FLOATING]);
    let state = chord(state, SUPER, RESIZE_EVDEV_CODE);
    let state = chord(state, PLAIN, RIGHT_EVDEV_CODE);
    let state = chord(state, PLAIN, DOWN_EVDEV_CODE);
    assert_eq!(
        rectangle_of(&state, 1),
        rect(200, 150, 1060, 687),
        "the right and bottom edges move first"
    );
    let state = chord(state, PLAIN, TAB_EVDEV_CODE);
    let state = chord(state, PLAIN, LEFT_EVDEV_CODE);
    let state = chord(state, SHIFT, UP_EVDEV_CODE);
    assert_eq!(
        rectangle_of(&state, 1),
        rect(40, 140, 1220, 697),
        "after Tab the left and top edges move, Shift by the finer step"
    );
    let state = chord(state, PLAIN, ESCAPE_EVDEV_CODE);
    assert_eq!(
        rectangle_of(&state, 1),
        FLOATING,
        "Escape gives the size back"
    );
}

#[test]
fn a_free_window_stops_at_its_programs_minimum_and_the_work_area() {
    let mut state = windows_at(&[rect(1500, 150, 300, 600)]);
    state.windows[0].size_limits.min = Some(WindowSize {
        width: 250,
        height: 100,
    });
    let state = chord(state, SUPER, RESIZE_EVDEV_CODE);
    let state = chord(state, PLAIN, RIGHT_EVDEV_CODE);
    assert_eq!(
        rectangle_of(&state, 1).right(),
        1920,
        "the edge stops at the work area's edge"
    );
    let state = chord(state, PLAIN, LEFT_EVDEV_CODE);
    let state = chord(state, PLAIN, LEFT_EVDEV_CODE);
    assert_eq!(
        rectangle_of(&state, 1).width,
        250,
        "the window never becomes smaller than its program allows"
    );
}

/// Across displays, resize-mode edge marks split per display while the center label renders whole
/// on one display; high-contrast mode draws both as plain boxes relying on output clipping.
#[test]
fn resize_mode_marks_a_window_no_one_display_holds() {
    use seeddesk_ui::appearance::{self as visual, Snapshot};

    for contrast in [false, true] {
        let mut snapshot = Snapshot::default();
        snapshot.preferences.high_contrast = contrast;
        visual::adopt(snapshot);
        for rectangle in [
            rect(1500, 150, 800, 600),
            rect(1500, 700, 300, 600),
            rect(-200, 150, 900, 600),
        ] {
            let state = windows_at(&[rectangle]);
            let state = chord(state, SUPER, RESIZE_EVDEV_CODE);
            assert!(resizing(&state));
            assert_eq!(rectangle_of(&state, 1), rectangle);
            if !contrast {
                continue;
            }
            let bottom = Rect {
                y: rectangle.bottom() - 6,
                height: 6,
                ..rectangle
            };
            for output in &state.outputs {
                let Some(part) = rectangle_intersection(bottom, *output) else {
                    continue;
                };
                assert!(
                    state
                        .scene
                        .iter()
                        .any(|element| element.rectangle == SceneRect::from_logical(part)),
                    "{output:?} must show its part {part:?} of the mark on {rectangle:?}"
                );
            }
        }
    }
    visual::adopt(Snapshot::default());
}

#[test]
fn any_other_key_keeps_the_size_ends_resize_mode_and_travels_on() {
    let state = windows_at(&[FLOATING]);
    let state = chord(state, SUPER, RESIZE_EVDEV_CODE);
    let state = chord(state, PLAIN, RIGHT_EVDEV_CODE);
    let state = physical_key_state(state, PLAIN);
    let (state, _, consumed) = press_key(state, PLAIN, 30);
    assert!(!consumed, "a typed letter still reaches the program");
    assert!(!resizing(&state));
    assert_eq!(rectangle_of(&state, 1).width, 1060);
}

#[test]
fn focus_moving_away_ends_resize_mode() {
    let state = windows_at(&[LEFT_HALF, RIGHT_HALF]);
    let state = chord(state, SUPER, RESIZE_EVDEV_CODE);
    let state = chord(state, SUPER_ALT, RIGHT_EVDEV_CODE);
    assert_eq!(state.focused_window, Some(2));
    assert!(!resizing(&state));
}

#[test]
fn super_r_starts_nothing_on_a_window_filling_its_work_area() {
    let state = windows_at(&[FLOATING]);
    let state = chord(state, SUPER, UP_EVDEV_CODE);
    let state = chord(state, SUPER, RESIZE_EVDEV_CODE);
    assert!(!resizing(&state));
}

#[test]
fn dragging_the_border_between_two_halves_moves_both() {
    let state = windows_at(&[RIGHT_HALF, LEFT_HALF]);
    // The left half is in front, and its right border is the divider.
    let state = motion_to(state, 958.0, 500.0);
    let (state, _) = pointer_down_at(state, 958.0, 500.0);
    assert!(
        resize_state(&state).is_some(),
        "the border press starts a resize"
    );
    let state = motion_to(state, 1118.0, 500.0);
    assert_eq!(rectangle_of(&state, 2), WIDER_LEFT);
    assert_eq!(
        rectangle_of(&state, 1),
        NARROWER_RIGHT,
        "the half on the other side of the border follows it"
    );
}
