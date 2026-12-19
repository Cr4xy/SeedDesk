fn right_press_in(state: DesktopState, rectangle: Rect) -> (DesktopState, DesktopAction) {
    press_button_at(
        state,
        f64::from(rectangle.x + rectangle.width / 2),
        f64::from(rectangle.y + rectangle.height / 2),
        CONTEXT_MENU_BUTTON,
    )
}

fn desk_state_offering(entries: &[(u32, &str)]) -> DesktopState {
    let mut state = desk_state();
    state.windows[0].menu_entries = entries
        .iter()
        .map(|(tag, label)| WindowMenuEntry {
            tag: *tag,
            label: (*label).to_owned(),
        })
        .collect();
    state
}

fn shown_menu(state: &DesktopState) -> WindowMenuLayout {
    synchronize_window_menu(state);
    open_window_menu(state)
        .expect("a window menu must be open")
        .1
}

const EIGHT_MENU_ENTRIES: &[(u32, &str)] = &[
    (1, "One"),
    (2, "Two"),
    (3, "Three"),
    (4, "Four"),
    (5, "Five"),
    (6, "Six"),
    (7, "Seven"),
    (8, "Eight"),
];

fn expected_window_menu_labels<'a>(
    prefix: &[&'a str],
    minimize_label: &'a str,
    maximize_label: &'a str,
    with_always_open: bool,
    with_automatic_start: bool,
) -> Vec<&'a str> {
    let mut labels = prefix.to_vec();
    labels.extend([
        minimize_label,
        maximize_label,
        "Fullscreen",
        "Keep above other windows",
        "Show on all desktops",
        "Send to the scratchpad",
        "Make a tab of the window before",
    ]);
    if with_always_open {
        labels.push("Always open this program like this");
    }
    if with_automatic_start {
        labels.push("Always automatically start like this");
    }
    labels.extend([
        "Move to desktop 2",
        "Move to desktop 3",
        "Move to desktop 4",
        "Close",
    ]);
    labels
}

fn window_menu_for(window: u64, at: Option<Point>) -> WindowMenu {
    WindowMenu {
        output: 0,
        target: BarTarget::Window(window),
        at,
        whole_chip: false,
        scroll: None,
    }
}

fn menu_labels(layout: &WindowMenuLayout) -> Vec<String> {
    layout.rows.iter().map(|row| row.label.clone()).collect()
}

fn menu_row(layout: &WindowMenuLayout, label: &str) -> Rect {
    layout
        .rows
        .iter()
        .find(|row| row.label == label)
        .unwrap_or_else(|| {
            panic!(
                "the menu must offer {label:?}, not {:?}",
                menu_labels(layout)
            )
        })
        .rectangle
}

#[test]
fn the_secondary_button_opens_a_bar_buttons_menu_above_its_own_button() {
    let state = desk_state();
    let button = window_button(&state, 1);
    let before = state.clone();
    let (state, action) = right_press_in(state, button);
    assert_eq!(action, DesktopAction::None);
    assert_eq!(window_menu_state(&state), Some(window_menu_for(1, None)));
    let layout = shown_menu(&state);
    assert_eq!(
        layout.panel.bottom(),
        bar_rect(shell(desk_output())).y,
        "the panel rests on the bar it was opened from"
    );
    assert_eq!(
        layout.panel.x, button.x,
        "the panel rises from its own button's left edge"
    );
    validate_migration(&before, &state)
        .expect("opening a window menu must pass broker migration validation");
}

/// Older serialized desktop states omit menu scope and close-queue records; migration defaults an
/// unscoped menu to single-window and an absent queue to empty.
#[test]
fn a_menu_written_before_chips_had_their_own_is_about_one_window() {
    let state = desk_state();
    let (state, _) = right_press_in(state.clone(), window_button(&state, 1));
    let mut older = state;
    older.generation_state.edit_json(|wire| {
        wire.as_object_mut()
            .expect("generation state is an object")
            .remove("closing")
            .expect("this desktop writes the queue a chip's asks wait in");
        wire.get_mut("window_menu")
            .and_then(serde_json::Value::as_object_mut)
            .expect("an open window menu is an object in the generation's state")
            .remove("whole_chip")
            .expect("this desktop writes what a menu is about");
    });
    assert!(
        validate_private_state(&older).is_ok(),
        "a state written without either record is still one this desktop can take over"
    );
    let older = migrate_state(older);
    assert_eq!(window_menu_state(&older), Some(window_menu_for(1, None)));
    assert!(owned_generation_state(&older).closing.is_empty());
    assert_eq!(
        menu_labels(&shown_menu(&older)),
        expected_window_menu_labels(&[], "Minimize", "Maximize", false, false),
        "and it offers the current desktop controls"
    );
}

#[test]
fn the_primary_button_still_switches_to_the_window_without_opening_a_menu() {
    let state = desk_state();
    let (state, action) = press_in(state.clone(), window_button(&state, 2));
    assert_eq!(action, DesktopAction::None);
    assert_eq!(state.focused_window, Some(2));
    assert_eq!(window_menu_state(&state), None);
}

#[test]
fn a_menu_offers_its_windows_own_entries_above_the_desktops_own() {
    let state = desk_state_offering(&[(7, "New chat"), (9, "Open folder")]);
    let (state, _) = right_press_in(state.clone(), window_button(&state, 1));
    assert_eq!(
        menu_labels(&shown_menu(&state)),
        expected_window_menu_labels(
            &["New chat", "Open folder"],
            "Minimize",
            "Maximize",
            false,
            false
        )
    );
    // A window whose client offered nothing carries the desktop's entries
    // alone, with no empty group above them.
    let (state, _) = right_press_in(state.clone(), window_button(&state, 2));
    let layout = shown_menu(&state);
    assert_eq!(
        menu_labels(&layout),
        expected_window_menu_labels(&[], "Minimize", "Maximize", false, false)
    );
    assert_eq!(
        layout.separators.len(),
        2,
        "movement and closing are set apart when a window contributes nothing"
    );
}

