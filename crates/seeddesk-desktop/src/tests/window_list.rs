fn grouped_desk() -> DesktopState {
    let mut state = desk_state();
    state.windows = [1, 2, 3]
        .into_iter()
        .map(|id| DesktopWindow {
            launch_context: 0,
            title: format!("Terminal window {id}"),
            ..window_at(id, TERMINAL_APPLICATION_ID)
        })
        .chain([DesktopWindow {
            launch_context: 0,
            title: "The one file manager".to_owned(),
            ..window_at(4, MUTATOR_APPLICATION_ID)
        }])
        .collect();
    state.focused_window = Some(1);
    migrate_state(state)
}

fn shown_windows(state: &DesktopState) -> Vec<u64> {
    state
        .windows
        .iter()
        .filter(|window| window.presentation.shown)
        .map(|window| window.id)
        .collect()
}

fn grouped_chip(state: &DesktopState) -> Rect {
    window_buttons(
        desk_shell(),
        &bar_entries(state),
        open_bar_chip(state, 0).as_ref(),
        false,
    )
    .into_iter()
    .find(|button| button.entry.windows.len() > 1)
    .expect("the fixture must carry a place standing for several windows")
    .rectangle
}

fn list_row(state: &DesktopState, window: u64) -> Rect {
    let (_, layout) = open_window_list(state).expect("an open chip lists its windows");
    layout
        .rows
        .iter()
        .find(|row| row.window == window)
        .unwrap_or_else(|| panic!("the list must carry a row for window {window}"))
        .rectangle
}

fn peeking_at(window: u64) -> DesktopState {
    let state = grouped_desk();
    let state = pointing_at(state.clone(), centre_of(grouped_chip(&state)));
    let row = list_row(&state, window);
    let peeked = pointing_at(state.clone(), centre_of(row));
    validate_migration(&state, &peeked)
        .expect("looking at one window must leave a desktop the broker accepts");
    peeked
}

#[test]
fn every_window_of_one_program_stands_behind_one_chip() {
    let state = grouped_desk();
    assert_eq!(
        listed_places(desk_shell(), &state),
        vec![vec![1, 2, 3], vec![4]],
        "one place per program, however many windows of it are open"
    );
    let mut grown = state.clone();
    grown.windows.push(window_at(5, TERMINAL_APPLICATION_ID));
    assert_eq!(
        listed_places(desk_shell(), &migrate_state(grown)),
        vec![vec![1, 2, 3, 5], vec![4]],
        "a new window of a program already on the strip joins its place"
    );
    let closed = without_window(&state, 1);
    assert_eq!(
        listed_places(desk_shell(), &closed),
        vec![vec![2, 3], vec![4]],
        "and the place stands wherever it stood while any window of it is left"
    );
}

#[test]
fn a_program_with_one_window_is_the_button_it_always_was() {
    let state = grouped_desk();
    let lone = window_button(&state, 4);
    assert_eq!(
        lone.width,
        window_button_mark_width(),
        "a chip standing for one window rests at exactly the width it always did"
    );
    let hovered = pointing_at(state.clone(), centre_of(lone));
    assert_eq!(
        open_window_list(&hovered),
        None,
        "one window is a chip that already says everything there is to say"
    );
    assert_eq!(
        owned_generation_state(&hovered).peek,
        None,
        "so nothing of the desktop is ever put away for it"
    );
    let (pressed, action) = press_in(hovered, lone);
    assert_eq!(action, DesktopAction::None);
    assert_eq!(
        pressed.focused_window,
        Some(4),
        "and a press on it switches to its window exactly as it always did"
    );
}

#[test]
fn a_chip_says_in_its_corner_how_many_windows_stand_behind_it() {
    let mut state = grouped_desk();
    let grouped = grouped_chip(&state);
    let lone = window_button(&state, 4);
    refresh_scene(&mut state);
    let badges = |chip: Rect| {
        state
            .scene
            .iter()
            .filter(|element| element.rgba == window_count_rgba() && element.rectangle.fits(chip))
            .count()
    };
    assert_eq!(
        badges(grouped),
        1,
        "a chip standing for several windows carries one count"
    );
    assert_eq!(
        badges(lone),
        0,
        "and a chip standing for one carries none: there is nothing to count"
    );
    let plate = state
        .scene
        .iter()
        .find(|element| element.rgba == window_count_rgba())
        .expect("the count must be drawn")
        .rectangle;
    let corner = rect(grouped.x, grouped.y, grouped.width / 2, grouped.height / 2);
    assert!(
        plate.fits(grouped) && plate.intersects(corner),
        "the count stands in the chip's own top-left corner: {plate:?}"
    );
}

