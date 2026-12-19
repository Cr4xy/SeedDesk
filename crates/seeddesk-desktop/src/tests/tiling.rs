const SUPER_SHIFT: ShortcutModifiers = ShortcutModifiers {
    shift: true,
    ..SUPER
};

const TOP_RIGHT: Rect = rect(960, 0, 960, 523);

/// Free rectangles on the left screen, each different, so giving them back
/// can be told apart from anything tiling does.
const FREE: [Rect; 4] = [
    rect(100, 100, 700, 500),
    rect(900, 120, 600, 400),
    rect(300, 500, 500, 300),
    rect(1200, 600, 400, 300),
];

/// Super+Shift+T: the active desktop goes from free to split, from split to
/// scrolling, and from scrolling back to free.
fn toggle_split(state: DesktopState) -> DesktopState {
    chord(state, SUPER_SHIFT, TILE_EVDEV_CODE)
}

fn split_desktop(rectangles: &[Rect]) -> DesktopState {
    toggle_split(windows_at(rectangles))
}

#[test]
fn a_split_desktop_gives_two_windows_halves_and_four_quarters() {
    let state = split_desktop(&FREE[..1]);
    assert_eq!(
        rectangle_of(&state, 1),
        FILLED,
        "one window fills the work area"
    );
    assert!(
        !state.windows[0].presentation.maximized,
        "a tile is not a maximization"
    );
    let state = split_desktop(&FREE[..2]);
    assert_eq!(rectangle_of(&state, 1), LEFT_HALF);
    assert_eq!(rectangle_of(&state, 2), RIGHT_HALF);
    let state = split_desktop(&FREE);
    assert_eq!(
        rectangle_of(&state, 1),
        TOP_LEFT,
        "the third window splits the focused one of two equal halves"
    );
    assert_eq!(rectangle_of(&state, 3), BOTTOM_LEFT);
    assert_eq!(
        rectangle_of(&state, 2),
        TOP_RIGHT,
        "the fourth splits the largest tile left"
    );
    assert_eq!(rectangle_of(&state, 4), BOTTOM_RIGHT);
}

#[test]
fn switching_back_to_free_gives_every_window_its_own_rectangle_back() {
    let mut state = split_desktop(&FREE);
    set_desktop_arrangement(&mut state, 0, DesktopArrangement::Free);
    let state = migrate_state(state);
    for (index, free) in FREE.iter().enumerate() {
        assert_eq!(rectangle_of(&state, index as u64 + 1), *free);
    }
    assert!(generation_state(&state).tiles.is_empty());
}

#[test]
fn a_new_window_splits_a_tile_and_a_closed_one_gives_its_tile_back() {
    let mut state = split_desktop(&FREE[..2]);
    let mut opened = state.windows[0].clone();
    opened.id = 3;
    opened.rectangle = FREE[2];
    state.windows.push(opened);
    let mut state = migrate_state(state);
    assert_eq!(rectangle_of(&state, 1), TOP_LEFT);
    assert_eq!(rectangle_of(&state, 3), BOTTOM_LEFT);
    state.windows.retain(|window| window.id != 1);
    state.focused_window = Some(2);
    let state = migrate_state(state);
    assert_eq!(
        rectangle_of(&state, 3),
        LEFT_HALF,
        "the closed window's neighbour takes its space"
    );
    assert_eq!(rectangle_of(&state, 2), RIGHT_HALF);
}

#[test]
fn dialogs_and_fixed_size_windows_stand_free_over_the_tiles() {
    let mut state = windows_at(&FREE[..3]);
    state.windows[1].parent = Some(1);
    state.windows[2].size_limits = WindowSizeLimits {
        min: Some(WindowSize {
            width: 500,
            height: 300,
        }),
        max: Some(WindowSize {
            width: 500,
            height: 300,
        }),
    };
    let state = toggle_split(state);
    assert_eq!(rectangle_of(&state, 1), FILLED);
    assert_eq!(
        rectangle_of(&state, 2),
        FREE[1],
        "a dialog stays where it is"
    );
    assert_eq!(
        rectangle_of(&state, 3),
        FREE[2],
        "so does a window its program will not let be resized"
    );
}