#[test]
fn a_menu_includes_the_standard_actions_its_installed_program_declares() {
    let state = desk_state_offering(&[(7, "Live action")]);
    let application = program::Application {
        actions: vec![
            program::ApplicationAction {
                identifier: "new-window".to_owned(),
                name: "New Window".to_owned(),
                command: vec!["/usr/bin/terminal".to_owned(), "--window".to_owned()],
                desktop_id: "terminal".to_owned(),
                dbus_name: None,
                terminal: false,
                directory: None,
            },
            program::ApplicationAction {
                identifier: "preferences".to_owned(),
                name: "Preferences".to_owned(),
                command: vec!["/usr/bin/terminal".to_owned(), "--preferences".to_owned()],
                desktop_id: "terminal".to_owned(),
                dbus_name: None,
                terminal: false,
                directory: None,
            },
        ],
        ..test_installed_app("Terminal", "terminal", &["/usr/bin/terminal"])
    };
    let items = compose_window_menu_items(&state, &BarTarget::Window(1), Some(&application));
    assert_eq!(
        items,
        vec![
            WindowMenuItem::Row {
                action: WindowMenuAction::Client { tag: 7 },
                label: "Live action".to_owned(),
            },
            WindowMenuItem::Row {
                action: WindowMenuAction::Application { index: 0 },
                label: "New Window".to_owned(),
            },
            WindowMenuItem::Row {
                action: WindowMenuAction::Application { index: 1 },
                label: "Preferences".to_owned(),
            },
            WindowMenuItem::Separator,
            WindowMenuItem::Row {
                action: WindowMenuAction::Minimize,
                label: "Minimize".to_owned(),
            },
            WindowMenuItem::Row {
                action: WindowMenuAction::Maximize,
                label: "Maximize".to_owned(),
            },
            WindowMenuItem::Row {
                action: WindowMenuAction::Fullscreen,
                label: "Fullscreen".to_owned(),
            },
            WindowMenuItem::Row {
                action: WindowMenuAction::SetKeepAbove { enabled: true },
                label: "Keep above other windows".to_owned(),
            },
            WindowMenuItem::Row {
                action: WindowMenuAction::SetAllDesktops { enabled: true },
                label: "Show on all desktops".to_owned(),
            },
            WindowMenuItem::Row {
                action: WindowMenuAction::SetScratchpad { enabled: true },
                label: "Send to the scratchpad".to_owned(),
            },
            WindowMenuItem::Row {
                action: WindowMenuAction::SetTabbed { enabled: true },
                label: "Make a tab of the window before".to_owned(),
            },
            WindowMenuItem::Separator,
            WindowMenuItem::Row {
                action: WindowMenuAction::MoveDesktop { desktop: 1 },
                label: "Move to desktop 2".to_owned(),
            },
            WindowMenuItem::Row {
                action: WindowMenuAction::MoveDesktop { desktop: 2 },
                label: "Move to desktop 3".to_owned(),
            },
            WindowMenuItem::Row {
                action: WindowMenuAction::MoveDesktop { desktop: 3 },
                label: "Move to desktop 4".to_owned(),
            },
            WindowMenuItem::Separator,
            WindowMenuItem::Row {
                action: WindowMenuAction::Close,
                label: "Close".to_owned(),
            },
        ],
        "live and standard application contributions share the group above the shell's controls"
    );
}

#[test]
fn a_menu_offers_to_pin_the_program_and_then_to_unpin_it() {
    let state = pinnable_state();
    let (state, _) = right_press_in(state.clone(), window_button(&state, 1));
    let layout = shown_menu(&state);
    assert_eq!(
        menu_labels(&layout),
        expected_window_menu_labels(&[PIN_LABEL], "Minimize", "Maximize", true, true)
    );
    let (state, action) = press_in(state.clone(), menu_row(&layout, PIN_LABEL));
    assert_eq!(action, DesktopAction::None);
    assert_eq!(
        pinned_programs(&state),
        vec![own_pin(TERMINAL_APPLICATION_ID)]
    );
    assert_eq!(
        window_menu_state(&state),
        None,
        "picking an entry puts the menu away"
    );
    let (state, _) = right_press_in(state.clone(), window_button(&state, 1));
    let layout = shown_menu(&state);
    assert_eq!(
        menu_labels(&layout),
        expected_window_menu_labels(&[UNPIN_LABEL], "Minimize", "Maximize", true, true)
    );
    let (state, _) = press_in(state.clone(), menu_row(&layout, UNPIN_LABEL));
    assert!(pinned_programs(&state).is_empty());
}

#[test]
fn a_program_this_desktop_cannot_start_again_is_offered_no_pin() {
    let mut state = pinnable_state();
    state.windows[0].client_app_id = "seeddesk-no-such-program-9f21".to_owned();
    let state = migrate_state(state);
    assert!(
        window_program(&state.windows[0]).is_some(),
        "the window still belongs to a program; it is starting one that cannot be done"
    );
    let (state, _) = right_press_in(state.clone(), window_button(&state, 1));
    assert_eq!(
        menu_labels(&shown_menu(&state)),
        expected_window_menu_labels(&[], "Minimize", "Maximize", true, false),
        "a pin promises a launch, so it is offered only where there is one to make"
    );
}

#[test]
fn the_menu_of_a_closed_generation_owned_program_only_unpins_it() {
    let closed = without_window(&pinned_state(&[own_pin(TERMINAL_APPLICATION_ID)]), 1);
    let button = pinned_button(&closed, &own_pin(TERMINAL_APPLICATION_ID));
    let (state, action) = right_press_in(closed, button);
    assert_eq!(action, DesktopAction::None);
    assert_eq!(
        window_menu_state(&state).map(|menu| menu.target),
        Some(BarTarget::Pinned(own_pin(TERMINAL_APPLICATION_ID))),
        "the menu is about the program, because there is no window for it to be about"
    );
    let layout = shown_menu(&state);
    assert_eq!(
        menu_labels(&layout),
        [UNPIN_LABEL],
        "an own launch with no declared program has no installed application actions"
    );
    let (state, _) = press_in(state.clone(), menu_row(&layout, UNPIN_LABEL));
    assert!(pinned_programs(&state).is_empty());
    assert!(
        listed_buttons(desk_shell(), &state)
            .iter()
            .all(Option::is_some),
        "unpinning takes the button off every bar"
    );
}

#[test]
fn picking_a_contributed_entry_hands_its_own_tag_back_untouched() {
    let state = desk_state_offering(&[(7, "New chat"), (4_000_000_000, "Open folder")]);
    let (state, _) = right_press_in(state.clone(), window_button(&state, 1));
    let row = menu_row(&shown_menu(&state), "Open folder");
    let before = state.clone();
    let (state, action) = press_in(state, row);
    assert_eq!(
        action,
        DesktopAction::RequestWindow {
            window: 1,
            request: WindowRequest::ActivateMenuEntry { tag: 4_000_000_000 }
        }
    );
    assert_eq!(
        window_menu_state(&state),
        None,
        "picking an entry puts the menu away"
    );
    validate_migration(&before, &state)
        .expect("activating a contributed entry must migrate the desktop validly");
}

