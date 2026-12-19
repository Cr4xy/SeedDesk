fn desk_strip() -> Rect {
    window_strip(desk_shell()).expect("a full width bar carries a window strip")
}

fn window_button(state: &DesktopState, window: u64) -> Rect {
    displayed_window_buttons(state, 0)
        .into_iter()
        .find(|button| button.entry.window() == Some(window))
        .unwrap_or_else(|| panic!("window {window} must carry a bar button"))
        .rectangle
}

fn pinned_button(state: &DesktopState, program: &PinnedProgram) -> Rect {
    window_buttons(
        desk_shell(),
        &bar_entries(state),
        open_bar_chip(state, 0).as_ref(),
        false,
    )
    .into_iter()
    .find(|button| {
        button.entry.windows.is_empty() && button.entry.slot == BarTarget::Pinned(program.clone())
    })
    .unwrap_or_else(|| panic!("{program:?} must carry a bar button"))
    .rectangle
}

fn listed_buttons(output: ShellOutput, state: &DesktopState) -> Vec<Option<u64>> {
    // What a strip carries is the same question whatever it has open, so
    // the resting strip is the one that answers it.
    window_buttons(output, &bar_entries(state), None, false)
        .into_iter()
        .map(|button| button.entry.window())
        .collect()
}

fn listed_windows(output: ShellOutput, state: &DesktopState) -> Vec<u64> {
    listed_buttons(output, state)
        .into_iter()
        .flatten()
        .collect()
}

fn listed_places(output: ShellOutput, state: &DesktopState) -> Vec<Vec<u64>> {
    window_buttons(output, &bar_entries(state), None, false)
        .into_iter()
        .map(|button| button.entry.windows)
        .collect()
}

fn window_at(id: u64, application_id: &str) -> DesktopWindow {
    test_window(id, rect(0, 0, 400, 300)).with_app(application_id)
}

/// Windows of one app share a single strip place, so lone_window_at sets an undeclared
/// client_app_id (lone-program-{id}) to give each its own place while still resolving name and icon
/// from application_id.
fn lone_window_at(id: u64, application_id: &str) -> DesktopWindow {
    DesktopWindow {
        launch_context: 0,
        client_app_id: format!("lone-program-{id}"),
        ..window_at(id, application_id)
    }
}

#[test]
fn the_bar_carries_every_mapped_window_and_nothing_else() {
    let state = desk_state();
    assert!(
        state.windows.iter().any(|window| !window.mapped),
        "the fixture must offer an unmapped window to leave out"
    );
    assert!(
        state
            .windows
            .iter()
            .all(|window| window_program(window).is_none()),
        "the fixture's windows belong to no program the bar can name, so each \
         of them stands in a place of its own"
    );
    assert_eq!(
        listed_places(desk_shell(), &state),
        vec![vec![1], vec![2]],
        "every mapped window is listed exactly once, and a window with nothing on screen not at all"
    );
}

#[test]
fn the_window_strip_stands_between_the_menu_button_and_the_status_area() {
    let output = desk_shell();
    let strip = desk_strip();
    let tray = bar_status(output)
        .tray
        .expect("a full width bar has a tray, the leftmost of its status boxes");
    assert!(rectangle_fits(strip, bar_rect(output)));
    assert_eq!(
        strip.x,
        virtual_desktop_controls_end(output) + window_button_gap()
    );
    assert_eq!(strip.right() + window_button_gap(), tray.x);
    let state = desk_state();
    let buttons = window_buttons(
        output,
        &bar_entries(&state),
        open_bar_chip(&state, 0).as_ref(),
        false,
    );
    for button in &buttons {
        assert!(
            rectangle_fits(button.rectangle, strip),
            "button {:?} must stay inside the strip",
            button.rectangle
        );
        assert_eq!(
            button.rectangle.width,
            window_button_mark_width(),
            "a chip nobody is pointing at is its mark and nothing else"
        );
        assert!(
            !button.open,
            "a pointer nowhere near the strip opens no chip on it"
        );
    }
    for pair in buttons.windows(2) {
        assert_eq!(
            pair[0].rectangle.right() + window_button_gap(),
            pair[1].rectangle.x,
            "buttons must stand apart instead of overlapping"
        );
    }
}

