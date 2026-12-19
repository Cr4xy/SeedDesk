fn bare_bar_point(state: &DesktopState) -> Point {
    let strip = desk_strip();
    let point = pt(
        f64::from(strip.right() - 1),
        f64::from(strip.y + strip.height / 2),
    );
    let mut probe = state.clone();
    probe.pointer = point;
    assert!(
        window_button_at(&probe).is_none(),
        "the bare point must land on the strip rather than on a chip"
    );
    point
}

fn open_bar_menu_by_pressing(state: DesktopState, at: Point) -> DesktopState {
    let (state, action) = press_button_at(state, at.x, at.y, CONTEXT_MENU_BUTTON);
    assert_eq!(action, DesktopAction::None);
    assert!(
        open_bar_menu(&state).is_some(),
        "the secondary button on a bar opens the bar's own menu"
    );
    state
}

fn pick_bar_menu(state: DesktopState, label: &str) -> DesktopState {
    let (_, layout) = open_bar_menu(&state).expect("the menu must be open");
    let row = layout
        .rows
        .iter()
        .find(|row| row.label == label)
        .unwrap_or_else(|| panic!("the menu must carry a {label:?} row"));
    let at = centre_of(row.rectangle);
    let (state, action) = press_at(state, at.x, at.y);
    assert_eq!(action, DesktopAction::None);
    state
}

/// The chips of the desk fixture's bar as that state has them drawn, which
/// is what says the setting reached the strip rather than only the store.
fn drawn_chips(state: &DesktopState) -> Vec<WindowButton> {
    window_buttons(
        desk_shell(),
        &bar_entries(state),
        None,
        full_window_buttons(state),
    )
}

#[test]
fn the_secondary_button_on_a_bar_opens_the_bars_own_menu_rather_than_the_desktops() {
    let state = desk_state();
    let at = bare_bar_point(&state);
    let (state, action) = press_button_at(state, at.x, at.y, CONTEXT_MENU_BUTTON);
    assert_eq!(action, DesktopAction::None);
    assert!(
        open_desktop_menu(&state).is_none(),
        "a press that landed on the bar never reached the desktop behind it"
    );
    let (index, layout) = open_bar_menu(&state).expect("the bar's own menu stands open");
    assert_eq!(index, 0, "it stands on the display whose bar was pressed");
    assert_eq!(
        layout
            .rows
            .iter()
            .map(|row| row.label.as_str())
            .collect::<Vec<_>>(),
        vec![FULL_WINDOW_BUTTONS_LABEL],
        "the bar's menu carries the settings a bar has"
    );
    assert_eq!(
        layout.panel.bottom(),
        bar_rect(shell(desk_output())).y,
        "the panel rests on the bar it was opened from rather than under it"
    );
    assert!(
        rectangle_fits(layout.panel, work_area(desk_shell())),
        "and stands whole inside the work area: {:?}",
        layout.panel
    );
}

#[test]
fn bar_controls_other_than_the_clock_open_the_bars_own_menu() {
    let tray = bar_status(desk_shell())
        .tray
        .expect("a full width bar carries the tray");
    for control in [
        menu_button_rect(shell(desk_output())),
        tray_item_rect(BarEdge::Bottom, tray, 0),
    ] {
        let (state, action) = right_press_in(ticked_desk_state(), control);
        assert_eq!(action, DesktopAction::None);
        assert!(
            open_bar_menu(&state).is_some(),
            "the secondary button on {control:?} opens the bar's own menu"
        );
        assert_eq!(open_menu_output(&state), None);
        assert_eq!(calendar_state(&state), None);
        assert_eq!(settings_state(&state), None);
    }
}

/// The two controls that already answer this button with something about
/// what they stand for keep it: a chip opens its program's menu, and a
/// program's own icon is the program's to answer.
#[test]
fn a_chip_and_a_programs_icon_keep_the_secondary_button() {
    let state = desk_state();
    let chip = window_button(&state, 1);
    let (pressed, _) = right_press_in(state, chip);
    assert!(
        open_bar_menu(&pressed).is_none(),
        "a chip answers with the menu of the program it stands for"
    );
    assert!(open_window_menu(&pressed).is_some());

    let state = publishing_menu(
        desk_state(),
        vec![published_menu_row(1, "Show", Vec::new())],
    );
    let icon = published_icon_box(&state);
    let (pressed, _) = right_press_in(state, icon);
    assert!(
        open_bar_menu(&pressed).is_none(),
        "and a program's own icon answers with the menu that program published"
    );
    assert!(open_tray_menu(&pressed).is_some());
}