#[test]
fn picking_a_contributed_entry_brings_its_window_to_the_front() {
    let state = desk_state_offering(&[(7, "Settings")]);
    let (state, _) = press_in(state.clone(), window_button(&state, 2));
    assert_eq!(state.focused_window, Some(2));
    assert_eq!(topmost_shown_window(&state), Some(2));

    let (state, _) = right_press_in(state.clone(), window_button(&state, 1));
    let row = menu_row(&shown_menu(&state), "Settings");
    let before = state.clone();
    let (state, action) = press_in(state, row);
    assert_eq!(
        action,
        DesktopAction::RequestWindow {
            window: 1,
            request: WindowRequest::ActivateMenuEntry { tag: 7 }
        },
        "the entry still goes to the client that offered it"
    );
    assert_eq!(
        state.focused_window,
        Some(1),
        "the window takes the keyboard"
    );
    assert_eq!(
        topmost_shown_window(&state),
        Some(1),
        "the window comes out in front of the one that covered it"
    );
    validate_migration(&before, &state)
        .expect("switching to a window for its entry must migrate the desktop validly");

    let state = window_request(state, 1, WindowStateRequest::Minimize);
    assert!(!presentation(&state, 1).shown);
    let (state, _) = right_press_in(state.clone(), window_button(&state, 1));
    let (state, action) = press_in(state.clone(), menu_row(&shown_menu(&state), "Settings"));
    assert_eq!(
        action,
        DesktopAction::RequestWindow {
            window: 1,
            request: WindowRequest::ActivateMenuEntry { tag: 7 }
        }
    );
    assert!(
        presentation(&state, 1).shown,
        "a window that was put away comes back to show what its entry does"
    );
    assert_eq!(state.focused_window, Some(1));
    assert_eq!(topmost_shown_window(&state), Some(1));
}

#[test]
fn closing_asks_the_windows_client_rather_than_withdrawing_the_window() {
    let state = desk_state();
    let (state, _) = right_press_in(state.clone(), window_button(&state, 1));
    let row = menu_row(&shown_menu(&state), "Close");
    let before = state.clone();
    let (state, action) = press_in(state, row);
    assert_eq!(
        action,
        DesktopAction::RequestWindow {
            window: 1,
            request: WindowRequest::Close
        }
    );
    assert_eq!(
        state.windows, before.windows,
        "the window stays exactly as it was; its client answers the ask"
    );
    validate_migration(&before, &state)
        .expect("asking a window to close must migrate the desktop validly");
}

#[test]
fn the_menu_puts_a_window_away_and_then_offers_to_bring_it_back() {
    let state = desk_state();
    let (state, _) = right_press_in(state.clone(), window_button(&state, 1));
    let (state, action) = press_in(state.clone(), menu_row(&shown_menu(&state), "Minimize"));
    assert_eq!(action, DesktopAction::None);
    assert!(!presentation(&state, 1).shown);
    assert_eq!(window_menu_state(&state), None);

    let (state, _) = right_press_in(state.clone(), window_button(&state, 1));
    let layout = shown_menu(&state);
    assert_eq!(
        menu_labels(&layout),
        expected_window_menu_labels(&[], "Restore", "Maximize", false, false)
    );
    let (state, action) = press_in(state, menu_row(&layout, "Restore"));
    assert_eq!(action, DesktopAction::None);
    assert!(presentation(&state, 1).shown);
    assert_eq!(state.focused_window, Some(1));
}

#[test]
fn the_menu_fills_the_work_area_and_then_offers_to_give_it_back() {
    let state = desk_state();
    let floating = window_rectangle(&state, 1);
    let (state, _) = right_press_in(state.clone(), window_button(&state, 1));
    let (state, action) = press_in(state.clone(), menu_row(&shown_menu(&state), "Maximize"));
    assert_eq!(action, DesktopAction::None);
    assert_eq!(window_rectangle(&state, 1), desk_area());
    assert!(presentation(&state, 1).maximized);

    let (state, _) = right_press_in(state.clone(), window_button(&state, 1));
    let layout = shown_menu(&state);
    assert_eq!(
        menu_labels(&layout),
        expected_window_menu_labels(&[], "Minimize", "Unmaximize", false, false)
    );
    let (state, action) = press_in(state, menu_row(&layout, "Unmaximize"));
    assert_eq!(action, DesktopAction::None);
    assert_eq!(window_rectangle(&state, 1), floating);
    assert!(!presentation(&state, 1).maximized);
}

#[test]
fn filling_the_screen_with_a_window_that_is_away_brings_it_back_first() {
    let state = window_request(desk_state(), 1, WindowStateRequest::Minimize);
    assert!(!presentation(&state, 1).shown);
    let (state, _) = right_press_in(state.clone(), window_button(&state, 1));
    let (state, action) = press_in(state.clone(), menu_row(&shown_menu(&state), "Maximize"));
    assert_eq!(action, DesktopAction::None);
    assert!(
        presentation(&state, 1).shown,
        "a window nobody can see cannot be the one filling the screen"
    );
    assert!(presentation(&state, 1).maximized);
    assert_eq!(window_rectangle(&state, 1), desk_area());
}

#[test]
fn the_same_button_closes_the_menu_and_another_moves_it() {
    let state = desk_state();
    let (state, _) = right_press_in(state.clone(), window_button(&state, 1));
    let (state, action) = right_press_in(state.clone(), window_button(&state, 1));
    assert_eq!(action, DesktopAction::None);
    assert_eq!(window_menu_state(&state), None);

    let (state, _) = right_press_in(state.clone(), window_button(&state, 1));
    let (state, _) = right_press_in(state.clone(), window_button(&state, 2));
    assert_eq!(
        window_menu_state(&state).map(|menu| menu.target),
        Some(BarTarget::Window(2)),
        "the menu moves to the button that was pressed"
    );
}

#[test]
fn a_press_outside_the_menu_puts_it_away_and_a_press_on_its_padding_keeps_it() {
    let state = desk_state_offering(&[(1, "New chat")]);
    let (state, _) = right_press_in(state.clone(), window_button(&state, 1));
    let layout = shown_menu(&state);
    // The panel's own top padding belongs to the menu and answers nothing.
    let (kept, action) = press_at(
        state.clone(),
        f64::from(layout.panel.x + layout.panel.width / 2),
        f64::from(layout.panel.y) + 1.0,
    );
    assert_eq!(action, DesktopAction::None);
    assert!(
        window_menu_state(&kept).is_some(),
        "a press that lands on no row keeps the menu open"
    );
    let (closed, action) = press_at(state, 900.0, 40.0);
    assert_eq!(action, DesktopAction::None);
    assert_eq!(window_menu_state(&closed), None);
}