#[test]
fn every_window_button_hovers_and_clicks_at_the_bars_bottom_edge() {
    let state = desk_state();
    let output = desk_shell();
    let bar = bar_rect(output);
    let buttons = window_buttons(output, &bar_entries(&state), None, false);
    assert!(!buttons.is_empty(), "the fixture must carry window buttons");
    for button in &buttons {
        assert_eq!(
            button.rectangle.bottom(),
            bar.bottom() - window_button_margin(),
            "the drawn chip fills the strip down to the bar's bottom inset"
        );
        assert_eq!(
            button.hitbox().y,
            button.rectangle.y,
            "the bare margin above a chip remains outside its target"
        );
        assert_eq!(
            button.hitbox().bottom(),
            bar.bottom(),
            "the target must continue through the bottom inset to the screen edge"
        );
    }

    let button = buttons
        .iter()
        .find(|button| button.entry.window() == Some(2))
        .expect("the unfocused window must carry a button");
    let target = button.entry.menu_target();
    let edge = pt(
        f64::from(button.rectangle.x + button.rectangle.width / 2),
        f64::from(bar.bottom()) - 0.25,
    );
    assert!(
        !button.rectangle.contains(edge) && button.hitbox().contains(edge),
        "the fixture must aim below the drawing but inside its extended target"
    );

    let hovered = pointing_at(state.clone(), edge);
    assert_eq!(
        open_bar_chip(&hovered, 0),
        Some(target),
        "the bottommost part of the bar must hover the chip above it"
    );
    let hovered_button = window_buttons(
        output,
        &bar_entries(&hovered),
        open_bar_chip(&hovered, 0).as_ref(),
        false,
    )
    .into_iter()
    .find(|button| button.entry.window() == Some(2))
    .expect("the hovered window must keep its button");
    assert!(hovered_button.open && hovered_button.hitbox().contains(edge));
    let inspection = shell_hierarchy_at(&hovered, edge);
    let leaf = inspection
        .nodes
        .last()
        .expect("the button must be the deepest shell control at the edge");
    assert_eq!(leaf.role, "window_button");
    assert_eq!(leaf.region, WidgetRegion::logical(hovered_button.hitbox()));

    let (clicked, action) = press_at(state, edge.x, edge.y);
    assert_eq!(action, DesktopAction::None);
    assert_eq!(
        clicked.focused_window,
        Some(2),
        "a click against the bottom edge must switch to that button's window"
    );
}

fn four_window_desk() -> DesktopState {
    let mut state = desk_state();
    state.windows = (1..=4)
        .map(|id| lone_window_at(id, MUTATOR_APPLICATION_ID))
        .collect();
    state.focused_window = Some(1);
    migrate_state(state)
}

fn pointing_at(state: DesktopState, pointer: Point) -> DesktopState {
    drag_event(state, DesktopEvent::PointerMotion { position: pointer })
}

#[test]
fn the_chip_under_the_pointer_opens_and_carries_the_ones_after_it_along() {
    let output = desk_shell();
    let strip = desk_strip();
    let state = four_window_desk();
    let listed = bar_entries(&state);
    let resting = window_buttons(output, &listed, open_bar_chip(&state, 0).as_ref(), false);
    assert_eq!(resting.len(), 4, "the fixture must fill four places");
    for opened in 0..resting.len() {
        let pointer = centre_of(resting[opened].rectangle);
        let state = pointing_at(state.clone(), pointer);
        let buttons = window_buttons(output, &listed, open_bar_chip(&state, 0).as_ref(), false);
        let chip = &buttons[opened];
        let grew = chip.rectangle.width - window_button_mark_width();
        assert_eq!(
            buttons
                .iter()
                .map(|button| button.rectangle.x)
                .collect::<Vec<_>>(),
            resting
                .iter()
                .enumerate()
                .map(|(index, button)| button.rectangle.x + if index > opened { grew } else { 0 })
                .collect::<Vec<_>>(),
            "the chips after the open one move over by exactly what it grew, \
             and the ones before it do not move at all"
        );
        for pair in buttons.windows(2) {
            assert_eq!(
                pair[0].rectangle.right() + window_button_gap(),
                pair[1].rectangle.x,
                "an open chip hides no neighbour: chips stand apart, never over"
            );
        }
        assert_eq!(
            buttons.iter().map(|button| button.open).collect::<Vec<_>>(),
            (0..buttons.len())
                .map(|index| index == opened)
                .collect::<Vec<_>>(),
            "exactly the chip the pointer stands on is open"
        );
        assert!(rectangle_fits(chip.rectangle, strip));
        assert!(
            rectangle_fits(
                buttons.last().expect("the strip lists chips").rectangle,
                strip
            ),
            "what the open chip pushed along stays on the strip"
        );
        assert_eq!(
            chip.rectangle.width,
            window_button_width(),
            "a strip with room to spare opens a chip to the full width"
        );
        assert!(
            chip.rectangle.contains(pointer),
            "the open chip is the one the pointer is inside of"
        );
        assert_eq!(
            window_button_content(chip).label,
            &*chip.entry.label,
            "an open chip says the whole name it opened for"
        );
        for closed in buttons.iter().filter(|button| !button.open) {
            assert_eq!(
                window_button_content(closed).label,
                "",
                "a resting chip carries no name at all"
            );
        }
    }
}

