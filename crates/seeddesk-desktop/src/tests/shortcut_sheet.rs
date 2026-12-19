// The Start menu's Keyboard shortcuts heading, Super+K: every binding a press
// reaches, beside the keys that press it, each runnable from the list.
mod shortcut_sheet_tests {
    use super::*;

    /// A desktop on the US layout, so key positions read as the keys printed
    /// on them.
    fn state() -> DesktopState {
        let mut s = click_focus_state();
        s.keyboard.policy = Some(KeyboardPolicy {
            rules: "evdev".into(),
            model: "pc105".into(),
            layout: "us".into(),
            variant: String::new(),
            options: String::new(),
            ..desktop_policy().keyboard
        });
        s.keyboard.group = 0;
        s
    }

    fn logo() -> ShortcutModifiers {
        MOD_SUPER
    }

    /// One whole press and release, as fingers make it: a press of a key
    /// still down is that key repeating, never the shortcut a second time.
    fn tap(
        s: DesktopState,
        code: u32,
        modifiers: ShortcutModifiers,
    ) -> (DesktopState, DesktopAction, bool) {
        let (s, action, consumed) = press_key(s, modifiers, code);
        let (s, _, _) = key_event(s, key_press(code).mods(modifiers).released());
        (s, action, consumed)
    }

    fn bind(s: &mut DesktopState, id: &str, trigger: &str) {
        handle_desktop_shortcut_management(s, 41, "change", id, 0);
        settle_application_shortcuts(s, 500_000, false);
        choose_desktop_trigger(s, trigger.into(), false);
        finish_desktop_shortcut_prompt(s, true);
    }

    fn listed() -> Vec<(String, Option<String>, MenuFilter)> {
        let items = menu_items();
        let layout = menu_layout(shell(output())).expect("the menu must lay out on this screen");
        layout
            .matched
            .iter()
            .map(|index| {
                let item = &items[*index];
                (
                    item.name.to_string(),
                    item.keys.as_deref().map(str::to_owned),
                    item.filter,
                )
            })
            .collect()
    }

    fn keys_of(listed: &[(String, Option<String>, MenuFilter)], name: &str) -> Option<String> {
        listed
            .iter()
            .find(|(listed, _, _)| listed == name)
            .and_then(|(_, keys, _)| keys.clone())
    }

    #[test]
    fn super_k_opens_start_on_the_keyboard_shortcuts_and_puts_it_away_again() {
        let (s, _, consumed) = tap(state(), SHORTCUT_SHEET_EVDEV_CODE, logo());
        assert!(consumed, "Super+K is the desktop's");
        assert!(open_menu_output(&s).is_some());
        assert_eq!(menu_session().filter, MenuFilter::Shortcuts);
        assert!(menu_rail_filters(&menu_items()).contains(&MenuFilter::Shortcuts));
        let (s, _, consumed) = tap(s, SHORTCUT_SHEET_EVDEV_CODE, logo());
        assert!(consumed);
        assert!(
            open_menu_output(&s).is_none(),
            "a second Super+K puts the menu away"
        );
    }

    #[test]
    fn super_k_turns_a_menu_open_on_programs_to_the_keyboard_shortcuts() {
        let s = open_menu(state());
        assert_eq!(menu_session().filter, MenuFilter::All);
        let (s, _, _) = tap(s, SHORTCUT_SHEET_EVDEV_CODE, logo());
        assert!(open_menu_output(&s).is_some());
        assert_eq!(menu_session().filter, MenuFilter::Shortcuts);
    }

    #[test]
    fn the_sheet_lists_every_working_binding_with_the_keys_that_press_it() {
        let (_s, _, _) = tap(state(), SHORTCUT_SHEET_EVDEV_CODE, logo());
        let listed = listed();
        assert!(listed
            .iter()
            .all(|(_, keys, filter)| keys.is_some() && *filter == MenuFilter::Shortcuts));
        assert_eq!(keys_of(&listed, "Lock").as_deref(), Some("Super+L"));
        assert_eq!(
            keys_of(&listed, "Show keyboard shortcuts").as_deref(),
            Some("Super+K")
        );
        // Bound actions Start does not list as actions still have their keys.
        assert_eq!(
            keys_of(&listed, "Open the clipboard history").as_deref(),
            Some("Super+V")
        );
        assert_eq!(
            keys_of(&listed, "Open SeedTerm").as_deref(),
            Some("Super+Q")
        );
        assert!(
            !listed
                .iter()
                .any(|(name, _, _)| name == "Fullscreen on or off"),
            "an action without keys or a swipe is not on the sheet"
        );
        // An action a swipe does but no key presses stands there beside its
        // swipe alone.
        assert!(listed
            .iter()
            .filter(|(name, _, _)| name == "Maximize or restore window")
            .all(|(_, keys, _)| keys.as_deref() == Some("Swipe up with four fingers")));
    }

    #[test]
    fn a_rebound_action_shows_its_new_keys_and_an_unbound_one_gains_a_row() {
        let mut s = state();
        bind(&mut s, "lock", "CTRL+F8");
        bind(&mut s, "maximize", "CTRL+F9");
        let (_s, _, _) = tap(s, SHORTCUT_SHEET_EVDEV_CODE, logo());
        let listed = listed();
        assert_eq!(keys_of(&listed, "Lock").as_deref(), Some("Ctrl+F8"));
        assert_eq!(
            keys_of(&listed, "Maximize or restore window").as_deref(),
            Some("Ctrl+F9")
        );
    }

    #[test]
    fn typing_on_the_sheet_finds_a_row_by_its_name_or_its_keys() {
        let (s, _, _) = tap(state(), SHORTCUT_SHEET_EVDEV_CODE, logo());
        let s = type_query(s, "super+k");
        assert_eq!(
            listed()
                .iter()
                .map(|(name, _, _)| name.as_str())
                .collect::<Vec<_>>(),
            ["Show keyboard shortcuts"]
        );
        drop(s);
    }

    #[test]
    fn enter_on_a_row_of_the_sheet_runs_what_its_keys_run() {
        let (s, _, _) = tap(state(), SHORTCUT_SHEET_EVDEV_CODE, logo());
        let s = type_query(s, "lock");
        assert_eq!(listed()[0].0, "Lock");
        let (s, _, consumed) = press_key(s, MOD_NONE, RETURN_EVDEV_CODE);
        assert!(consumed);
        assert!(generation_state(&s).locked());
        assert!(open_menu_output(&s).is_none());
    }

    #[test]
    fn a_search_under_all_programs_shows_each_action_once_beside_its_keys() {
        let s = type_query(open_menu(state()), "lock");
        let listed = listed();
        let locks = listed
            .iter()
            .filter(|(name, _, _)| name == "Lock")
            .collect::<Vec<_>>();
        assert_eq!(
            locks.len(),
            1,
            "the sheet's rows stand under their own heading alone"
        );
        assert_eq!(locks[0].1.as_deref(), Some("Super+L"));
        assert_eq!(locks[0].2, MenuFilter::Actions);
        drop(s);
    }

    #[test]
    fn the_catalogue_runs_the_sheet_so_seeddesk_action_and_a_rebound_key_reach_it() {
        let mut s = state();
        let action = catalogue_action(&s, "keyboard-shortcuts").expect("the sheet is an action");
        assert_eq!(action.command, DesktopCommand::ShortcutSheet);
        assert!(action.start, "a search for keys in Start finds the sheet");
        run_desktop_command(&mut s, action.command, None);
        assert!(open_menu_output(&s).is_some());
        assert_eq!(menu_session().filter, MenuFilter::Shortcuts);
    }
}