#[test]
fn a_group_divider_answers_nothing_and_keeps_the_menu() {
    let state = desk_state_offering(&[(1, "New chat")]);
    let (state, _) = right_press_in(state.clone(), window_button(&state, 1));
    let layout = shown_menu(&state);
    assert_eq!(
        layout.separators.len(),
        3,
        "the contributed group, desktop moves and closing are each set apart"
    );
    for separator in &layout.separators {
        let (state, action) = press_in(state.clone(), *separator);
        assert_eq!(action, DesktopAction::None);
        assert!(window_menu_state(&state).is_some());
    }
}

#[test]
fn a_menu_is_drawn_where_it_answers_and_claims_every_press_on_it() {
    let state = desk_state_offering(&[(1, "New chat")]);
    let (state, _) = right_press_in(state.clone(), window_button(&state, 1));
    let layout = shown_menu(&state);
    let panel = SceneRect::from_logical(layout.panel);
    let drawn = state
        .scene
        .iter()
        .find(|element| element.rectangle == panel)
        .expect("the open menu must be drawn");
    assert_eq!(drawn.rgba, menu_rgba());
    assert!(
        drawn.pointer_opaque,
        "a press anywhere on the panel belongs to the shell, not to a window under it"
    );
    for row in &layout.rows {
        assert!(
            rectangle_fits(row.rectangle, layout.panel),
            "every row the menu answers to stands inside the panel it draws"
        );
    }
}

#[test]
fn a_menu_disappears_with_the_window_it_is_about() {
    let state = desk_state();
    let (mut state, _) = right_press_in(state.clone(), window_button(&state, 1));
    state.windows.retain(|window| window.id != 1);
    state.focused_window = Some(2);
    assert_eq!(
        open_window_menu(&state),
        None,
        "a menu about a button that is gone stands nowhere"
    );
    let state = migrate_state(state);
    assert!(
        !state
            .scene
            .iter()
            .any(|element| element.rgba == menu_rgba() && element.pointer_opaque),
        "and nothing of it is left on the screen"
    );
}

#[test]
fn a_bar_with_no_strip_stands_no_window_menu() {
    let state = desk_state();
    let (mut state, _) = right_press_in(state.clone(), window_button(&state, 1));
    assert!(open_window_menu(&state).is_some());
    // A display narrow enough to leave no room beside the Menu button
    // carries no window strip, and with it no button for a menu to stand
    // over.
    state.outputs[0] = rect(0, 0, 200, 600);
    rehome_displays(&mut state);
    let state = migrate_state(state);
    assert_eq!(open_window_menu(&state), None);
    assert!(
        !state
            .scene
            .iter()
            .any(|element| element.rgba == menu_rgba() && element.pointer_opaque),
        "and nothing of it is drawn on the bar that lost the button"
    );
}

#[test]
fn locking_the_desktop_puts_an_open_menu_away() {
    let state = desk_state();
    let (state, _) = right_press_in(state.clone(), window_button(&state, 1));
    assert!(window_menu_state(&state).is_some());
    let state = open_desk_menu(state);
    let lock = desk_menu_footer_center("Lock");
    let (state, action) = press_at(state, lock.x, lock.y);
    assert_eq!(action, DesktopAction::None);
    assert!(
        owned_generation_state(&state).locked(),
        "the fixture must lock"
    );
    assert_eq!(window_menu_state(&state), None);
}

#[test]
fn a_menu_is_as_wide_as_its_widest_label_and_never_leaves_the_screen() {
    let narrow = desk_state();
    let (narrow, _) = right_press_in(narrow.clone(), window_button(&narrow, 1));
    let widest = menu_labels(&shown_menu(&narrow))
        .iter()
        .map(|label| text_width(body_font(), label))
        .max()
        .expect("the menu has rows");
    assert_eq!(
        shown_menu(&narrow).panel.width,
        (widest + menu_row_padding() * 2 + menu_row_inset() * 2).max(WINDOW_MENU_MIN_WIDTH),
        "the widest label fits while the panel keeps its minimum width"
    );

    let wide = desk_state_offering(&[(1, &"W".repeat(48))]);
    let (wide, _) = right_press_in(wide.clone(), window_button(&wide, 1));
    assert_eq!(
        shown_menu(&wide).panel.width,
        WINDOW_MENU_MAX_WIDTH,
        "and one long contributed label never stretches it past its ceiling"
    );

    // A button at the right-hand end of the strip would put a panel that
    // rises from its left edge partly off the screen.
    let mut edge = desk_state_offering(&[(1, &"W".repeat(48))]);
    edge.windows = (1..=8)
        .map(|id| DesktopWindow {
            launch_context: 0,
            menu_entries: edge.windows[0].menu_entries.clone(),
            ..lone_window_at(id, TERMINAL_APPLICATION_ID)
        })
        .collect();
    edge.focused_window = Some(1);
    let edge = migrate_state(edge);
    let last = *listed_windows(desk_shell(), &edge)
        .last()
        .expect("the fixture must list windows");
    let (edge, _) = right_press_in(edge.clone(), window_button(&edge, last));
    let panel = shown_menu(&edge).panel;
    assert!(
        panel.x >= desk_output().x && panel.right() <= desk_output().right(),
        "the panel is pushed back inside the screen rather than off it: {panel:?}"
    );
}

#[test]
fn a_contributed_label_too_long_for_its_row_is_cut_rather_than_spilled() {
    let label = "W".repeat(48);
    let state = desk_state_offering(&[(1, &label)]);
    let (state, _) = right_press_in(state.clone(), window_button(&state, 1));
    let layout = shown_menu(&state);
    let row = menu_row(&layout, &label);
    let room = row.width - menu_row_padding() * 2;
    let drawn = fitted_text(body_font(), &label, room);
    assert!(
        text_width(body_font(), &label) > room,
        "the fixture must really offer a label wider than its row"
    );
    assert!(text_width(body_font(), &drawn) <= room);
    assert!(
        drawn.ends_with(LABEL_CUT_MARK),
        "a cut label says it was cut"
    );
}