#[test]
fn opening_a_grouped_chip_lists_its_windows_above_it() {
    let state = grouped_desk();
    let chip = grouped_chip(&state);
    let state = pointing_at(state, centre_of(chip));
    let (output, layout) = open_window_list(&state).expect("an open chip lists its windows");
    assert_eq!(output, 0);
    assert_eq!(
        layout
            .rows
            .iter()
            .map(|row| (row.window, row.title.to_string()))
            .collect::<Vec<_>>(),
        vec![
            (1, "Terminal window 1".to_owned()),
            (2, "Terminal window 2".to_owned()),
            (3, "Terminal window 3".to_owned()),
        ],
        "one row per window of the program, in the order the strip lists them, \
         each carrying the name its own client gave it"
    );
    let bar = bar_rect(shell(desk_output()));
    assert_eq!(
        layout.panel.bottom(),
        bar.y,
        "the list rests on the bar and rises off the chip's own top edge"
    );
    assert_eq!(layout.panel.x, chip.x);
    assert!(
        rectangle_fits(layout.panel, desk_output()),
        "and stands wholly on the screen: {:?}",
        layout.panel
    );
    for row in &layout.rows {
        assert!(rectangle_fits(row.rectangle, layout.panel));
    }
    for pair in layout.rows.windows(2) {
        assert_eq!(
            pair[0].rectangle.bottom(),
            pair[1].rectangle.y,
            "the rows stand one on the next, so the pointer crosses no gap"
        );
    }
}

#[test]
fn reaching_up_off_a_chip_into_its_list_keeps_that_list_open() {
    let state = grouped_desk();
    let chip = grouped_chip(&state);
    let mut state = pointing_at(state, centre_of(chip));
    let opened = open_bar_chip(&state, 0).expect("the pointer opens the chip it is on");
    let (_, layout) = open_window_list(&state).expect("an open chip lists its windows");
    let column = f64::from(chip.x + chip.width / 2);
    // A pixel at a time from inside the chip to inside the topmost row, so
    // a chip closing for even one row of the bar between them is a chip
    // this catches closing — and it would take the list with it.
    for y in (layout.rows[0].rectangle.y..chip.bottom()).rev() {
        state = pointing_at(state, pt(column, f64::from(y)));
        assert_eq!(
            open_bar_chip(&state, 0),
            Some(opened.clone()),
            "the chip must stay open at y={y}, all the way up into its own list"
        );
    }
    let aside = pointing_at(
        state,
        pt(
            f64::from(layout.panel.right() + 1),
            f64::from(layout.panel.y),
        ),
    );
    assert_eq!(
        open_bar_chip(&aside, 0),
        None,
        "and closes as soon as the pointer is on neither the list nor the strip"
    );
}

#[test]
fn resting_on_a_row_leaves_that_window_alone_on_the_desktop() {
    let before = grouped_desk();
    let state = peeking_at(2);
    assert_eq!(
        owned_generation_state(&state).peek.map(|peek| peek.window),
        Some(2),
        "the row under the pointer is the window being looked at"
    );
    for window in [1, 3, 4] {
        assert!(
            !presentation(&state, window).shown,
            "every other window of the desktop goes, not just the program's own"
        );
    }
    assert!(presentation(&state, 2).shown);
    assert_eq!(
        state.focused_window, None,
        "looking at a window is not switching to it, and nothing nobody can see may type"
    );
    assert_eq!(
        window_order(&state),
        window_order(&before),
        "and nothing is restacked: a peek moves no window at all"
    );
}

#[test]
fn leaving_the_list_gives_the_desktop_back_exactly_as_it_was_found() {
    let mut state = grouped_desk();
    state = window_request(state, 3, WindowStateRequest::Minimize);
    assert!(!presentation(&state, 3).shown);
    let before = state.clone();
    let chip = grouped_chip(&state);
    let state = pointing_at(state, centre_of(chip));
    let (_, layout) = open_window_list(&state).expect("an open chip lists its windows");
    let row = |window: u64| {
        centre_of(
            layout
                .rows
                .iter()
                .find(|row| row.window == window)
                .expect("every window of the place has a row")
                .rectangle,
        )
    };
    let looking = pointing_at(state.clone(), row(3));
    assert_eq!(
        shown_windows(&looking),
        vec![3],
        "a window that was put away is shown while it is being looked at"
    );
    let moved = pointing_at(looking, row(1));
    assert_eq!(
        shown_windows(&moved),
        vec![1],
        "moving to the next row moves what the desktop is showing with it"
    );
    let left = pointing_at(moved, Point { x: 40.0, y: 40.0 });
    assert_eq!(
        owned_generation_state(&left).peek,
        None,
        "the pointer leaving the list ends the look"
    );
    assert_eq!(
        left.windows
            .iter()
            .map(|window| (window.id, window.presentation.shown))
            .collect::<Vec<_>>(),
        before
            .windows
            .iter()
            .map(|window| (window.id, window.presentation.shown))
            .collect::<Vec<_>>(),
        "a window put away before the pointer arrived is put away again, and \
         one that was on the screen is back on it"
    );
    assert_eq!(
        left.focused_window, before.focused_window,
        "and the keyboard goes back to the window that had it"
    );
}