#[test]
fn walking_the_strip_hands_every_chip_to_the_pointer_in_turn() {
    let output = desk_shell();
    let strip = desk_strip();
    let mut state = four_window_desk();
    let listed = bar_entries(&state);
    let chips = listed.iter().map(BarEntry::menu_target).collect::<Vec<_>>();
    let resting = window_buttons(output, &listed, None, false);
    let row = f64::from(strip.y + strip.height / 2);
    let mut walked = Vec::new();
    // A pixel at a time across the whole strip, so a chip closing for even
    // one column of one gap is a chip this catches closing.
    for x in strip.x..strip.right() {
        let pointer = pt(f64::from(x), row);
        state = pointing_at(state, pointer);
        let open = open_bar_chip(&state, 0);
        if walked.last() != Some(&open) {
            walked.push(open.clone());
        }
        let inside = window_buttons(output, &listed, open.as_ref(), false)
            .into_iter()
            .filter(|button| button.rectangle.contains(pointer))
            .map(|button| button.entry.menu_target())
            .collect::<Vec<_>>();
        match inside.as_slice() {
            [] => {}
            [chip] => assert_eq!(
                Some(chip),
                open.as_ref(),
                "at {x} the chip the pointer is inside of must be the open one"
            ),
            inside => panic!("at {x} the pointer is inside {} chips", inside.len()),
        }
    }
    let mut expected = chips.into_iter().map(Some).collect::<Vec<_>>();
    expected.push(None);
    assert_eq!(
        walked, expected,
        "crossing the strip opens each chip once and in turn, closes none \
         of them in the gaps between them, and lets the last one go on the \
         bare strip past it"
    );
    assert!(
        resting
            .last()
            .expect("the fixture lists chips")
            .rectangle
            .right()
            < strip.right(),
        "the walk must run out past the last chip's resting place"
    );
    let above = pointing_at(state, pt(f64::from(strip.x), f64::from(strip.y) - 1.0));
    assert_eq!(
        open_bar_chip(&above, 0),
        None,
        "the bar above the strip closes whatever the strip had open"
    );
}

#[test]
fn only_the_bar_the_pointer_is_on_opens_one_of_its_chips() {
    let state = two_desk_state();
    let outputs = shell_outputs(&state);
    assert_eq!(outputs.len(), 2, "the fixture must carry two bars");
    let listed = bar_entries(&state);
    let chip = window_buttons(outputs[0], &listed, None, false)
        .first()
        .expect("both bars list the desk's windows")
        .rectangle;
    let state = pointing_at(state, centre_of(chip));
    assert_eq!(
        open_bar_chip(&state, 0),
        Some(listed[0].menu_target()),
        "the bar under the pointer opens the chip it is on"
    );
    assert_eq!(
        open_bar_chip(&state, 1),
        None,
        "and the other display's bar, which nobody is pointing at, opens none"
    );
    assert!(
        window_buttons(
            outputs[1],
            &listed,
            open_bar_chip(&state, 1).as_ref(),
            false
        )
        .iter()
        .all(|button| !button.open && button.rectangle.width == window_button_mark_width()),
        "every bar lists the same windows, but a name belongs to the one \
         strip a person is reading"
    );
}

#[test]
fn a_chip_pushed_aside_by_a_name_answers_a_press_where_it_is_drawn() {
    let output = desk_shell();
    let state = four_window_desk();
    let listed = bar_entries(&state);
    let first = window_buttons(output, &listed, None, false)[0].rectangle;
    let state = pointing_at(state, centre_of(first));
    let pushed =
        window_buttons(output, &listed, open_bar_chip(&state, 0).as_ref(), false)[1].rectangle;
    assert!(
        pushed.x > window_buttons(output, &listed, None, false)[1].rectangle.x,
        "the fixture must have pushed the second chip along"
    );
    let (pressed, action) = press_in(state, pushed);
    assert_eq!(action, DesktopAction::None);
    assert_eq!(
        pressed.focused_window,
        listed[1].window(),
        "a press lands on the chip it looks like it lands on, even after \
         another chip's name moved that chip over"
    );
}

#[test]
fn a_bar_with_no_status_area_carries_no_window_strip() {
    let narrow = rect(
        0,
        0,
        menu_button_width() + 2 * clock_margin() + clock_box_width() - 1,
        600,
    );
    assert!(fits_bar(narrow));
    let status = bar_status(shell(narrow));
    assert!(status.tray.is_none() && status.clock.is_none());
    assert!(window_strip(shell(narrow)).is_none());
    let state = desk_state();
    assert!(window_buttons(
        shell(narrow),
        &bar_entries(&state),
        open_bar_chip(&state, 0).as_ref(),
        false
    )
    .is_empty());
}