#[test]
fn a_tall_window_menu_keeps_close_visible_and_reaches_hidden_rows_by_wheel_and_ring() {
    use seeddesk_ui::appearance::{self, Snapshot, TextSize};
    let _restore = AppearanceGuard::capture().with_cleanup(forget_locale_cache);
    for size in [TextSize::STANDARD, TextSize::LARGEST] {
        appearance::adopt(Snapshot {
            preferences: seeddesk_ui::appearance::Preferences {
                text_size: size,
                ..Default::default()
            },
            ..Default::default()
        });
        forget_locale_cache();
        for from_group in [false, true] {
            let mut state = desk_state_offering(EIGHT_MENU_ENTRIES);
            state.outputs[0].height = bar_height() * 4;
            rehome_displays(&mut state);
            if from_group {
                state.windows[0].client_app_id = "menu-fixture-program".to_owned();
                let mut sibling = state.windows[0].clone();
                sibling.id = 20;
                state.windows.push(sibling);
            }
            let state = migrate_state(state);
            let open = |mut state: DesktopState| {
                let chip = displayed_window_buttons(&state, 0)
                    .into_iter()
                    .find(|button| button.entry.windows.contains(&1))
                    .unwrap();
                let anchor = if from_group {
                    assert_eq!(
                        chip.entry.windows,
                        vec![1, 20],
                        "the anchor belongs to a real grouped chip"
                    );
                    state = pointing_at(state, centre_of(chip.rectangle));
                    let (_, list) = open_window_list(&state).unwrap_or_else(|| {
                        panic!(
                            "grouped popup at {size:?}, open {:?}",
                            open_bar_chip(&state, 0)
                        )
                    });
                    if !list.rows.iter().any(|row| row.window == 1) {
                        state.pointer = centre_of(list.panel);
                        assert!(scroll_panel_menus(&mut state, -1.0));
                    }
                    open_window_list(&state)
                        .unwrap()
                        .1
                        .rows
                        .into_iter()
                        .find(|row| row.window == 1)
                        .expect("the first grouped row is visible after scrolling")
                        .rectangle
                } else {
                    chip.rectangle
                };
                right_press_in(state, anchor)
            };
            let (mut state, _) = open(state);
            if !from_group {
                assert_eq!(shown_menu(&state).rows.last().unwrap().label, "Close");
            }
            assert!(shown_menu(&state).viewport.scrollbar.is_some());
            let tag = if from_group { 8 } else { 1 };
            let before = shown_menu(&state).viewport.offset;
            state.pointer = centre_of(shown_menu(&state).panel);
            for _ in 0..30 {
                if shown_menu(&state)
                    .rows
                    .iter()
                    .any(|row| row.action == WindowMenuAction::Client { tag })
                {
                    break;
                }
                assert!(scroll_panel_menus(
                    &mut state,
                    if from_group { 1.0 } else { -1.0 }
                ));
            }
            assert_ne!(
                shown_menu(&state).viewport.offset,
                before,
                "wheel reaches a previously hidden row"
            );
            let row = shown_menu(&state)
                .rows
                .into_iter()
                .find(|row| row.action == WindowMenuAction::Client { tag })
                .unwrap();
            let (state, action) = press_in(state, row.rectangle);
            assert!(
                matches!(action, DesktopAction::RequestWindow { window: 1, request: WindowRequest::ActivateMenuEntry { tag: chosen } } if chosen == tag)
            );
            let (state, _) = open(state);
            if !from_group {
                assert_eq!(shown_menu(&state).rows.last().unwrap().label, "Close");
            }
            let (state, _, _) = ring_key(state, super_b(), FOCUS_BAR_EVDEV_CODE);
            let (state, _, _) = ring_key(
                state,
                MOD_NONE,
                if from_group {
                    END_EVDEV_CODE
                } else {
                    HOME_EVDEV_CODE
                },
            );
            let wanted = if from_group {
                WindowMenuAction::Close
            } else {
                WindowMenuAction::Client { tag: 1 }
            };
            assert!(shown_menu(&state)
                .rows
                .iter()
                .any(|row| row.action == wanted));
            let (_, action, _) = ring_key(state, MOD_NONE, RETURN_EVDEV_CODE);
            if from_group {
                assert!(matches!(
                    action,
                    DesktopAction::RequestWindow {
                        window: 1,
                        request: WindowRequest::Close
                    }
                ));
            } else {
                assert!(matches!(
                    action,
                    DesktopAction::RequestWindow {
                        window: 1,
                        request: WindowRequest::ActivateMenuEntry { tag: 1 }
                    }
                ));
            }
        }
    }
}

#[test]
fn panel_menu_viewports_reach_every_window_action_and_reveal_the_ring() {
    let mut original = desk_state_offering(EIGHT_MENU_ENTRIES);
    original.outputs[0].height = bar_height() * 4;
    rehome_displays(&mut original);
    let original = migrate_state(original);
    let button = window_buttons(
        shell_outputs(&original)[0],
        &bar_entries(&original),
        None,
        false,
    )[0]
    .rectangle;
    let (mut state, _) = right_press_in(original.clone(), button);
    let first = shown_menu(&state);
    assert_eq!(first.rows.last().unwrap().label, "Close");
    assert!(first.viewport.scrollbar.is_some());
    assert_eq!(ring_stops(&state).len(), first.logical_rows.len());
    for index in 0..first.logical_rows.len() {
        let layout = shown_menu(&state);
        let action = layout.logical_rows[index].action;
        reveal_menu_row(&mut state, &layout, index);
        let shown = shown_menu(&state);
        assert!(shown.rows.iter().any(|row| row.action == action));
        assert!(shown
            .rows
            .iter()
            .all(|row| rectangle_fits(row.rectangle, shown.panel)));
    }
    let (state, _, _) = ring_key(state, super_b(), FOCUS_BAR_EVDEV_CODE);
    let (state, _, _) = ring_key(state, MOD_NONE, HOME_EVDEV_CODE);
    assert!(shown_menu(&state).rows.iter().any(|row| row.label == "One"));
    let (_, action, _) = ring_key(state, MOD_NONE, RETURN_EVDEV_CODE);
    assert!(matches!(
        action,
        DesktopAction::RequestWindow {
            window: 1,
            request: WindowRequest::ActivateMenuEntry { tag: 1 }
        }
    ));
    for tag in 1..=8 {
        reset_panel_scroll();
        let (mut state, _) = right_press_in(original.clone(), button);
        let layout = shown_menu(&state);
        let index = layout
            .logical_rows
            .iter()
            .position(|row| row.action == WindowMenuAction::Client { tag })
            .unwrap();
        reveal_menu_row(&mut state, &layout, index);
        let rectangle = shown_menu(&state)
            .rows
            .iter()
            .find(|row| row.action == WindowMenuAction::Client { tag })
            .unwrap()
            .rectangle;
        let (_, action) = press_at(
            state,
            f64::from(rectangle.x + 3),
            f64::from(rectangle.y + rectangle.height / 2),
        );
        assert!(
            matches!(action, DesktopAction::RequestWindow { window: 1, request: WindowRequest::ActivateMenuEntry { tag: picked } } if picked == tag)
        );
    }
}