#[test]
fn pressing_a_row_switches_to_its_window_and_closes_the_list() {
    let state = peeking_at(3);
    let (_, layout) = open_window_list(&state).expect("a peek stands under an open list");
    let row = layout
        .rows
        .iter()
        .find(|row| row.window == 3)
        .expect("the row being looked at")
        .rectangle;
    let (pressed, action) = press_in(state.clone(), row);
    assert_eq!(action, DesktopAction::None);
    assert_eq!(
        pressed.focused_window,
        Some(3),
        "the press switches to the window its row named"
    );
    assert_eq!(
        window_order(&pressed).last().copied(),
        Some(3),
        "and raises it above every other one, exactly as a press on a chip does"
    );
    assert!(
        pressed
            .windows
            .iter()
            .all(|window| window.presentation.shown),
        "every window the look had put away comes back with the press"
    );
    assert_eq!(
        owned_generation_state(&pressed).peek,
        None,
        "nothing is left being looked at"
    );
    assert_eq!(
        open_bar_chip(&pressed, 0),
        None,
        "and the list closes rather than putting the desktop away again \
         under a pointer that has just chosen a window"
    );
    validate_migration(&state, &pressed)
        .expect("switching out of a look must leave a desktop the broker accepts");
}

#[test]
fn window_list_rows_above_start_switch_windows_without_working_start() {
    for window in [1, 2, 3] {
        let state = tap_super(grouped_desk());
        let chip = grouped_chip(&state);
        let state = pointing_at(state, centre_of(chip));
        let row = list_row(&state, window);
        let state = pointing_at(state, centre_of(row));
        let (_, output) = open_menu_output(&state).expect("Start must remain open under the list");
        assert!(menu_panel_rect(output).contains(centre_of(row)));
        assert_eq!(shown_windows(&state), vec![window]);

        let (pressed, action) = press_in(state.clone(), row);
        assert_eq!(
            action,
            DesktopAction::None,
            "the hidden Start control must do nothing"
        );
        assert_eq!(pressed.focused_window, Some(window));
        assert_eq!(window_order(&pressed).last().copied(), Some(window));
        assert!(pressed
            .windows
            .iter()
            .all(|window| window.presentation.shown));
        assert!(owned_generation_state(&pressed).peek.is_none());
        assert!(open_window_list(&pressed).is_none());
        assert!(open_menu_output(&pressed).is_none());
        validate_migration(&state, &pressed).expect("choosing a window over Start must migrate");
    }
}

#[test]
fn window_list_padding_above_start_closes_the_list_without_working_start() {
    let state = tap_super(peeking_at(3));
    let (_, layout) = open_window_list(&state).expect("the list must remain above Start");
    let padding = rect(layout.panel.x, layout.panel.y, 1, 1);
    let state = pointing_at(state, centre_of(padding));
    let (_, output) = open_menu_output(&state).expect("Start must remain under the list");
    assert!(menu_panel_rect(output).contains(centre_of(padding)));
    assert!(layout
        .rows
        .iter()
        .all(|row| !row.rectangle.contains(centre_of(padding))));

    let (pressed, action) = press_in(state.clone(), padding);
    assert_eq!(action, DesktopAction::None);
    assert_eq!(
        pressed.focused_window,
        Some(1),
        "padding must restore the original focus"
    );
    assert_eq!(window_order(&pressed), window_order(&state));
    assert!(pressed
        .windows
        .iter()
        .all(|window| window.presentation.shown));
    assert!(owned_generation_state(&pressed).peek.is_none());
    assert!(open_window_list(&pressed).is_none());
    assert!(open_menu_output(&pressed).is_none());
    validate_migration(&state, &pressed).expect("dismissing a list over Start must migrate");
}

#[test]
fn a_generation_taking_over_mid_look_puts_every_window_back() {
    let state = peeking_at(2);
    assert_eq!(
        shown_windows(&state),
        vec![2],
        "the fixture must be looking at one window"
    );
    let response = handle_request(
        BrokerRequest::Restore {
            state: state.clone(),
            repository_catalog: None,
        },
        &DesktopPolicy::default(),
    );
    let restored = expect_restored(response);
    validate_migration(&state, &restored)
        .expect("taking over mid-look must migrate the desktop validly");
    // The pointer is still on the row, so the desktop taking over opens the
    // same list and looks at the same window — off its own reading of the
    // pointer rather than off a record it did not write.
    assert_eq!(
        owned_generation_state(&restored)
            .peek
            .map(|peek| peek.window),
        Some(2)
    );
    assert_eq!(
        restored
            .windows
            .iter()
            .filter(|window| !window.presentation.shown)
            .map(|window| window.id)
            .collect::<Vec<_>>(),
        vec![1, 3, 4]
    );
    let mut away = restored;
    away.pointer = Point { x: 40.0, y: 40.0 };
    let away = migrate_state(away);
    assert!(
        away.windows.iter().all(|window| window.presentation.shown),
        "and every window is back the moment the pointer is off the list"
    );
}