#[test]
fn a_window_button_press_focuses_and_raises_its_window() {
    let state = desk_state();
    assert_eq!(window_order(&state), vec![1, 2, 3]);
    assert_eq!(state.focused_window, Some(1));
    let (state, action) = press_in(state.clone(), window_button(&state, 2));
    assert_eq!(action, DesktopAction::None);
    assert_eq!(state.focused_window, Some(2));
    assert_eq!(
        window_order(&state),
        vec![1, 3, 2],
        "the pressed window must rise above every other one"
    );
    let (state, _) = press_in(state.clone(), window_button(&state, 1));
    assert_eq!(state.focused_window, Some(1));
    assert_eq!(window_order(&state), vec![3, 2, 1]);
}

#[test]
fn the_focused_windows_own_button_steps_it_down_instead_of_switching_to_it() {
    let state = desk_state();
    let (state, _) = press_in(state.clone(), window_button(&state, 2));
    let floating = window_rectangle(&state, 2);
    let state = window_request(state, 2, WindowStateRequest::Maximize);
    assert_eq!(window_rectangle(&state, 2), desk_area());
    let before = state.clone();
    let (state, action) = press_in(state.clone(), window_button(&state, 2));
    assert_eq!(action, DesktopAction::None);
    assert!(
        !presentation(&state, 2).maximized,
        "the first press must hand the screen back"
    );
    assert_eq!(
        window_rectangle(&state, 2),
        floating,
        "the window stands free again at the rectangle it was maximized from"
    );
    assert!(
        presentation(&state, 2).shown && state.focused_window == Some(2),
        "letting the screen go is not putting the window away, and it keeps the keyboard"
    );
    validate_migration(&before, &state)
        .expect("stepping a window down must pass broker migration validation");
    let before = state.clone();
    let (state, action) = press_in(state.clone(), window_button(&state, 2));
    assert_eq!(action, DesktopAction::None);
    assert!(
        !presentation(&state, 2).shown,
        "a window already standing free is put away by the second press"
    );
    assert_eq!(
        state.focused_window,
        Some(1),
        "the keyboard moves to the topmost window still on screen"
    );
    validate_migration(&before, &state)
        .expect("putting a window away must pass broker migration validation");
    // The same button is the whole of the way back, and the window it
    // brings back is standing free rather than filling the screen again.
    let (state, _) = press_in(state.clone(), window_button(&state, 2));
    assert!(presentation(&state, 2).shown);
    assert_eq!(state.focused_window, Some(2));
    assert_eq!(window_rectangle(&state, 2), floating);
}

#[test]
fn a_window_button_press_switches_to_every_window_but_the_focused_one() {
    let state = window_request(desk_state(), 2, WindowStateRequest::Maximize);
    let filled = window_rectangle(&state, 2);
    assert_eq!(state.focused_window, Some(1));
    let (state, _) = press_in(state.clone(), window_button(&state, 2));
    assert_eq!(state.focused_window, Some(2));
    assert!(
        presentation(&state, 2).maximized && window_rectangle(&state, 2) == filled,
        "switching to a maximized window leaves it filling the screen"
    );
    let state = window_request(state, 1, WindowStateRequest::Minimize);
    assert!(!presentation(&state, 1).shown);
    let (state, _) = press_in(state.clone(), window_button(&state, 1));
    assert!(
        presentation(&state, 1).shown && state.focused_window == Some(1),
        "a window that is away comes back through its button rather than staying away"
    );
}

#[test]
fn a_window_button_press_puts_the_open_shell_surfaces_away() {
    let state = open_settings_panel(open_desk_menu(desk_state()));
    let (state, action) = press_in(state.clone(), window_button(&state, 2));
    assert_eq!(action, DesktopAction::None);
    assert_eq!(state.focused_window, Some(2));
    assert!(open_menu_output(&state).is_none(), "the menu must close");
    assert!(
        settings_state(&state).is_none(),
        "the display settings must close like they do for any press outside them"
    );
}

#[test]
fn window_buttons_keep_their_place_through_every_restack() {
    let state = desk_state();
    let places = window_buttons(desk_shell(), &bar_entries(&state), None, false)
        .into_iter()
        .map(|button| (button.entry.window(), button.rectangle))
        .collect::<Vec<_>>();
    let (raised, _) = press_in(state.clone(), window_button(&state, 2));
    assert_ne!(
        window_order(&raised),
        window_order(&state),
        "the press must have restacked the windows"
    );
    assert_eq!(
        window_buttons(desk_shell(), &bar_entries(&raised), None, false)
            .into_iter()
            .map(|button| (button.entry.window(), button.rectangle))
            .collect::<Vec<_>>(),
        places,
        "the strip keeps its own order, so no click may move a button out from under the pointer"
    );
}