#[test]
fn panel_menu_viewports_keep_fractional_travel_and_old_window_state() {
    reset_panel_scroll();
    let mut state = desk_state_offering(EIGHT_MENU_ENTRIES);
    state.outputs[0].height = bar_height() * 3;
    rehome_displays(&mut state);
    let state = migrate_state(state);
    let button =
        window_buttons(shell_outputs(&state)[0], &bar_entries(&state), None, false)[0].rectangle;
    let (mut state, _) = right_press_in(state, button);
    let layout = shown_menu(&state);
    state.pointer = pt(f64::from(layout.panel.x + 4), f64::from(layout.panel.y + 4));
    let before = layout.viewport.offset;
    assert!(scroll_panel_menus(&mut state, -1.0));
    assert_eq!(
        shown_menu(&state).viewport.offset,
        (before - menu_entry_height() * 3).max(0)
    );
    set_panel_position(&mut state, layout.panel, &layout.viewport, 0.0);
    for _ in 0..100 {
        assert!(scroll_panel_menus(&mut state, 0.001));
    }
    assert_eq!(
        shown_menu(&state).viewport.offset,
        (0.3 * f64::from(menu_entry_height())).round() as i32
    );
    let mut encoded = serde_json::to_value(window_menu_state(&state).unwrap()).unwrap();
    encoded.as_object_mut().unwrap().remove("scroll");
    let old: WindowMenu = serde_json::from_value(encoded).unwrap();
    assert_eq!(old.scroll, None);
    let items = vec![
        PanelItem::Row {
            action: 1u32,
            label: "One".to_owned(),
        },
        PanelItem::Separator,
        PanelItem::Row {
            action: 2,
            label: "Two".to_owned(),
        },
    ];
    let panel = rect(0, 0, 200, menu_padding() * 2 + menu_entry_height());
    let top = place_menu_items(panel, &items, PanelEdge::Top, Some(0.0));
    let bottom = place_menu_items(panel, &items, PanelEdge::Bottom, Some(f64::from(i32::MAX)));
    assert_eq!(top.rows[0].action, 1);
    assert_eq!(bottom.rows[0].action, 2);
    assert_eq!(top.logical_rows.len(), 2);
    assert!(bottom.viewport.scrollbar.is_some());
}

fn installed_mutator_window_menu_state() -> DesktopState {
    let labels = [
        (1, "New chat"),
        (5, "Attach safe diagnostics"),
        (6, "Attach recent SeedDesk logs…"),
        (2, "Merge manager"),
        (4, "Settings"),
        (3, "Archived chats"),
    ];
    let mut state = desk_state();
    state.outputs = vec![rect(0, 0, 1280, 800)];
    rehome_displays(&mut state);
    state.windows = [1, 2]
        .into_iter()
        .map(|id| {
            let mut window = window_at(id, MUTATOR_APPLICATION_ID);
            window.title = "Mutator".to_owned();
            window.menu_entries = labels
                .iter()
                .map(|(tag, label)| WindowMenuEntry {
                    tag: *tag,
                    label: (*label).to_owned(),
                })
                .collect();
            window
        })
        .collect();
    state.focused_window = Some(2);
    let state = migrate_state(state);
    let chip = window_buttons(shell(state.outputs[0]), &bar_entries(&state), None, false)
        .into_iter()
        .find(|button| button.entry.windows == [1, 2])
        .expect("the actual Mutator chip groups its two mapped windows")
        .rectangle;
    let state = pointing_at(state, centre_of(chip));
    let row = list_row(&state, 2);
    let state = pointing_at(state, centre_of(row));
    let (mut state, action) = right_press_in(state, row);
    assert_eq!(action, DesktopAction::None);
    let menu = window_menu_state(&state).expect("secondary-click opened the target's menu");
    assert_eq!(menu.target, BarTarget::Window(2));
    assert!(!menu.whole_chip);
    let layout = shown_menu(&state);
    assert_eq!(layout.rows.len(), 20);
    assert_eq!(layout.panel.height, 2 * 6 + 20 * 30 + 3 * 7);
    assert_eq!(
        menu_labels(&layout),
        expected_window_menu_labels(
            &[
                "New chat",
                "Attach safe diagnostics",
                "Attach recent SeedDesk logs…",
                "Merge manager",
                "Settings",
                "Archived chats",
                "Pin",
            ],
            "Minimize",
            "Maximize",
            true,
            true
        )
    );
    refresh_scene(&mut state);
    state
}

#[test]
fn a_committed_mutator_window_menu_has_complete_inventory_at_installed_geometry() {
    let state = installed_mutator_window_menu_state();
    let inventory = shell_ui_inventory(&state);
    validate_widget_inventory_payload(&inventory).unwrap();
    let menus = inventory
        .nodes
        .iter()
        .enumerate()
        .filter(|(_, node)| node.role == "menu" && node.label == "Window menu")
        .collect::<Vec<_>>();
    assert_eq!(menus.len(), 1);
    let rows = inventory
        .nodes
        .iter()
        .filter(|node| {
            node.role == "menu_item"
                && node.label == "Archived chats"
                && node.parent == Some(menus[0].0)
        })
        .collect::<Vec<_>>();
    assert_eq!(rows.len(), 1);
    assert!(rows[0].interaction.enabled && rows[0].interaction.supports_press);
    let painted_centres = state
        .scene
        .iter()
        .map(|element| {
            (
                i64::from(element.rectangle.x) + i64::from(element.rectangle.width) / 2,
                i64::from(element.rectangle.y) + i64::from(element.rectangle.height) / 2,
            )
        })
        .collect::<BTreeSet<_>>();
    assert!(inventory.nodes_complete,
        "the actual 1280x800 eleven-row Mutator menu returned partial inventory with {} painted centres and {} semantic nodes; Archived chats is enabled/pressable under its exact menu",
        painted_centres.len(), inventory.nodes.len());
    assert_eq!(inventory.nodes_total, Some(inventory.nodes.len()));
}

#[test]
fn window_menu_inventory_preserves_outside_discovery_and_its_probe_bound() {
    let mut state = installed_mutator_window_menu_state();
    let inventory = shell_ui_inventory(&state);
    assert!(inventory.nodes_complete);
    for role in ["bar", "window_button", "background"] {
        assert!(
            inventory.nodes.iter().any(|node| node.role == role),
            "the open menu must retain actual outside {role} coverage"
        );
    }
    let mut decoration = state.scene[0].clone();
    decoration.pointer_opaque = false;
    decoration.rectangle.width = 1;
    decoration.rectangle.height = 1;
    let panel = shown_menu(&state).panel;
    for x in 0..5000 {
        decoration.rectangle.x = x * 3;
        decoration.rectangle.y = 1;
        assert!(!panel.contains(pt(
            f64::from(decoration.rectangle.x) / f64::from(SCENE_UNITS_PER_PIXEL),
            1.0 / f64::from(SCENE_UNITS_PER_PIXEL)
        )));
        state.scene.push(decoration.clone());
    }
    let crowded = shell_ui_inventory(&state);
    assert!(!crowded.nodes_complete);
    assert_eq!(crowded.nodes_total, None);
    assert!(crowded
        .nodes
        .iter()
        .any(|node| node.label == "Archived chats"));

    let mut malformed = installed_mutator_window_menu_state();
    malformed.outputs.push(rect(2000, 0, 0, 800));
    let inventory = shell_ui_inventory(&malformed);
    assert!(!inventory.nodes_complete);
    assert_eq!(inventory.nodes_total, None);
}