#[test]
fn a_chip_is_about_the_window_of_its_program_that_holds_the_keyboard() {
    let mut state = grouped_desk();
    state.focused_window = Some(2);
    let state = migrate_state(state);
    assert_eq!(
        window_buttons(desk_shell(), &bar_entries(&state), None, false)
            .into_iter()
            .find(|button| button.entry.windows.len() > 1)
            .expect("the place standing for several windows")
            .entry
            .window(),
        Some(2),
        "the chip is about the window of its program holding the keyboard"
    );
    let chip = grouped_chip(&state);
    let (stepped, action) = press_in(pointing_at(state, centre_of(chip)), chip);
    assert_eq!(action, DesktopAction::None);
    assert!(
        !presentation(&stepped, 2).shown,
        "so pressing the chip puts exactly that window away"
    );
    assert!(
        presentation(&stepped, 1).shown,
        "and leaves the one the strip happens to list first alone"
    );
}

/// The window a chip is about moves with the keyboard; the place it stands
/// in does not. A strip that reordered itself under a pointer that had just
/// clicked would move the next chip out from under it.
#[test]
fn the_place_a_chip_stands_in_outlives_the_window_it_is_about() {
    let state = grouped_desk();
    let chip = grouped_chip(&state);
    let hovered = pointing_at(state, centre_of(chip));
    let open = open_bar_chip(&hovered, 0).expect("the pointer opens the chip it is on");
    let places = listed_places(desk_shell(), &hovered);
    let standing = grouped_chip(&hovered);
    let (switched, _) = press_in(hovered.clone(), chip);
    assert_eq!(
        open_bar_chip(&switched, 0),
        Some(open),
        "the chip the pointer has open is the same chip it had open before"
    );
    assert_eq!(
        listed_places(desk_shell(), &switched),
        places,
        "and every place on the strip stands exactly where it stood"
    );
    assert_eq!(
        grouped_chip(&switched),
        standing,
        "so the chip itself has not moved out from under the pointer"
    );
}

#[test]
fn a_row_is_the_way_back_to_a_window_its_program_put_away() {
    let state = window_request(grouped_desk(), 2, WindowStateRequest::Minimize);
    assert!(
        !presentation(&state, 2).shown,
        "the fixture must put one window of the place away"
    );
    assert!(
        window_has_button(&state, 2),
        "a window standing behind another window's chip is still listed, \
         which is what makes putting it away allowed at all"
    );
    let chip = grouped_chip(&state);
    let state = pointing_at(state, centre_of(chip));
    let (_, layout) = open_window_list(&state).expect("an open chip lists its windows");
    let row = layout
        .rows
        .iter()
        .find(|row| row.window == 2)
        .expect("a window that is away is still one of the program's windows")
        .rectangle;
    let (pressed, _) = press_in(pointing_at(state, centre_of(row)), row);
    assert!(
        presentation(&pressed, 2).shown,
        "and pressing its row brings it back"
    );
    assert_eq!(pressed.focused_window, Some(2));
}

#[test]
fn a_window_opening_while_a_row_is_looked_at_takes_no_keyboard() {
    let state = peeking_at(2);
    let mut arriving = state.clone();
    arriving.windows.push(window_at(5, MUTATOR_APPLICATION_ID));
    // The broker hands the keyboard to a window the moment it exists, so
    // this is exactly the state a program starting mid-look arrives in.
    arriving.focused_window = Some(5);
    let opened = migrate_state(arriving.clone());
    validate_migration(&arriving, &opened)
        .expect("a window opening mid-look must leave a desktop the broker accepts");
    assert_eq!(
        shown_windows(&opened),
        vec![2],
        "a window that arrives while one is being looked at is put away with the rest"
    );
    assert_eq!(
        opened.focused_window, None,
        "and takes no keyboard, because nothing anybody can see holds one"
    );
    let away = pointing_at(opened, Point { x: 40.0, y: 40.0 });
    assert_eq!(
        shown_windows(&away),
        vec![1, 2, 3, 4, 5],
        "leaving the list leaves it on the screen with everything else"
    );
}