#[test]
fn the_strip_setting_keeps_every_chip_at_its_full_width_with_its_name() {
    let state = desk_state();
    assert!(
        drawn_chips(&state)
            .iter()
            .all(|chip| chip.rectangle.width == window_button_mark_width()),
        "a strip rests at its marks until somebody says otherwise"
    );
    let at = bare_bar_point(&state);
    let state = open_bar_menu_by_pressing(state, at);
    let state = pick_bar_menu(state, FULL_WINDOW_BUTTONS_LABEL);
    assert!(
        open_bar_menu(&state).is_none(),
        "picking a row closes the menu it was picked in"
    );
    assert!(full_window_buttons(&state));
    assert_eq!(
        state.persistent_state.encode()["full_window_buttons"],
        serde_json::json!(true),
        "the choice is written where the broker keeps it past the session"
    );

    let chips = drawn_chips(&state);
    assert_eq!(chips.len(), 2, "the same two windows are listed");
    let strip = desk_strip();
    for chip in &chips {
        assert_eq!(chip.rectangle.width, window_button_width());
        assert!(
            rectangle_fits(chip.rectangle, strip),
            "a full chip stands inside the strip: {:?}",
            chip.rectangle
        );
        assert!(
            !window_button_content(chip).label.is_empty(),
            "and carries the name of what it stands for without being pointed at"
        );
    }
    assert!(
        chips[1].rectangle.x >= chips[0].rectangle.right() + window_button_gap(),
        "and no two of them stand over each other"
    );

    let state = open_bar_menu_by_pressing(state, at);
    let (_, layout) = open_bar_menu(&state).expect("the menu must be open");
    assert_eq!(layout.rows[0].checked, Some(true));
    let state = pick_bar_menu(state, FULL_WINDOW_BUTTONS_LABEL);
    assert!(!full_window_buttons(&state));
    assert!(drawn_chips(&state)
        .iter()
        .all(|chip| chip.rectangle.width == window_button_mark_width()));
}

#[test]
fn the_settings_row_draws_its_box_and_reads_as_a_setting() {
    let bare = desk_state();
    let at = bare_bar_point(&bare);
    let filled = |state: &DesktopState| {
        let (_, layout) = open_bar_menu(state).expect("the menu must be open");
        let box_rectangle = menu_row_checkbox(layout.rows[0].rectangle);
        assert!(
            rectangle_fits(box_rectangle, layout.panel),
            "the box stands inside the panel: {box_rectangle:?}"
        );
        let inner = rect(
            box_rectangle.x + 4,
            box_rectangle.y + 4,
            box_rectangle.width - 8,
            box_rectangle.height - 8,
        );
        state.scene.iter().any(|element| {
            element.rectangle == SceneRect::from_logical(inner) && element.rgba == seed_rgba()
        })
    };
    let state = open_bar_menu_by_pressing(bare, at);
    assert!(!filled(&state), "an unchecked box is drawn empty");

    let mut pointed = state.clone();
    pointed.pointer =
        centre_of(open_bar_menu(&state).expect("the menu must be open").1.rows[0].rectangle);
    let inspection =
        shell_widget_inspection(&pointed).expect("the shell owns every part of its own panel");
    let row = inspection
        .nodes
        .last()
        .expect("the row is the deepest node");
    assert_eq!(row.label, FULL_WINDOW_BUTTONS_LABEL);
    assert_eq!(row.role, "checkbox_row");
    assert!(row.interactive);

    let state = pick_bar_menu(state, FULL_WINDOW_BUTTONS_LABEL);
    let state = open_bar_menu_by_pressing(state, at);
    assert!(filled(&state), "and a checked one is drawn filled");
}

#[test]
fn the_strip_setting_label_fits_the_row_that_carries_it() {
    let state = desk_state();
    let at = bare_bar_point(&state);
    let state = open_bar_menu_by_pressing(state, at);
    let (_, layout) = open_bar_menu(&state).expect("the menu must be open");
    let row = &layout.rows[0];
    assert_eq!(row.label, FULL_WINDOW_BUTTONS_LABEL);
    let room =
        row.rectangle.width - menu_row_padding() * 2 - menu_checkbox_gap() - SETTINGS_CHECKBOX;
    assert_eq!(
        fitted_text(body_font(), FULL_WINDOW_BUTTONS_LABEL, room),
        FULL_WINDOW_BUTTONS_LABEL,
        "the row has room for the whole name rather than cutting it"
    );
}