#[test]
fn window_menu_inventory_respects_preceding_point_provider_owners() {
    let mut state = installed_mutator_window_menu_state();
    state.display_change = DisplayChange::Pending {
        id: 17,
        remaining_millis: 15_000,
    };
    assert!(open_window_menu(&state).is_some());
    assert!(window_menu_inventory_regions(&state).is_none());
    refresh_scene(&mut state);
    let inventory = shell_ui_inventory(&state);
    assert!(inventory.nodes_complete);
    assert!(inventory
        .nodes
        .iter()
        .any(|node| node.label == "Display confirmation"));
    assert!(!inventory
        .nodes
        .iter()
        .any(|node| node.label == "Window menu"));

    let mut state = installed_mutator_window_menu_state();
    open_bar_menu_at(&mut state, 0);
    assert!(open_window_menu(&state).is_some());
    assert!(open_bar_menu(&state).is_some());
    assert!(window_menu_inventory_regions(&state).is_none());
    refresh_scene(&mut state);
    let inventory = shell_ui_inventory(&state);
    assert!(inventory
        .nodes
        .iter()
        .any(|node| node.label == "Menu bar settings"));
    assert!(!inventory
        .nodes
        .iter()
        .any(|node| node.label == "Window menu"));
}

#[test]
fn window_menu_inventory_partitions_the_actual_overlapping_output_owner() {
    let mut state = installed_mutator_window_menu_state();
    let panel = shown_menu(&state).panel;
    let half = Rect {
        width: panel.width / 2,
        ..panel
    };
    state.outputs.insert(0, half);
    update_generation_state(&mut state, |generation| {
        generation.window_menu.as_mut().unwrap().output = 1;
    });
    rehome_displays(&mut state);
    refresh_scene(&mut state);
    assert_eq!(shown_menu(&state).panel, panel);
    let inventory = shell_ui_inventory(&state);
    validate_widget_inventory_payload(&inventory).unwrap();
    assert!(inventory.nodes_complete);
    assert_eq!(inventory.nodes_total, Some(inventory.nodes.len()));
    let rows = inventory
        .nodes
        .iter()
        .filter(|node| node.label == "Archived chats")
        .collect::<Vec<_>>();
    assert_eq!(
        rows.len(),
        2,
        "each actual point-provider output owns its menu path"
    );
    let owners = rows
        .iter()
        .map(|row| {
            let menu = &inventory.nodes[row.parent.unwrap()];
            assert_eq!(menu.label, "Window menu");
            let output = &inventory.nodes[menu.parent.unwrap()];
            assert_eq!(output.role, "output");
            output.region.clone()
        })
        .collect::<Vec<_>>();
    for output in &state.outputs {
        assert!(owners.contains(&WidgetRegion::logical(*output)));
    }
}

#[test]
fn window_menu_inventory_keeps_a_settling_bar_boundary_inside_one_row() {
    let mut state = installed_mutator_window_menu_state();
    fix_keyboard_clock(seeddesk_core::clock::behaviour());
    ordinary_status(&state);
    let layout = shown_menu(&state);
    let row = menu_row(&layout, "Close");
    let bar_height = bar_rect(shell(state.outputs[0])).height;
    let overlap = rect(
        layout.panel.x,
        layout.panel.y,
        layout.panel.width / 2,
        row.y + row.height / 2 + bar_height - layout.panel.y,
    );
    state.outputs.insert(0, overlap);
    update_generation_state(&mut state, |generation| {
        generation.window_menu.as_mut().unwrap().output = 1;
    });
    rehome_displays(&mut state);
    state.power.battery_percent = Some(64);
    state.power.on_battery = Some(true);
    ordinary_status(&state);
    assert!(bar_targets_settling());
    assert_eq!(shown_menu(&state).panel, layout.panel);
    let bar = bar_rect(shell(overlap));
    assert!(bar.y > row.y && bar.y < row.bottom());
    refresh_scene(&mut state);
    let inventory = shell_ui_inventory(&state);
    validate_widget_inventory_payload(&inventory).unwrap();
    assert!(inventory.nodes_complete);
    assert_eq!(inventory.nodes_total, Some(inventory.nodes.len()));
    for (y, enabled) in [(row.y + row.height / 4, true), (row.bottom() - 1, false)] {
        let mut at = state.clone();
        at.pointer = pt(f64::from(overlap.x + overlap.width / 2), f64::from(y));
        let actual = pointer_widget_context(&at).0;
        let leaf = actual.nodes.last().unwrap();
        assert_eq!(leaf.label, "Close");
        assert_eq!(leaf.interactive, enabled);
        assert!(
            inventory.nodes.iter().any(|node| {
                if node.label != "Close" || node.interaction.enabled != enabled {
                    return false;
                }
                let menu = &inventory.nodes[node.parent.unwrap()];
                inventory.nodes[menu.parent.unwrap()].region == WidgetRegion::logical(overlap)
            }),
            "the exact same output/row needs its actual enabled={enabled} evidence"
        );
    }
}