#[test]
fn looking_at_one_window_leaves_every_chip_on_the_strip_alone() {
    let mut state = peeking_at(2);
    let grouped = grouped_chip(&state);
    let lone = window_button(&state, 4);
    refresh_scene(&mut state);
    for (chip, what) in [
        (grouped, "the place being looked into"),
        (lone, "every other"),
    ] {
        assert!(
            state.scene.iter().any(|element| {
                element.rectangle == SceneRect::from_logical(chip)
                    && element.rgba != panel_inset_rgba()
            }),
            "{what} chip must not sink as though its windows had been put away"
        );
    }
}

fn chip_menu_open() -> (DesktopState, WindowMenuLayout) {
    let state = grouped_desk();
    let chip = grouped_chip(&state);
    let state = pointing_at(state, centre_of(chip));
    let (state, action) = right_press_in(state, chip);
    assert_eq!(action, DesktopAction::None);
    let layout = shown_menu(&state);
    (state, layout)
}

fn woken(state: DesktopState) -> (DesktopState, DesktopAction) {
    assert_eq!(
        state.wake_after_micros,
        Some(CHIP_CLOSE_WAKE_MICROS),
        "a desktop with asks still queued must be asking to be woken for them"
    );
    let response = answered_event(
        state,
        DesktopEvent::Wake {
            elapsed_micros: CHIP_CLOSE_WAKE_MICROS,
        },
    );
    let (state, action) = expect_updated(response);
    (state, action)
}

/// Multi-window chip menus omit single-window entries because the chip cannot disambiguate a
/// target; single-window actions live on the hover list rows.
#[test]
fn a_chip_standing_for_several_windows_opens_a_menu_about_all_of_them() {
    let state = grouped_desk();
    let chip = grouped_chip(&state);
    let state = pointing_at(state, centre_of(chip));
    assert!(open_window_list(&state).is_some());
    let before = state.clone();
    let (pressed, action) = right_press_in(state.clone(), chip);
    assert_eq!(action, DesktopAction::None);
    assert_eq!(
        window_menu_state(&pressed),
        Some(WindowMenu {
            output: 0,
            target: BarTarget::Window(1),
            at: None,
            whole_chip: true,
            scroll: None,
        }),
        "the menu is about the chip's own place rather than about one of \
         the windows standing in it"
    );
    assert_eq!(
        menu_labels(&shown_menu(&pressed)),
        [
            PIN_LABEL,
            RAISE_ALL_LABEL,
            MINIMIZE_ALL_LABEL,
            START_GROUP_LABEL,
            CLOSE_ALL_LABEL
        ],
        "every entry a chip's menu carries is about all of its windows"
    );
    assert_eq!(
        open_window_list(&pressed),
        None,
        "the list closes under the menu it opened, so the two never stand together"
    );
    validate_migration(&before, &pressed)
        .expect("opening a chip's menu must pass broker migration validation");
    let (closed, _) = right_press_in(pressed, chip);
    assert_eq!(window_menu_state(&closed), None);
    let lone = window_button(&state, 4);
    let (opened, _) = right_press_in(state, lone);
    assert_eq!(
        window_menu_state(&opened).map(|menu| (menu.target, menu.whole_chip)),
        Some((BarTarget::Window(4), false))
    );
}

#[test]
fn a_chip_menu_goes_away_with_the_pile_it_was_about() {
    let (state, _) = chip_menu_open();
    let closed = without_window(&without_window(&state, 2), 3);
    assert!(
        window_menu_state(&closed).is_some_and(|menu| menu.whole_chip),
        "the record of the menu is what the desktop is still carrying"
    );
    assert_eq!(
        open_window_menu(&closed),
        None,
        "and nothing stands for it, because its place holds one window now"
    );
}

/// Only one close ask can travel per response, so the click dispatches the first and wake-up round
/// trips drain the rest.
#[test]
fn closing_a_chip_asks_every_window_it_stands_for_in_turn() {
    let (state, layout) = chip_menu_open();
    let before = state.clone();
    let (state, action) = press_in(state, menu_row(&layout, CLOSE_ALL_LABEL));
    assert_eq!(
        action,
        DesktopAction::RequestWindow {
            window: 1,
            request: WindowRequest::Close,
        },
        "the press that picks the entry carries the first ask itself"
    );
    assert_eq!(
        window_menu_state(&state),
        None,
        "the menu closes with the press, as every menu of this shell does"
    );
    assert_eq!(
        owned_generation_state(&state).closing,
        VecDeque::from([2, 3]),
        "the rest wait in the order the strip listed them"
    );
    validate_migration(&before, &state)
        .expect("asking a program's windows to close must pass broker migration validation");
    assert_eq!(
        owned_generation_state(&migrate_state(state.clone())).closing,
        VecDeque::from([2, 3])
    );
    let (state, action) = woken(state);
    assert_eq!(
        action,
        DesktopAction::RequestWindow {
            window: 2,
            request: WindowRequest::Close,
        }
    );
    let (state, action) = woken(state);
    assert_eq!(
        action,
        DesktopAction::RequestWindow {
            window: 3,
            request: WindowRequest::Close,
        }
    );
    assert!(
        owned_generation_state(&state).closing.is_empty(),
        "and the queue is empty once every window has been asked"
    );
    assert_eq!(
        shown_windows(&state),
        vec![1, 2, 3, 4],
        "closing is an ask a client answers, so nothing here has closed"
    );
}

