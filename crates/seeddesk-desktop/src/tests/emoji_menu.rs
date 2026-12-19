fn press_super_period(state: DesktopState) -> (DesktopState, DesktopAction, bool) {
    press_key(state, MOD_SUPER, EMOJI_EVDEV_CODE)
}

fn typing_window_state() -> DesktopState {
    let mut state = click_focus_state();
    state.input_routing.keyboard_target = Some(seeddesk_core::desktop_protocol::KeyInputLease {
        target: seeddesk_core::desktop_protocol::KeyInputTarget::Window {
            window: 7,
            client_connection: 11,
        },
        epoch: 3,
        keyboard_epoch: 5,
    });
    state
}

#[test]
fn super_period_opens_the_menu_on_the_emoji_heading_and_puts_it_away_again() {
    let (state, action, consumed) = press_super_period(typing_window_state());
    assert!(consumed, "Super+period is the desktop's");
    assert!(actions_besides_policy(action).is_empty());
    assert!(open_menu_output(&state).is_some());
    assert_eq!(menu_session().filter, MenuFilter::Emoji);
    assert!(menu_rail_filters(&menu_items()).contains(&MenuFilter::Emoji));
    let (state, _, _) = key_event(
        state,
        key_press(EMOJI_EVDEV_CODE).mods(MOD_SUPER).released(),
    );
    let (state, _, consumed) = press_super_period(state);
    assert!(consumed);
    assert!(
        open_menu_output(&state).is_none(),
        "a second Super+period puts the menu away"
    );
}

#[test]
fn the_emoji_heading_leaves_the_windows_own_field_active() {
    reset_menu_session();
    let mut state = typing_window_state();
    update_generation_state(&mut state, |generation| generation.menu_output = Some(0));
    assert!(
        matches!(
            settle_shell_text_input(&state),
            DesktopAction::SetTextInput { context: Some(_) }
        ),
        "the menu's search claims an input method under other headings"
    );
    update_menu_session(|session| session.filter = MenuFilter::Emoji);
    assert_eq!(
        settle_shell_text_input(&state),
        DesktopAction::SetTextInput { context: None },
        "searching the emoji gives the window's field back"
    );
    // The menu still types its own search.
    let _state = type_query(state, "cat");
    assert_eq!(menu_session().query(), "cat");
}

#[test]
fn the_unsearched_heading_lists_base_emoji_in_unicode_order() {
    let (_state, _, _) = press_super_period(typing_window_state());
    let names = listed_names();
    assert_eq!(names[0], "Grinning face");
    assert!(
        names.len() > 1800,
        "every base emoji is listed: {}",
        names.len()
    );
    assert!(
        !names.iter().any(|name| name.contains("skin tone")),
        "skin tones answer a search instead of crowding the list"
    );
    let standing = &menu_items()[menu_layout(shell(output()))
        .unwrap()
        .selected_item()
        .unwrap()];
    assert_eq!(menu_emoji(standing.action), Some("😀"));
    assert!(standing.detail.contains("Enter types it"));
}

#[test]
fn every_typed_word_narrows_the_emoji_and_finds_their_skin_tones() {
    let (state, _, _) = press_super_period(typing_window_state());
    let state = type_query(state, "thumbs up medium");
    let _ = state;
    // Each typed word begins a word of the name: "medium" also begins the
    // two tones either side of it.
    assert_eq!(
        listed_names(),
        [
            "Thumbs up: medium-light skin tone",
            "Thumbs up: medium skin tone",
            "Thumbs up: medium-dark skin tone"
        ]
    );
    reset_menu_session();
    let (state, _, _) = press_super_period(typing_window_state());
    // German words answer in an English desktop too: the person searches in
    // whichever language they think of the emoji in.
    let _state = type_query(state, "rotes herz");
    let items = menu_items();
    let layout = menu_layout(shell(output())).unwrap();
    let found = layout
        .matched
        .iter()
        .filter_map(|index| menu_emoji(items[*index].action))
        .collect::<Vec<_>>();
    assert_eq!(found.first(), Some(&"❤️"), "{found:?}");
}

#[test]
fn return_types_the_standing_emoji_into_the_window_holding_the_keyboard() {
    let state = typing_window_state();
    let lease = state.input_routing.keyboard_target.unwrap();
    let (state, _, _) = press_super_period(state);
    let state = type_query(state, "party popper");
    let (state, action, consumed) = press_key(state, MOD_NONE, RETURN_EVDEV_CODE);
    assert!(consumed);
    assert_eq!(
        actions_besides_policy(action),
        [DesktopAction::InputRouting {
            input: seeddesk_core::desktop_protocol::InputRoutingAction::InsertText {
                text: "🎉".into(),
                target: lease,
            },
        }]
    );
    assert!(open_menu_output(&state).is_none());
}

#[test]
fn with_no_program_window_to_type_into_the_emoji_goes_to_the_clipboard() {
    let mut state = click_focus_state();
    state.input_routing.keyboard_target = Some(seeddesk_core::desktop_protocol::KeyInputLease {
        target: seeddesk_core::desktop_protocol::KeyInputTarget::Generation,
        epoch: 1,
        keyboard_epoch: 1,
    });
    let (state, _, _) = press_super_period(state);
    let (_state, action, _) = press_key(state, MOD_NONE, RETURN_EVDEV_CODE);
    assert_eq!(
        actions_besides_policy(action),
        [copy_text_action("😀".to_owned())]
    );
}

#[test]
fn emoji_stand_under_their_own_heading_alone() {
    let _state = open_menu(typing_window_state());
    assert!(!menu_filter_admits(MenuFilter::All, MenuFilter::Emoji));
    assert!(!listed_names().iter().any(|name| name == "Grinning face"));
    let mut state = typing_window_state();
    let action = catalogue_action(&state, "emoji")
        .expect("a rebound key and seeddesk-action reach the emoji");
    assert_eq!(action.command, DesktopCommand::Emoji);
    assert!(
        !action.start,
        "Start's rail already holds the Emoji heading"
    );
    run_desktop_command(&mut state, action.command, None);
    assert_eq!(menu_session().filter, MenuFilter::Emoji);
}