#[test]
fn a_window_that_fits_no_tile_opens_standing_free() {
    let mut state = windows_at(&FREE[..2]);
    state.windows[1].size_limits.min = Some(WindowSize {
        width: 1000,
        height: 100,
    });
    let state = toggle_split(state);
    assert_eq!(rectangle_of(&state, 1), FILLED);
    assert_eq!(
        rectangle_of(&state, 2),
        FREE[1],
        "half the screen is narrower than the program allows"
    );
}

#[test]
fn super_t_floats_a_tiled_window_and_tiles_it_again() {
    let mut state = split_desktop(&FREE[..2]);
    state.focused_window = Some(2);
    let state = chord(state, SUPER, TILE_EVDEV_CODE);
    assert_eq!(
        rectangle_of(&state, 2),
        FREE[1],
        "it stands where it stood free"
    );
    assert_eq!(
        rectangle_of(&state, 1),
        FILLED,
        "and its neighbour takes the space"
    );
    let state = chord(state, SUPER, TILE_EVDEV_CODE);
    assert_eq!(rectangle_of(&state, 1), LEFT_HALF);
    assert_eq!(rectangle_of(&state, 2), RIGHT_HALF);
}

#[test]
fn super_ctrl_with_an_arrow_trades_tiles_and_super_with_one_leaves_them() {
    let state = split_desktop(&FREE[..2]);
    let state = chord(state, SUPER_CTRL, RIGHT_EVDEV_CODE);
    assert_eq!(rectangle_of(&state, 1), RIGHT_HALF);
    assert_eq!(rectangle_of(&state, 2), LEFT_HALF);
    assert_eq!(state.focused_window, Some(1));
    let state = chord(state, SUPER, LEFT_EVDEV_CODE);
    assert_eq!(
        rectangle_of(&state, 1),
        RIGHT_HALF,
        "a tile is not snapped anywhere else"
    );
}

#[test]
fn a_tiled_window_moved_while_fullscreen_takes_a_tile_on_the_new_screen() {
    let mut state = split_desktop(&FREE[..2]);
    fullscreen_window(&mut state, 1);
    let state = migrate_state(state);
    assert_eq!(rectangle_of(&state, 1), WHOLE_SCREEN);
    assert_eq!(
        rectangle_of(&state, 2),
        RIGHT_HALF,
        "its tile is kept for it"
    );
    let left = chord(state.clone(), SUPER, DOWN_EVDEV_CODE);
    assert_eq!(
        rectangle_of(&migrate_state(left), 1),
        LEFT_HALF,
        "Super+Down takes it out of fullscreen and back to that tile"
    );
    let state = migrate_state(chord(state, SUPER, RIGHT_EVDEV_CODE));
    assert_eq!(rectangle_of(&state, 1), BESIDE_WHOLE_SCREEN);
    assert!(state
        .windows
        .iter()
        .any(|window| window.id == 1 && window.presentation.fullscreen));
    assert_eq!(
        rectangle_of(&state, 2),
        FILLED,
        "the window it left takes the space"
    );
    let state = migrate_state(chord(state, SUPER, DOWN_EVDEV_CODE));
    assert_eq!(rectangle_of(&state, 1), BESIDE_FILLED);
    assert_eq!(rectangle_of(&state, 2), FILLED);
    let mut state = state;
    set_desktop_arrangement(&mut state, 0, DesktopArrangement::Free);
    let state = migrate_state(state);
    assert_eq!(
        rectangle_of(&state, 1),
        Rect {
            x: FREE[0].x + BESIDE_FILLED.x,
            ..FREE[0]
        },
        "and it stands free on that screen, where it stood before the tiles"
    );
    assert_eq!(rectangle_of(&state, 2), FREE[1]);
}