#[test]
fn a_queued_ask_for_a_window_that_has_gone_is_dropped() {
    let (state, layout) = chip_menu_open();
    let (state, _) = press_in(state, menu_row(&layout, CLOSE_ALL_LABEL));
    let state = without_window(&state, 2);
    let (state, action) = woken(state);
    assert_eq!(
        action,
        DesktopAction::RequestWindow {
            window: 3,
            request: WindowRequest::Close,
        },
        "the ask for the window that closed is skipped, not sent"
    );
    assert!(owned_generation_state(&state).closing.is_empty());
}

/// Appends new close asks without duplicating queued windows; tested on the queue directly because
/// bar-event round trips would drain the first pile before a second click arrived.
#[test]
fn a_second_close_all_joins_the_asks_still_queued() {
    let mut state = grouped_desk();
    let terminals = chip_entry(&state, &BarTarget::Window(1))
        .expect("the fixture carries a place standing for three windows");
    let files =
        chip_entry(&state, &BarTarget::Window(4)).expect("and one standing for a single window");
    assert_eq!(
        close_chip_windows(&mut state, &terminals),
        DesktopAction::RequestWindow {
            window: 1,
            request: WindowRequest::Close,
        }
    );
    assert_eq!(
        owned_generation_state(&state).closing,
        VecDeque::from([2, 3])
    );
    assert_eq!(
        close_chip_windows(&mut state, &files),
        DesktopAction::RequestWindow {
            window: 2,
            request: WindowRequest::Close,
        },
        "the asks still go out in the order they were made"
    );
    assert_eq!(
        owned_generation_state(&state).closing,
        VecDeque::from([3, 4]),
        "a second pile joins what is left rather than replacing it"
    );
    assert_eq!(
        close_chip_windows(&mut state, &files),
        DesktopAction::RequestWindow {
            window: 3,
            request: WindowRequest::Close,
        }
    );
    assert_eq!(
        owned_generation_state(&state).closing,
        VecDeque::from([4]),
        "and a window already queued is not queued a second time"
    );
}

#[test]
fn a_chip_menu_puts_every_window_of_its_program_away_and_brings_them_back() {
    let (state, layout) = chip_menu_open();
    let before = state.clone();
    let (away, action) = press_in(state, menu_row(&layout, MINIMIZE_ALL_LABEL));
    assert_eq!(action, DesktopAction::None);
    assert_eq!(
        shown_windows(&away),
        vec![4],
        "every window standing in that place is put away at once"
    );
    assert_eq!(
        away.focused_window,
        Some(4),
        "and the keyboard goes to what is left on the screen"
    );
    validate_migration(&before, &away)
        .expect("putting a program's windows away must pass broker migration validation");
    // The chip is still there while its windows are, which is the whole of
    // how they come back.
    let chip = grouped_chip(&away);
    let away = pointing_at(away, centre_of(chip));
    let (away, _) = right_press_in(away, chip);
    let layout = shown_menu(&away);
    assert_eq!(
        menu_labels(&layout),
        [
            PIN_LABEL,
            RAISE_ALL_LABEL,
            START_GROUP_LABEL,
            CLOSE_ALL_LABEL
        ],
        "a program with nothing left on the screen is not offered the way off it"
    );
    let (back, action) = press_in(away, menu_row(&layout, RAISE_ALL_LABEL));
    assert_eq!(action, DesktopAction::None);
    assert_eq!(
        shown_windows(&back),
        vec![4, 1, 2, 3],
        "they all come back, in the order the strip lists them, above \
         every window of another program"
    );
    assert_eq!(
        back.focused_window,
        Some(3),
        "and the one the chip itself is about ends on top holding the keyboard"
    );
}