#[test]
fn pending_window_identity_refreshes_without_relabeling_a_menu_in_use() {
    let catalog = program::hold_test_catalog();
    let directory = tempfile::tempdir().unwrap();
    seeddesk_atomic_file::write(directory.path().join("org.fixture.Cold.desktop"), "[Desktop Entry]\nType=Application\nName=Final Program Name\nExec=/bin/true\nActions=New;\n[Desktop Action New]\nName=New document\nExec=/bin/true --new\n").unwrap();
    let publication = catalog.pending(directory.path());
    DECLARED_PROGRAMS.with(|cache| cache.borrow_mut().clear());
    forget_window_menu_layout();
    window_metadata_button(false);
    let mut state = desk_state();
    state.windows[0].client_app_id = "org.fixture.Cold".into();
    state.windows[0].title = "Provisional window".into();
    assert_eq!(
        window_label(&state.windows[0]).as_ref(),
        "Provisional window"
    );
    assert!(!declared_program("org.fixture.Cold").unwrap().named);
    assert!(DECLARED_PROGRAMS.with(|cache| !cache.borrow().contains_key("org.fixture.Cold")));
    update_generation_state(&mut state, |generation| {
        generation.window_menu = Some(window_menu_for(1, None));
    });
    let before = shown_menu(&state);
    assert!(!menu_labels(&before)
        .iter()
        .any(|label| label == "New document"));
    state.pointer = center_of(before.panel);
    window_metadata_button(true);
    assert_eq!(shown_menu(&state), before);
    publication.publish();
    program::poll_catalog_prefetch();
    assert_eq!(
        window_label(&state.windows[0]).as_ref(),
        "Final Program Name"
    );
    assert!(declared_program("org.fixture.Cold")
        .unwrap()
        .launch
        .is_some());
    assert_eq!(
        shown_menu(&state),
        before,
        "a held press cannot acquire an arriving action"
    );
    window_metadata_button(false);
    assert_eq!(
        shown_menu(&state),
        before,
        "hover keeps the old labels and geometry after release"
    );
    state.pointer = Point { x: 1.0, y: 1.0 };
    let after = shown_menu(&state);
    assert!(menu_labels(&after)
        .iter()
        .any(|label| label == "New document"));
    state.pointer = center_of(menu_row(&after, "New document"));
    assert_eq!(shown_menu(&state), after);
    seeddesk_atomic_file::write(directory.path().join("org.fixture.Cold.desktop"), "[Desktop Entry]\nType=Application\nName=Final Program Name\nExec=/bin/true\nActions=Replacement;\n[Desktop Action Replacement]\nName=Replacement action\nExec=/bin/true --replacement\n").unwrap();
    catalog.publish(directory.path());
    program::poll_catalog_prefetch();
    let held = shown_menu(&state);
    assert_eq!(held, after);
    let action = handle_window_menu_press(&mut state, &held);
    assert_eq!(
        expect_launch(&action).parameters[DESKTOP_ENTRY_COMMAND_PARAMETER],
        b"exec '/bin/true' '--new'"
    );
    update_generation_state(&mut state, |generation| generation.window_menu = None);
    assert!(open_window_menu(&state).is_none());
}

#[test]
fn pending_window_identity_does_not_probe_a_picture() {
    let catalog = program::hold_test_catalog();
    let directory = tempfile::tempdir().unwrap();
    let _publication = catalog.pending(directory.path());
    let probes = std::cell::Cell::new(0);
    let described = resolve_declared_program_with("org.fixture.Unresolved", true, |_| {
        probes.set(probes.get() + 1);
        true
    });
    assert_eq!(
        probes.get(),
        0,
        "a provisional identity must not walk icon directories"
    );
    assert!(matches!(described.mark, WindowMark::Art(WindowIcon::Plain)));
    assert!(described.launch.is_none());
}

#[test]
fn panel_menu_offsets_clamp_across_output_resize_without_resetting() {
    let _home = desktop_session(&[(b"beta", false)]);
    for window in [false, true] {
        reset_panel_scroll();
        forget_window_menu_layout();
        let mut state = desk_state_offering(EIGHT_MENU_ENTRIES);
        state.outputs[0].height = bar_height() * 2;
        rehome_displays(&mut state);
        state = migrate_state(state);
        update_generation_state(&mut state, |generation| {
            if window {
                generation.window_menu = Some(window_menu_for(1, Some(pt(50.0, 5.0))));
            } else {
                generation.desktop_menu = Some(DesktopMenu {
                    output: 0,
                    at: Point { x: 50.0, y: 5.0 },
                    entry: Some(b"beta".to_vec()),
                    selected: None,
                });
            }
        });
        let (panel, viewport) = active_panel_viewports(&state).remove(0);
        assert!(viewport.content > viewport.extent);
        set_panel_position(&mut state, panel, &viewport, f64::from(i32::MAX));
        let before = active_panel_viewports(&state)[0].1.offset;
        state.outputs[0].height += bar_height();
        rehome_displays(&mut state);
        state = migrate_state(state);
        let (panel, viewport) = active_panel_viewports(&state).remove(0);
        let maximum = (viewport.content - viewport.extent).max(0);
        assert!(
            maximum > 0 && maximum < before,
            "the larger output still overflows: {viewport:?}"
        );
        assert_eq!(
            viewport.offset, maximum,
            "resize clamps rather than returning to the initial view"
        );
        refresh_scene(&mut state);
        assert_eq!(
            panel_offset(panel, 0.0).round() as i32,
            maximum,
            "the new rectangle retains the clamped offset"
        );
    }
}

#[test]
fn window_menu_inventory_probes_do_not_release_a_resting_pointer_hold() {
    forget_window_menu_layout();
    window_metadata_button(false);
    let mut state = desk_state_offering(&[(1, "Original action")]);
    update_generation_state(&mut state, |generation| {
        generation.window_menu = Some(window_menu_for(1, Some(pt(300.0, 200.0))));
    });
    synchronize_window_menu(&state);
    let before = open_window_menu(&state).unwrap().1;
    state.pointer = center_of(before.panel);
    synchronize_window_menu(&state);
    state.windows[0].menu_entries.push(WindowMenuEntry {
        tag: 2,
        label: "An arriving action with a much wider caption".into(),
    });
    synchronize_window_menu(&state);
    assert_eq!(open_window_menu(&state).unwrap().1, before);
    let _ = shell_ui_inventory_within(&state, 256, false);
    assert_eq!(
        open_window_menu(&state).unwrap().1,
        before,
        "synthetic inventory pointers cannot publish the pending layout"
    );
    state.pointer = Point { x: 1.0, y: 1.0 };
    synchronize_window_menu(&state);
    let after = open_window_menu(&state).unwrap().1;
    assert!(menu_labels(&after)
        .iter()
        .any(|label| label.contains("arriving action")));
    assert_ne!(
        after, before,
        "real pointer departure publishes the pending view"
    );
    forget_window_menu_layout();
}

#[test]
fn presentation_menus_restore_the_minimized_family() {
    for label in ["Maximize", "Unmaximize", "Fullscreen", "Leave fullscreen"] {
        let mut state = dialog_desk();
        if label == "Unmaximize" {
            maximize_window(&mut state, 1);
        }
        if label == "Leave fullscreen" {
            fullscreen_window(&mut state, 1);
        }
        minimize_window(&mut state, 1);
        assert!(window_membership(&state, 1).minimized && window_membership(&state, 3).minimized);
        let (state, _) = right_press_in(state.clone(), window_button(&state, 1));
        let layout = shown_menu(&state);
        let (state, action) = press_in(state, menu_row(&layout, label));
        assert_eq!(action, DesktopAction::None);
        for member in [1, 3] {
            assert!(
                presentation(&state, member).shown,
                "{label} leaves family member {member} hidden"
            );
            assert!(!window_membership(&state, member).minimized);
        }
        assert_eq!(presentation(&state, 1).maximized, label == "Maximize");
        assert_eq!(presentation(&state, 1).fullscreen, label == "Fullscreen");
    }
}