#[test]
fn super_r_moves_the_border_between_tiles_and_escape_puts_it_back() {
    let state = split_desktop(&FREE[..2]);
    let state = chord(state, SUPER, RESIZE_EVDEV_CODE);
    let state = chord(state, PLAIN, RIGHT_EVDEV_CODE);
    assert_eq!(rectangle_of(&state, 1), WIDER_LEFT);
    assert_eq!(rectangle_of(&state, 2), NARROWER_RIGHT);
    let state = chord(state, PLAIN, ESCAPE_EVDEV_CODE);
    assert_eq!(rectangle_of(&state, 1), LEFT_HALF);
    assert_eq!(rectangle_of(&state, 2), RIGHT_HALF);
    let state = chord(state, SUPER, RESIZE_EVDEV_CODE);
    let state = chord(state, PLAIN, RIGHT_EVDEV_CODE);
    let state = chord(state, PLAIN, RETURN_EVDEV_CODE);
    let state = migrate_state(state);
    assert_eq!(
        rectangle_of(&state, 1),
        WIDER_LEFT,
        "the border stays where Return left it"
    );
}

#[test]
fn a_tiled_window_let_go_over_another_trades_tiles_with_it() {
    let mut state = split_desktop(&FREE[..2]);
    state.pointer = pt(1500.0, 500.0);
    drop_tiled_window(&mut state, 1);
    let state = migrate_state(state);
    assert_eq!(rectangle_of(&state, 1), RIGHT_HALF);
    assert_eq!(rectangle_of(&state, 2), LEFT_HALF);
}

#[test]
fn each_display_has_its_own_tiles_and_a_removed_one_hands_them_on() {
    let state = split_desktop(&[FREE[0], BESIDE_LEFT_HALF]);
    assert_eq!(rectangle_of(&state, 1), FILLED);
    assert_eq!(rectangle_of(&state, 2), BESIDE_FILLED);
    let mut state = state;
    state.outputs.truncate(1);
    state.displays.truncate(1);
    let state = migrate_state(state);
    assert_eq!(rectangle_of(&state, 1), LEFT_HALF);
    assert_eq!(
        rectangle_of(&state, 2),
        RIGHT_HALF,
        "the window from the screen that left joins the one that stayed"
    );
}

#[test]
fn a_window_moved_to_a_free_desktop_stands_free_again() {
    let state = split_desktop(&FREE[..2]);
    let mut state = state;
    state.focused_window = Some(2);
    let state = chord(state, SUPER_SHIFT, DESKTOP_EVDEV_CODES[1]);
    assert_eq!(rectangle_of(&state, 1), FILLED);
    assert_eq!(rectangle_of(&state, 2), FREE[1]);
}