#[test]
fn the_arrows_walk_the_bar_menu_and_escape_puts_it_away() {
    let state = desk_state();
    let at = bare_bar_point(&state);
    let opened = open_bar_menu_by_pressing(state, at);

    let (walked, action, consumed) = press_key(opened.clone(), MOD_NONE, DOWN_EVDEV_CODE);
    assert_eq!(action, DesktopAction::None);
    assert!(consumed, "the menu takes the key rather than passing it on");
    assert_eq!(
        bar_menu_state(&walked).and_then(|menu| menu.selected),
        Some(0)
    );
    let (worked, action, consumed) = press_key(walked, MOD_NONE, RETURN_EVDEV_CODE);
    assert_eq!(action, DesktopAction::None);
    assert!(consumed);
    assert!(bar_menu_state(&worked).is_none(), "Return closes the menu");
    assert!(
        full_window_buttons(&worked),
        "and works the row the arrows stopped on"
    );

    let (escaped, action, consumed) = press_key(opened, MOD_NONE, ESCAPE_EVDEV_CODE);
    assert_eq!(action, DesktopAction::None);
    assert!(consumed);
    assert!(bar_menu_state(&escaped).is_none());
    assert!(
        !full_window_buttons(&escaped),
        "and Escape changes nothing on the way out"
    );
}

/// Full-size chips narrow together before the strip gives up a place. The
/// resting grid used by a drag must narrow with them, so every visible chip
/// is still the place its own center resolves to.
#[test]
fn full_size_chips_shrink_before_the_strip_drops_a_window() {
    for width in (240..=1920).step_by(31) {
        let mut state = desk_state();
        state.outputs = vec![rect(0, 0, width, 600)];
        rehome_displays(&mut state);
        let output = shell_outputs(&state).remove(0);
        let Some(strip) = window_strip(output) else {
            continue;
        };
        let full_capacity = usize::try_from(
            (strip.width + window_button_gap()) / (window_button_width() + window_button_gap()),
        )
        .expect("a strip holds a non-negative number of full-width chips");
        let count = full_capacity + 1;
        assert!(
            count <= strip_capacity(BarEdge::Bottom, strip),
            "the fixture's extra full-width chip must still fit at mark width"
        );
        state.windows = (1..=u64::try_from(count).expect("a button count fits u64"))
            .map(|id| lone_window_at(id, MUTATOR_APPLICATION_ID))
            .collect();
        state.focused_window = Some(1);
        update_persistent_state(&mut state, |persistent| {
            persistent.full_window_buttons = true;
        });
        let state = migrate_state(state);
        let output = shell_outputs(&state).remove(0);
        let chips = window_buttons(output, &bar_entries(&state), None, true);
        assert_eq!(
            chips.len(),
            count,
            "a window must not be dropped merely because its preferred width does not fit at {width}"
        );
        let resting_width = window_button_resting_width(strip, chips.len(), true);
        assert!(
            (window_button_mark_width()..window_button_width()).contains(&resting_width),
            "the overfull preferred grid must narrow, but keep every mark, at {width}: {resting_width}"
        );
        for (index, chip) in chips.iter().enumerate() {
            assert_eq!(chip.rectangle.width, resting_width);
            assert!(
                rectangle_fits(chip.rectangle, strip),
                "a chip reaches past the strip at {width}: {:?} in {strip:?}",
                chip.rectangle
            );
            let mut carried = state.clone();
            synchronize_bar_projections(&carried);
            let last = displayed_window_buttons(&carried, 0)
                .last()
                .unwrap()
                .clone();
            carried.pointer = centre_of(last.rectangle);
            arm_bar_button_drag(&mut carried, PRIMARY_POINTER_BUTTON);
            hold_bar_button_past_a_click();
            carried.pointer = centre_of(chip.rectangle);
            continue_bar_button_drag(&mut carried);
            assert_eq!(
                bar_entries(&carried)[index].slot,
                last.entry.slot,
                "the narrowed drag lands on the drawn chip at {width}"
            );
            reset_bar_projection_input();
        }
        for pair in chips.windows(2) {
            assert_eq!(
                pair[0].rectangle.right() + window_button_gap(),
                pair[1].rectangle.x,
                "narrowed chips must keep their ordinary gap at {width}"
            );
        }
    }
}

#[test]
fn stationary_pointer_preserves_bar_menu_keyboard_selection_until_return() {
    let state = desk_state();
    let point = bare_bar_point(&state);
    let mut state = open_bar_menu_by_pressing(state, point);
    let (_, layout) = open_bar_menu(&state).unwrap();
    state.pointer = centre_of(layout.rows[0].rectangle);
    state = press_key(state, MOD_NONE, DOWN_EVDEV_CODE).0;
    let position = state.pointer;
    state = pointer_event(state, DesktopEvent::PointerMotion { position }).0;
    assert_eq!(bar_menu_state(&state).unwrap().selected, Some(0));
    let was_full = full_window_buttons(&state);
    state = press_key(state, MOD_NONE, RETURN_EVDEV_CODE).0;
    assert!(bar_menu_state(&state).is_none());
    assert_eq!(full_window_buttons(&state), !was_full);
}