#[test]
fn dragging_a_window_button_swaps_it_into_the_slot_under_the_pointer() {
    let state = desk_state();
    assert_eq!(listed_windows(desk_shell(), &state), vec![1, 2]);
    // Window 1 is the one being typed into, whose button answers a press by
    // stepping it down rather than by switching to it, so the chip this
    // drag carries is window 2's.
    let start = centre_of(window_button(&state, 2));
    let over_one = centre_of(window_button(&state, 1));
    let (pressed, action) = pointer_down_at(state, start.x, start.y);
    assert_eq!(action, DesktopAction::None);
    assert_eq!(
        bar_button_drag_state(&pressed),
        Some(BarButtonDrag {
            slot: BarTarget::Window(2),
            button: RESIZE_BUTTON,
            output: 0,
        }),
        "a primary press on a chip arms the strip reorder"
    );
    assert_eq!(
        pressed.focused_window,
        Some(1),
        "arming a button does not activate it before release"
    );
    let (dragged, _) = pointer_event(pressed, DesktopEvent::PointerMotion { position: over_one });
    assert_eq!(
        listed_windows(desk_shell(), &dragged),
        vec![2, 1],
        "the dragged chip takes the fixed slot under the pointer"
    );
    assert_eq!(
        window_buttons(desk_shell(), &bar_entries(&dragged), None, false)
            .into_iter()
            .map(|button| button.rectangle)
            .collect::<Vec<_>>(),
        window_buttons(desk_shell(), &bar_entries(&desk_state()), None, false)
            .into_iter()
            .map(|button| button.rectangle)
            .collect::<Vec<_>>(),
        "the strip's places stay put; only which window fills each one changes"
    );
    let (released, _) = pointer_event(dragged, pointer_up_event(RESIZE_BUTTON, over_one));
    assert!(bar_button_drag_state(&released).is_none());
    assert_eq!(
        listed_windows(desk_shell(), &released),
        vec![2, 1],
        "letting go keeps the order the drag chose"
    );
    assert_eq!(
        released.focused_window,
        Some(1),
        "a carry is not a click, so the chip under the pointer is not activated on release"
    );
}

#[test]
fn dragging_the_focused_windows_button_does_not_put_it_away() {
    let state = desk_state();
    let (state, _) = press_in(state.clone(), window_button(&state, 2));
    assert_eq!(state.focused_window, Some(2));
    assert!(presentation(&state, 2).shown);
    let start = centre_of(window_button(&state, 2));
    let over_one = centre_of(window_button(&state, 1));
    let (pressed, _) = pointer_down_at(state, start.x, start.y);
    let (dragged, _) = pointer_event(pressed, DesktopEvent::PointerMotion { position: over_one });
    let (released, _) = pointer_event(dragged, pointer_up_event(RESIZE_BUTTON, over_one));
    assert!(
        presentation(&released, 2).shown && released.focused_window == Some(2),
        "letting go after a reorder must not also step the carried window down"
    );
    assert_eq!(listed_windows(desk_shell(), &released), vec![2, 1]);
}

#[test]
fn holding_the_focused_windows_button_past_a_click_does_not_put_it_away() {
    let state = desk_state();
    let (state, _) = press_in(state.clone(), window_button(&state, 2));
    assert_eq!(state.focused_window, Some(2));
    let start = centre_of(window_button(&state, 2));
    let (pressed, _) = pointer_down_at(state, start.x, start.y);
    hold_bar_button_past_a_click();
    let (released, _) = pointer_event(pressed, pointer_up_event(RESIZE_BUTTON, start));
    assert!(
        presentation(&released, 2).shown && released.focused_window == Some(2),
        "a hold long enough to be a drag is not a click, even when the chip never moved"
    );
}

#[test]
fn a_reordered_strip_survives_a_reload_and_a_new_window_joins_at_the_end() {
    let state = desk_state();
    let start = centre_of(window_button(&state, 2));
    let over_one = centre_of(window_button(&state, 1));
    let (state, _) = pointer_down_at(state, start.x, start.y);
    let (state, _) = pointer_event(state, DesktopEvent::PointerMotion { position: over_one });
    let (state, _) = pointer_event(state, pointer_up_event(RESIZE_BUTTON, over_one));
    assert_eq!(listed_windows(desk_shell(), &state), vec![2, 1]);
    let reloaded = migrate_state(state.clone());
    assert_eq!(
        listed_windows(desk_shell(), &reloaded),
        vec![2, 1],
        "the remembered strip order crosses a generation migration"
    );
    let mut grown = reloaded;
    grown.windows.push(window_at(4, TERMINAL_APPLICATION_ID));
    let grown = migrate_state(grown);
    assert_eq!(
        listed_windows(desk_shell(), &grown),
        vec![2, 1, 4],
        "a window the user has not dragged yet joins after the ones they placed"
    );
}