#[test]
fn the_bar_menu_opened_on_a_desktop_button_chooses_how_that_desktop_arranges_windows() {
    let mut state = migrate_state(windows_at(&FREE[..1]));
    let output = shell_outputs(&state)[0];
    let (_, button) = virtual_desktop_buttons(output, ORIGINAL_DESKTOP_COUNT)[1];
    state.pointer = pt(
        f64::from(button.x) + f64::from(button.width) / 2.0,
        f64::from(button.y) + f64::from(button.height) / 2.0,
    );
    open_bar_menu_at(&mut state, 0);
    let labels = bar_menu_items(&state)
        .into_iter()
        .filter_map(|item| match item {
            PanelItem::Check { label, checked, .. } => Some((label, checked)),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert!(labels.contains(&("Free windows on desktop 2".to_owned(), true)));
    assert!(labels.contains(&("Split windows on desktop 2".to_owned(), false)));
    activate_bar_menu(
        &mut state,
        BarMenuAction::Arrange {
            desktop: 1,
            arrangement: DesktopArrangement::Split,
        },
    );
    assert_eq!(desktop_arrangement(&state, 1), DesktopArrangement::Split);
    assert_eq!(
        desktop_arrangement(&state, 0),
        DesktopArrangement::Free,
        "the other desktops keep their own choice"
    );
}

fn scroll_desktop(rectangles: &[Rect]) -> DesktopState {
    toggle_split(toggle_split(windows_at(rectangles)))
}

fn shown(state: &DesktopState, id: u64) -> bool {
    state
        .windows
        .iter()
        .find(|window| window.id == id)
        .expect("no scrolling loses a window")
        .presentation
        .shown
}

#[test]
fn a_scrolling_desktop_lays_half_width_columns_and_hides_those_out_of_sight() {
    let state = scroll_desktop(&FREE[..3]);
    assert_eq!(desktop_arrangement(&state, 0), DesktopArrangement::Scroll);
    assert_eq!(rectangle_of(&state, 1), LEFT_HALF);
    assert_eq!(rectangle_of(&state, 2), RIGHT_HALF);
    assert!(shown(&state, 1) && shown(&state, 2));
    assert!(
        !shown(&state, 3),
        "a column beyond the screen is hidden rather than drawn on the next display"
    );
}

#[test]
fn moving_the_keyboard_along_the_strip_scrolls_the_view_by_columns() {
    let state = scroll_desktop(&FREE[..3]);
    let state = chord(state, SUPER_ALT, RIGHT_EVDEV_CODE);
    assert_eq!(state.focused_window, Some(2));
    assert_eq!(
        rectangle_of(&state, 1),
        LEFT_HALF,
        "a column in sight stays"
    );
    let state = chord(state, SUPER_ALT, RIGHT_EVDEV_CODE);
    assert_eq!(
        state.focused_window,
        Some(3),
        "the hidden column is reached"
    );
    assert_eq!(rectangle_of(&state, 2), LEFT_HALF);
    assert_eq!(rectangle_of(&state, 3), RIGHT_HALF);
    assert!(!shown(&state, 1) && shown(&state, 3));
    let state = chord(state, SUPER_ALT, LEFT_EVDEV_CODE);
    let state = chord(state, SUPER_ALT, LEFT_EVDEV_CODE);
    assert_eq!(state.focused_window, Some(1));
    assert_eq!(rectangle_of(&state, 1), LEFT_HALF);
    assert!(!shown(&state, 3));
}

#[test]
fn super_r_steps_a_column_through_its_widths_and_escape_gives_it_back() {
    let state = scroll_desktop(&FREE[..2]);
    let state = chord(state, SUPER, RESIZE_EVDEV_CODE);
    let state = chord(state, PLAIN, RIGHT_EVDEV_CODE);
    assert_eq!(
        rectangle_of(&state, 1),
        rect(0, 0, 1280, 1046),
        "a half widens to two thirds"
    );
    assert!(!shown(&state, 2), "the next half no longer fits beside it");
    let state = chord(state, PLAIN, ESCAPE_EVDEV_CODE);
    assert_eq!(rectangle_of(&state, 1), LEFT_HALF);
    assert_eq!(rectangle_of(&state, 2), RIGHT_HALF);
    assert!(shown(&state, 2));
}

#[test]
fn super_ctrl_with_an_arrow_trades_columns() {
    let state = scroll_desktop(&FREE[..2]);
    let state = chord(state, SUPER_CTRL, RIGHT_EVDEV_CODE);
    assert_eq!(rectangle_of(&state, 1), RIGHT_HALF);
    assert_eq!(rectangle_of(&state, 2), LEFT_HALF);
}

#[test]
fn a_new_window_opens_in_a_column_beside_the_focused_one() {
    let mut state = scroll_desktop(&FREE[..2]);
    let mut opened = state.windows[0].clone();
    opened.id = 3;
    opened.rectangle = FREE[2];
    state.windows.push(opened);
    let state = migrate_state(state);
    assert_eq!(rectangle_of(&state, 1), LEFT_HALF);
    assert_eq!(rectangle_of(&state, 3), RIGHT_HALF);
    assert!(
        !shown(&state, 2),
        "the column it pushed along is out of sight"
    );
}

#[test]
fn leaving_scrolling_shows_every_window_where_it_stood_free() {
    let state = scroll_desktop(&FREE[..3]);
    let state = toggle_split(state);
    assert_eq!(desktop_arrangement(&state, 0), DesktopArrangement::Free);
    for (index, free) in FREE[..3].iter().enumerate() {
        let id = index as u64 + 1;
        assert_eq!(rectangle_of(&state, id), *free);
        assert!(shown(&state, id), "window {id} is on the screen again");
    }
}

fn maximized(state: &DesktopState, id: u64) -> bool {
    state
        .windows
        .iter()
        .find(|window| window.id == id)
        .expect("no arrangement loses a window")
        .presentation
        .maximized
}

#[test]
fn cycling_through_every_arrangement_puts_maximized_snapped_and_free_windows_back_exactly() {
    let state = windows_at(&FREE[..3]);
    let mut state = chord(state, SUPER, UP_EVDEV_CODE);
    state.focused_window = Some(2);
    let mut state = chord(state, SUPER, LEFT_EVDEV_CODE);
    state.focused_window = Some(1);
    let before = state
        .windows
        .iter()
        .map(|window| (window.id, window.rectangle, window.presentation.maximized))
        .collect::<Vec<_>>();
    assert_eq!(rectangle_of(&state, 1), FILLED);
    assert_eq!(rectangle_of(&state, 2), LEFT_HALF);

    let state = toggle_split(toggle_split(toggle_split(state)));
    assert_eq!(desktop_arrangement(&state, 0), DesktopArrangement::Free);
    for (id, rectangle, was_maximized) in before {
        assert_eq!(
            rectangle_of(&state, id),
            rectangle,
            "window {id} is where it stood"
        );
        assert_eq!(
            maximized(&state, id),
            was_maximized,
            "window {id} fills what it filled"
        );
        assert!(shown(&state, id), "window {id} is on the screen");
    }
    let state = chord(state, SUPER, DOWN_EVDEV_CODE);
    assert_eq!(rectangle_of(&state, 1), FREE[0]);
    let mut state = state;
    state.focused_window = Some(2);
    let state = chord(state, SUPER, DOWN_EVDEV_CODE);
    assert_eq!(
        rectangle_of(&state, 2),
        BOTTOM_LEFT,
        "the half is still snapped, so Super+Down takes it to its bottom quarter"
    );
}

#[test]
fn halves_with_a_moved_divider_come_back_snapped_against_it() {
    let state = windows_at(&[LEFT_HALF, RIGHT_HALF]);
    let state = chord(state, SUPER, RESIZE_EVDEV_CODE);
    let state = chord(state, PLAIN, RIGHT_EVDEV_CODE);
    let state = chord(state, PLAIN, RETURN_EVDEV_CODE);
    assert_eq!(rectangle_of(&state, 1), WIDER_LEFT);
    let state = migrate_state(toggle_split(toggle_split(toggle_split(state))));
    assert_eq!(rectangle_of(&state, 1), WIDER_LEFT);
    assert_eq!(rectangle_of(&state, 2), NARROWER_RIGHT);
    let state = chord(state, SUPER, DOWN_EVDEV_CODE);
    assert_eq!(
        rectangle_of(&state, 1),
        rect(0, 523, 1120, 523),
        "the wider half is still snapped against the divider"
    );
}

#[test]
fn closed_windows_leave_the_free_standing_list_on_a_scrolling_desktop() {
    let mut state = scroll_desktop(&FREE[..2]);
    assert_eq!(desktop_arrangement(&state, 0), DesktopArrangement::Scroll);
    state.focused_window = Some(2);
    let mut state = chord(state, SUPER, TILE_EVDEV_CODE);
    assert!(
        generation_state(&state).floating.contains(&2),
        "Super+T puts window 2 on the scrolling desktop's free-standing list"
    );
    state.windows.retain(|window| window.id != 2);
    state.focused_window = Some(1);
    let state = migrate_state(state);
    assert!(
        !generation_state(&state).floating.contains(&2),
        "closing a free-standing window removes it from the scrolling desktop's floating list"
    );
    assert!(
        !generation_state(&state).tiled_from.contains_key(&2),
        "closing a window removes its saved free placement on a scrolling desktop"
    );
}