#[test]
fn a_chip_menu_offers_the_standard_actions_its_installed_program_declares() {
    let state = grouped_desk();
    let application = program::Application {
        name: "Terminal".to_owned(),
        detail: String::new(),
        icon: String::new(),
        categories: Vec::new(),
        search: "terminal".to_owned(),
        command: vec!["/usr/bin/terminal".to_owned()],
        desktop_id: "terminal".to_owned(),
        dbus_name: None,
        terminal: false,
        directory: None,
        actions: vec![program::ApplicationAction {
            identifier: "new-window".to_owned(),
            name: "New Window".to_owned(),
            command: vec!["/usr/bin/terminal".to_owned(), "--window".to_owned()],
            desktop_id: "terminal".to_owned(),
            dbus_name: None,
            terminal: false,
            directory: None,
        }],
        exec: String::new(),
        mime_types: Vec::new(),
        takes_file: false,
        desktop_file: None,
        exec_arg: None,
        flatpak: None,
    };
    assert_eq!(
        compose_chip_menu_items(&state, &BarTarget::Window(1), Some(&application)),
        vec![
            WindowMenuItem::Row {
                action: WindowMenuAction::Application { index: 0 },
                label: "New Window".to_owned(),
            },
            WindowMenuItem::Separator,
            WindowMenuItem::Row {
                action: WindowMenuAction::Pin,
                label: PIN_LABEL.to_owned(),
            },
            WindowMenuItem::Row {
                action: WindowMenuAction::RaiseAll,
                label: RAISE_ALL_LABEL.to_owned(),
            },
            WindowMenuItem::Row {
                action: WindowMenuAction::MinimizeAll,
                label: MINIMIZE_ALL_LABEL.to_owned(),
            },
            WindowMenuItem::Check {
                action: WindowMenuAction::StartAllAutomatically,
                label: START_GROUP_LABEL.to_owned(),
                checked: false,
            },
            WindowMenuItem::Separator,
            WindowMenuItem::Row {
                action: WindowMenuAction::CloseAll,
                label: CLOSE_ALL_LABEL.to_owned(),
            },
        ]
    );
    assert!(
        compose_chip_menu_items(&state, &BarTarget::Window(4), Some(&application)).is_empty(),
        "a place standing for one window carries no menu about a pile"
    );
}

/// Secondary-clicking a list row opens that window's menu at the pointer: the hover list closes on
/// click, so anchoring to the bar would detach the menu from the chosen window.
#[test]
fn the_secondary_button_on_a_row_opens_that_windows_menu_at_the_pointer() {
    let state = peeking_at(3);
    let row = list_row(&state, 3);
    let press = centre_of(row);
    let before = state.clone();
    let (menu, action) = right_press_in(state, row);
    assert_eq!(action, DesktopAction::None);
    assert_eq!(
        window_menu_state(&menu).map(|menu| menu.target),
        Some(BarTarget::Window(3)),
        "the menu is about the window whose row was pressed, not the one \
         its chip stands for"
    );
    assert_eq!(
        open_window_list(&menu),
        None,
        "the list closes under the menu it opened, so the two never stand together"
    );
    assert_eq!(
        owned_generation_state(&menu).peek,
        None,
        "and nothing is left being looked at behind it"
    );
    assert_eq!(
        menu.focused_window,
        Some(1),
        "asking about a window is not switching to it, so the keyboard goes \
         back where the look found it"
    );
    let layout = shown_menu(&menu);
    let panel = layout.panel;
    let (x, y) = (pixel_at(press.x), pixel_at(press.y));
    assert!(
        (panel.x - x).abs() <= DESKTOP_MENU_OFFSET
            || (panel.right() - x).abs() <= DESKTOP_MENU_OFFSET,
        "the panel hangs off the press it was opened by: {panel:?} at {press:?}"
    );
    assert!(
        (panel.y - y).abs() <= DESKTOP_MENU_OFFSET
            || (panel.bottom() - y).abs() <= DESKTOP_MENU_OFFSET,
        "the panel hangs off the press it was opened by: {panel:?} at {press:?}"
    );
    assert_ne!(
        panel.bottom(),
        bar_rect(shell(desk_output())).y,
        "rather than resting on the bar the way a menu opened on a chip does"
    );
    validate_migration(&before, &menu)
        .expect("opening a window's menu from its row must migrate the desktop validly");
    let (_, closed) = press_in(menu, menu_row(&layout, "Close"));
    assert_eq!(
        closed,
        DesktopAction::RequestWindow {
            window: 3,
            request: WindowRequest::Close,
        },
        "so closing from it asks exactly that window's client to go"
    );
}

#[test]
fn dragging_a_place_carries_every_window_of_it() {
    let state = grouped_desk();
    assert_eq!(
        listed_places(desk_shell(), &state),
        vec![vec![1, 2, 3], vec![4]]
    );
    let start = centre_of(window_button(&state, 4));
    let over_the_place = centre_of(grouped_chip(&state));
    let (pressed, _) = pointer_down_at(state, start.x, start.y);
    let (dragged, _) = pointer_event(
        pressed,
        DesktopEvent::PointerMotion {
            position: over_the_place,
        },
    );
    assert_eq!(
        listed_places(desk_shell(), &dragged),
        vec![vec![4], vec![1, 2, 3]],
        "the place the pointer carried moves ahead of the one it was dropped on, \
         and the windows behind that one stay together"
    );
    let back = centre_of(grouped_chip(&dragged));
    let (dragged_back, _) = pointer_event(dragged, DesktopEvent::PointerMotion { position: back });
    assert_eq!(
        listed_places(desk_shell(), &dragged_back),
        vec![vec![1, 2, 3], vec![4]],
        "and carrying it back past the whole place puts it back after all of it"
    );
}