#[test]
fn bar_slots_scroll_independently_and_reveal_the_full_keyboard_order() {
    let mut state = two_desk_state();
    state.outputs[1].width = 800;
    rehome_displays(&mut state);
    state.windows = (1..=100)
        .map(|id| lone_window_at(id, TERMINAL_APPLICATION_ID))
        .collect();
    state = migrate_state(state);
    let wide = displayed_bar_projection(&state, 0).unwrap();
    let narrow = displayed_bar_projection(&state, 1).unwrap();
    assert_eq!(wide.entries.len(), 100);
    assert_eq!(narrow.entries, wide.entries);
    assert!(wide.capacity > narrow.capacity);
    for view in [&wide, &narrow] {
        let (track, _) = view.scrollbar.expect("the complete list must overflow");
        assert!(
            track.y >= view.strip.bottom(),
            "the scrollbar stays below the buttons"
        );
        assert_eq!(
            track.bottom(),
            window_strip_hitbox(BarEdge::Bottom, view.strip).bottom()
        );
        for button in &view.buttons {
            assert_eq!(button.rectangle.y, view.strip.y);
            assert_eq!(button.rectangle.bottom(), view.strip.bottom());
            assert_eq!(button.hitbox().bottom(), track.bottom());
        }
        assert!(view
            .buttons
            .iter()
            .all(|button| rectangle_fits(button.rectangle, view.strip)));
    }
    state.pointer = centre_of(narrow.strip);
    assert!(scroll_window_bar(&mut state, 0.2));
    assert_eq!(displayed_bar_projection(&state, 1).unwrap().first, 0);
    assert!(scroll_window_bar(&mut state, 0.2));
    assert_eq!(displayed_bar_projection(&state, 1).unwrap().first, 1);
    assert_eq!(displayed_bar_projection(&state, 0).unwrap().first, 0);
    let view = displayed_bar_projection(&state, 1).unwrap();
    let (track, _) = view.scrollbar.unwrap();
    state.pointer = pt(f64::from(track.right() - 1), f64::from(track.y + 1));
    assert!(bar_scroll_button(&mut state, PRIMARY_POINTER_BUTTON));
    assert_eq!(
        displayed_bar_projection(&state, 1).unwrap().first,
        1 + view.capacity
    );
    let view = displayed_bar_projection(&state, 1).unwrap();
    state.pointer = centre_of(view.scrollbar.unwrap().1);
    assert!(bar_scroll_button(&mut state, PRIMARY_POINTER_BUTTON));
    state.pointer.x = f64::from(track.x);
    assert!(continue_bar_scroll_drag(&mut state));
    end_bar_scroll_drag(PRIMARY_POINTER_BUTTON);
    assert_eq!(displayed_bar_projection(&state, 1).unwrap().first, 0);
    state.pointer = Point { x: 40.0, y: 40.0 };
    refresh_scene(&mut state);
    let last = bar_keyboard_entries(&state)
        .into_iter()
        .find(|(output, target, _)| *output == 1 && *target == BarTarget::Window(100))
        .unwrap()
        .2
        .control_id;
    let state = ring_key(state, super_b(), FOCUS_BAR_EVDEV_CODE).0;
    let mut state = ring_key(state, MOD_NONE, END_EVDEV_CODE).0;
    // Approach the last program from the end, so proving keyboard reveal does
    // not repaint both hundred-program bars for every preceding slot.
    for _ in 0..ring_stops(&state).len() {
        if ring_index(&state)
            .and_then(|at| {
                ring_stops(&state)
                    .get(at)
                    .map(|node| node.control_id == last)
            })
            .unwrap_or(false)
        {
            break;
        }
        state = ring_key(state, MOD_NONE, LEFT_EVDEV_CODE).0;
    }
    assert!(ring_index(&state).is_some_and(|at| ring_stops(&state)[at].control_id == last));
    assert!(displayed_window_buttons(&state, 1)
        .iter()
        .any(|button| button.entry.window() == Some(100)));
    state.pointer = centre_of(narrow.strip);
    reach_bar_place(&mut state, 0);
    assert_eq!(
        state.focused_window,
        Some(1),
        "number shortcuts keep the complete order"
    );
    assert_eq!(displayed_bar_projection(&state, 1).unwrap().first, 0);
}

#[test]
fn bar_slots_hold_first_member_identity_and_geometry_until_pointer_exit() {
    let mut state = desk_state();
    state.windows = vec![
        window_at(1, TERMINAL_APPLICATION_ID),
        window_at(2, MUTATOR_APPLICATION_ID),
        window_at(3, TERMINAL_APPLICATION_ID),
    ];
    state.focused_window = Some(3);
    state = migrate_state(state);
    let at = centre_of(displayed_window_buttons(&state, 0)[0].rectangle);
    state = pointing_at(state, at);
    let before = displayed_window_buttons(&state, 0);
    let mut state = without_window(&state, 1);
    assert_eq!(displayed_window_buttons(&state, 0), before);
    assert_eq!(
        bar_entries(&state)[0].slot,
        BarTarget::Window(2),
        "the live order really changed"
    );
    let _ = shell_ui_inventory_within(&state, 256, false);
    assert_eq!(
        displayed_window_buttons(&state, 0),
        before,
        "synthetic probes cannot release the hold"
    );
    state = pointing_at(state, centre_of(before[1].rectangle));
    assert_eq!(
        displayed_bar_projection(&state, 0).unwrap().entries,
        before
            .iter()
            .map(|button| button.entry.clone())
            .collect::<Vec<_>>()
    );
    let strip = displayed_bar_projection(&state, 0).unwrap().strip;
    state = pointing_at(
        state,
        pt(f64::from(strip.right() - 2), f64::from(strip.y + 5)),
    );
    let held = displayed_window_buttons(&state, 0);
    let entries = before
        .iter()
        .map(|button| button.entry.clone())
        .collect::<Vec<_>>();
    let expected = window_buttons(desk_shell(), &entries, None, false);
    assert_eq!(
        held, expected,
        "bare strip view uses held identities and rectangles"
    );
    let (clicked, action) = press_in(state, held[1].rectangle);
    assert_eq!(action, DesktopAction::None);
    assert_eq!(
        clicked.focused_window,
        Some(2),
        "the held B slot still acts on B"
    );
    state = pointing_at(clicked, Point { x: 40.0, y: 40.0 });
    assert_eq!(
        displayed_window_buttons(&state, 0)[0].entry.slot,
        BarTarget::Window(2)
    );
}

#[test]
fn bar_slots_keep_only_the_latest_update_while_a_press_leaves_the_strip() {
    let mut state = desk_state();
    state.windows = vec![
        lone_window_at(1, TERMINAL_APPLICATION_ID),
        lone_window_at(2, TERMINAL_APPLICATION_ID),
    ];
    state = migrate_state(state);
    state = pointing_at(
        state.clone(),
        centre_of(displayed_window_buttons(&state, 0)[0].rectangle),
    );
    let before = displayed_window_buttons(&state, 0);
    bar_projection_button(&state, true);
    assert_eq!(press_shell_button(&state), Some(PressedShellButton::Bar));
    state = pointing_at(state, Point { x: 40.0, y: 40.0 });
    let closed = window_buttons(
        desk_shell(),
        &before
            .iter()
            .map(|button| button.entry.clone())
            .collect::<Vec<_>>(),
        None,
        false,
    );
    state
        .windows
        .push(lone_window_at(3, TERMINAL_APPLICATION_ID));
    state = migrate_state(state);
    assert_eq!(displayed_window_buttons(&state, 0), closed);
    state.windows.retain(|window| window.id != 3);
    state
        .windows
        .push(lone_window_at(4, TERMINAL_APPLICATION_ID));
    state = migrate_state(state);
    assert_eq!(displayed_window_buttons(&state, 0), closed);
    assert_eq!(release_shell_button(&state), None);
    bar_projection_button(&state, false);
    let after = displayed_window_buttons(&state, 0);
    assert!(after.iter().any(|button| button.entry.window() == Some(4)));
    assert!(!after.iter().any(|button| button.entry.window() == Some(3)));
}

#[test]
fn bar_slots_never_redirect_a_press_to_the_same_caption_after_scrolling_or_resize() {
    let mut state = desk_state();
    state.windows = (1..=100)
        .map(|id| lone_window_at(id, TERMINAL_APPLICATION_ID))
        .collect();
    state = migrate_state(state);
    state = pointing_at(
        state.clone(),
        centre_of(displayed_window_buttons(&state, 0)[0].rectangle),
    );
    assert_eq!(press_shell_button(&state), Some(PressedShellButton::Bar));
    bar_projection_button(&state, true);
    assert!(scroll_window_bar(&mut state, 1.0));
    assert_eq!(
        displayed_window_buttons(&state, 0)[0].entry.window(),
        Some(4)
    );
    assert_eq!(release_shell_button(&state), None);
    bar_projection_button(&state, false);
    state.pointer = centre_of(displayed_window_buttons(&state, 0)[0].rectangle);
    press_shell_button(&state);
    state.outputs[0].width -= 100;
    rehome_displays(&mut state);
    synchronize_bar_projections(&state);
    assert_eq!(
        release_shell_button(&state),
        None,
        "an output geometry change cancels the old press"
    );
}