#[test]
fn bar_slots_grouped_rows_hold_wide_arrivals_and_end_a_missing_peek() {
    let mut state = peeking_at(2);
    let before = open_window_list(&state).unwrap().1;
    state.windows.push(DesktopWindow {
        title: "a much longer window title that widens the popup".repeat(4),
        ..window_at(5, TERMINAL_APPLICATION_ID)
    });
    state = without_window(&state, 1);
    let held = open_window_list(&state).unwrap().1;
    assert_eq!(held.panel, before.panel);
    assert_eq!(held.bridge, before.bridge);
    assert_eq!(
        held.rows
            .iter()
            .map(|row| (row.window, row.rectangle, row.title.clone()))
            .collect::<Vec<_>>(),
        before
            .rows
            .iter()
            .map(|row| (row.window, row.rectangle, row.title.clone()))
            .collect::<Vec<_>>()
    );
    assert!(
        !held
            .rows
            .iter()
            .find(|row| row.window == 1)
            .unwrap()
            .available
    );
    assert_eq!(generation_state(&state).peek.as_ref().unwrap().window, 2);
    state = without_window(&state, 2);
    assert!(generation_state(&state).peek.is_none());
    assert!(state
        .windows
        .iter()
        .filter(|window| window.mapped)
        .all(|window| window.presentation.shown));
    let held = open_window_list(&state).unwrap().1;
    assert!(
        !held
            .rows
            .iter()
            .find(|row| row.window == 2)
            .unwrap()
            .available
    );
    assert_eq!(
        handle_window_list_press(&mut state, 0, &held, PRIMARY_POINTER_BUTTON),
        DesktopAction::None
    );
    assert!(
        open_window_list(&state).is_some(),
        "an ended row consumes the press and retains the panel"
    );
    state = pointing_at(state, Point { x: 40.0, y: 40.0 });
    state = pointing_at(
        state.clone(),
        centre_of(displayed_window_buttons(&state, 0)[0].rectangle),
    );
    let live = open_window_list(&state).unwrap().1;
    assert_eq!(
        live.logical_rows
            .iter()
            .map(|row| row.window)
            .collect::<Vec<_>>(),
        vec![3, 5]
    );
}

#[test]
fn bar_slots_grouped_overflow_reaches_both_ends_with_one_visible_row() {
    let mut state = desk_state();
    state.outputs[0].height = bar_height() + window_list_row_height() + menu_padding() * 2;
    rehome_displays(&mut state);
    state.windows = (1..=64)
        .map(|id| DesktopWindow {
            title: format!("Window {id}"),
            ..window_at(id, TERMINAL_APPLICATION_ID)
        })
        .collect();
    state = migrate_state(state);
    state = pointing_at(
        state.clone(),
        centre_of(displayed_window_buttons(&state, 0)[0].rectangle),
    );
    let bottom = open_window_list(&state).unwrap().1;
    assert_eq!(bottom.logical_rows.len(), 64);
    assert!(
        bottom.rows.len() < 2,
        "a tiny output still has a usable popup"
    );
    assert_eq!(bottom.rows.last().unwrap().window, 64);
    assert!(bottom.viewport.scrollbar.is_some());
    assert!(rectangle_fits(bottom.panel, state.outputs[0]));
    state.pointer = centre_of(bottom.rows[0].rectangle);
    assert!(scroll_panel_menus(&mut state, -100.0));
    let top = open_window_list(&state).unwrap().1;
    assert_eq!(top.viewport.offset, 0);
    assert_eq!(top.rows[0].window, 1);
    refresh_scene(&mut state);
    let (state, _, consumed) = ring_key(state, super_b(), FOCUS_BAR_EVDEV_CODE);
    assert!(consumed);
    let (mut state, _, _) = ring_key(state, MOD_NONE, END_EVDEV_CODE);
    assert_eq!(generation_state(&state).window_list_selected, Some(64));
    assert!(open_window_list(&state)
        .unwrap()
        .1
        .rows
        .iter()
        .any(|row| row.window == 64));
    state = ring_key(state, MOD_NONE, HOME_EVDEV_CODE).0;
    assert_eq!(generation_state(&state).window_list_selected, Some(1));
    assert!(open_window_list(&state)
        .unwrap()
        .1
        .rows
        .iter()
        .any(|row| row.window == 1));
    state = ring_key(state, MOD_NONE, RETURN_EVDEV_CODE).0;
    state = ring_release(state, RETURN_EVDEV_CODE).0;
    assert_eq!(state.focused_window, Some(1));
    assert!(open_window_list(&state).is_none());
}