#[test]
fn bar_slots_hold_singleton_and_empty_pin_actions_until_deliberate_navigation() {
    let mut state = desk_state();
    state.windows = vec![window_at(1, TERMINAL_APPLICATION_ID)];
    state = migrate_state(state);
    state = pointing_at(
        state.clone(),
        centre_of(displayed_window_buttons(&state, 0)[0].rectangle),
    );
    let before = displayed_window_buttons(&state, 0);
    state.windows.push(window_at(2, TERMINAL_APPLICATION_ID));
    state = migrate_state(state);
    assert_eq!(displayed_window_buttons(&state, 0), before);
    assert!(
        open_window_list(&state).is_none(),
        "arrival cannot introduce a grouped popup under the pointer"
    );
    state = pointing_at(state, Point { x: 40.0, y: 40.0 });
    assert_eq!(
        displayed_window_buttons(&state, 0)[0].entry.windows,
        vec![1, 2]
    );

    let pin = own_pin(TERMINAL_APPLICATION_ID);
    let mut state = pinned_state(std::slice::from_ref(&pin));
    state = without_window(&state, 1);
    state = pointing_at(
        state.clone(),
        centre_of(displayed_window_buttons(&state, 0)[0].rectangle),
    );
    let before = displayed_window_buttons(&state, 0);
    assert_eq!(before[0].entry.active, None);
    state.windows.push(window_at(8, TERMINAL_APPLICATION_ID));
    state = migrate_state(state);
    assert_eq!(
        displayed_window_buttons(&state, 0),
        before,
        "a held launch does not become a window activation"
    );
    unpin_program(&mut state, &pin);
    assert!(displayed_window_buttons(&state, 0)
        .iter()
        .all(|button| !matches!(button.entry.slot, BarTarget::Pinned(_))));
}

#[test]
fn bar_slots_migrate_offsets_and_retire_presses_on_output_loss_and_restore() {
    let mut state = two_desk_state();
    state.windows = (1..=100)
        .map(|id| lone_window_at(id, TERMINAL_APPLICATION_ID))
        .collect();
    state = migrate_state(state);
    let mut old = owned_generation_state(&state);
    old.bar_scroll.clear();
    let mut encoded = serde_json::to_value(&old).unwrap();
    for key in ["bar_scroll", "window_list_scroll", "window_list_selected"] {
        encoded.as_object_mut().unwrap().remove(key);
    }
    let old: GenerationState = serde_json::from_value(encoded).unwrap();
    assert!(old.bar_scroll.is_empty());
    let name = bar_output_name(&state, 1).unwrap();
    update_generation_state(&mut state, |generation| {
        generation.bar_scroll.insert(
            name.clone(),
            BarScroll {
                first: usize::MAX,
                remainder: 4.0,
                target: Some(BarTarget::Window(999)),
            },
        );
        generation.window_list_scroll = Some(-5);
    });
    settle_bar_scroll_state(&mut state);
    let view = displayed_bar_projection(&state, 1).unwrap();
    assert_eq!(view.first, 100 - view.capacity);
    assert_eq!(generation_state(&state).bar_scroll[&name].remainder, 0.0);
    assert!(generation_state(&state).bar_scroll[&name].target.is_none());
    assert!(generation_state(&state).window_list_scroll.is_none());
    state.pointer = centre_of(view.buttons[0].rectangle);
    bar_projection_button(&state, true);
    press_shell_button(&state);
    state.outputs.pop();
    state.displays.pop();
    settle_bar_scroll_state(&mut state);
    assert_eq!(release_shell_button(&state), None);
    state.pointer = centre_of(displayed_window_buttons(&state, 0)[0].rectangle);
    bar_projection_button(&state, true);
    press_shell_button(&state);
    let state = expect_restored(handle_request(
        BrokerRequest::Restore {
            state,
            repository_catalog: None,
        },
        &DesktopPolicy::default(),
    ));
    assert_eq!(release_shell_button(&state), None);
}

#[test]
fn bar_slots_reorder_scrolled_buttons_in_the_complete_program_order() {
    let mut state = desk_state();
    state.windows = (1..=100)
        .map(|id| lone_window_at(id, TERMINAL_APPLICATION_ID))
        .collect();
    state = migrate_state(state);
    set_bar_first(&mut state, 0, 40);
    let before = displayed_window_buttons(&state, 0);
    let from = centre_of(before[0].rectangle);
    let (state, _) = pointer_down_at(state, from.x, from.y);
    let to = centre_of(displayed_window_buttons(&state, 0)[4].rectangle);
    let (state, _) = pointer_event(state, DesktopEvent::PointerMotion { position: to });
    let order = bar_entries(&state)
        .into_iter()
        .flat_map(|entry| entry.windows)
        .collect::<Vec<_>>();
    assert_eq!(&order[40..45], &[42, 43, 44, 45, 41]);
    assert_eq!(&order[..40], &(1..=40).collect::<Vec<_>>());
}
