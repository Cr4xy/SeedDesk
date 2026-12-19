mod desktop_action_tests {
    use super::*;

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
    fn key(code: u32, modifiers: ShortcutModifiers) -> KeyPress {
        key_press(code).mods(modifiers)
    }
    fn ctrl() -> ShortcutModifiers {
        MOD_CTRL
    }
    fn flattened(a: DesktopAction) -> Vec<DesktopAction> {
        flatten_actions(a)
    }
    #[track_caller]
    fn answer(a: DesktopAction, request: u64) -> serde_json::Value {
        decode_service_reply_for(&a, request)
    }
    fn bind(s: &mut DesktopState, id: &str, trigger: &str) {
        handle_desktop_shortcut_management(s, 41, "change", id, 0);
        settle_application_shortcuts(s, 500_000, false);
        choose_desktop_trigger(s, trigger.into(), false);
        assert!(generation_state(s)
            .application_shortcuts
            .prompt
            .as_ref()
            .unwrap()
            .candidate
            .is_none());
        finish_desktop_shortcut_prompt(s, true);
    }
    fn actions(s: &mut DesktopState, body: serde_json::Value) -> serde_json::Value {
        let body = serde_json::to_vec(&body).unwrap();
        answer(handle_desktop_actions_service(s, 7, &body, false), 7)
    }

    #[test]
    fn a_search_in_start_reaches_desktop_actions_but_the_unsearched_list_stays_programs() {
        let state = open_menu(click_focus_state());
        assert!(!listed_names()
            .iter()
            .any(|name| name == "Maximize or restore window"));
        let _state = type_query(state, "maximize");
        assert!(listed_names()
            .iter()
            .any(|name| name == "Maximize or restore window"));
    }

    #[test]
    fn choosing_an_action_in_start_does_what_its_key_does() {
        let mut s = click_focus_state();
        let action = activate_menu_action(
            &mut s,
            MenuAction::Desktop(DesktopCommand::Lock),
            shell(output()),
            &[],
        );
        assert!(generation_state(&s).locked());
        assert!(open_menu_output(&s).is_none());
        drop(action);
    }

    fn tap(
        s: DesktopState,
        code: u32,
        modifiers: ShortcutModifiers,
    ) -> (DesktopState, DesktopAction, bool) {
        let (s, action, consumed) = press_key(s, modifiers, code);
        let (s, _, _) = key_event(
            s,
            KeyPress {
                state: ShortcutKeyState::Released,
                ..key(code, modifiers)
            },
        );
        (s, action, consumed)
    }

    #[test]
    fn a_rebound_desktop_switch_reaches_its_own_desktop_whatever_the_key() {
        let mut s = state();
        bind(&mut s, "desktop-3", "CTRL+F9");
        let (s, _, consumed) = tap(s, 67, ctrl());
        assert!(consumed);
        assert_eq!(active_virtual_desktop(&s), 2);
        // The default it replaced is the application's own key again.
        let logo = MOD_SUPER;
        let (s, _, consumed) = tap(s, DESKTOP_EVDEV_CODES[2], logo);
        assert!(!consumed);
        assert_eq!(active_virtual_desktop(&s), 2);
    }

    #[test]
    fn a_catalogue_action_without_a_default_key_runs_once_bound() {
        let s = state();
        let (mut s, _, consumed) = tap(s, 67, ctrl());
        assert!(!consumed, "an unbound action takes no key");
        bind(&mut s, "maximize", "CTRL+F9");
        let (s, _, consumed) = tap(s, 67, ctrl());
        assert!(consumed);
        assert!(window_is_maximized(&s, 1));
        let (s, _, consumed) = tap(s, 67, ctrl());
        assert!(consumed);
        assert!(!window_is_maximized(&s, 1));
    }

    #[test]
    fn saved_commands_are_offered_bound_run_and_removed() {
        let mut s = state();
        let reply = answer(
            handle_desktop_command_management(
                &mut s,
                41,
                "add-command",
                "",
                "Notes",
                "gedit '~/a b.txt' --new-window",
                false,
            ),
            41,
        );
        assert!(reply["reason"].is_null(), "{reply}");
        let saved = persistent_state(&s).custom_commands.clone();
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].id(), "command-1");
        let (rows, _) = desktop_rows(&s);
        let row = rows.iter().find(|r| r["id"] == "command-1").unwrap();
        assert_eq!(row["kind"], "command");
        assert_eq!(row["description"], "Notes");
        assert_eq!(row["command"], "gedit '~/a b.txt' --new-window");
        assert!(catalogue(&s).iter().any(|a| a.id == "command-1" && a.start));

        bind(&mut s, "command-1", "CTRL+F9");
        let (launched, consumed) = handle_key(&mut s, key(67, ctrl()), None);
        assert!(consumed);
        assert!(flattened(launched).iter().any(|a| matches!(a,
            DesktopAction::LaunchApplication { application_id, .. } if application_id == DESKTOP_ENTRY_APPLICATION_ID)));

        handle_desktop_command_management(&mut s, 41, "remove-command", "command-1", "", "", false);
        assert!(persistent_state(&s).custom_commands.is_empty());
        assert!(!persistent_state(&s)
            .desktop_shortcuts
            .0
            .contains_key("command-1"));
    }

    /// A saved command may use the clipboard while it has no focused
    /// window, as a clipboard tool with no window of its own must. One run
    /// in a terminal opens a terminal, which is given nothing extra.
    #[test]
    fn only_a_saved_command_without_a_terminal_keeps_the_clipboard_without_focus() {
        for terminal in [false, true] {
            let mut s = state();
            handle_desktop_command_management(
                &mut s,
                41,
                "add-command",
                "",
                "Translate",
                "translate-clipboard --quiet",
                terminal,
            );
            bind(&mut s, "command-1", "CTRL+F9");
            let (launched, consumed) = handle_key(&mut s, key(67, ctrl()), None);
            assert!(consumed);
            let grants: Vec<bool> = flattened(launched)
                .into_iter()
                .filter_map(|a| match a {
                    DesktopAction::LaunchApplication {
                        clipboard_without_focus,
                        ..
                    } => Some(clipboard_without_focus),
                    _ => None,
                })
                .collect();
            if terminal {
                assert!(
                    !grants.contains(&true),
                    "a terminal was given the clipboard"
                );
            } else {
                assert_eq!(grants, [true]);
            }
        }
    }

    /// Direct saved commands use third-party desktop tools (screenshot pipeline, launcher, region
    /// picker) without prompting because the user explicitly chose them; commands run in a terminal
    /// open a normal terminal whose programs still prompt.
    #[test]
    fn only_a_saved_command_without_a_terminal_uses_desktop_tools_without_asking() {
        for terminal in [false, true] {
            let mut s = state();
            handle_desktop_command_management(
                &mut s,
                41,
                "add-command",
                "",
                "Screenshot",
                "grim -g region.png",
                terminal,
            );
            bind(&mut s, "command-1", "CTRL+F9");
            let (launched, consumed) = handle_key(&mut s, key(67, ctrl()), None);
            assert!(consumed);
            let grants: Vec<bool> = flattened(launched)
                .into_iter()
                .filter_map(|a| match a {
                    DesktopAction::LaunchApplication { desktop_tools, .. } => Some(desktop_tools),
                    _ => None,
                })
                .collect();
            if terminal {
                assert!(!grants.contains(&true), "a terminal was given the tools");
            } else {
                assert_eq!(grants, [true]);
            }
        }
    }

    #[test]
    fn a_shell_line_is_refused_with_what_to_do_instead() {
        let mut s = state();
        let reply = answer(
            handle_desktop_command_management(
                &mut s,
                41,
                "add-command",
                "",
                "Count",
                "ls | wc -l",
                false,
            ),
            41,
        );
        assert!(reply["reason"]
            .as_str()
            .unwrap()
            .contains("without a shell"));
        assert!(persistent_state(&s).custom_commands.is_empty());
        let reply = answer(
            handle_desktop_command_management(&mut s, 41, "add-command", "", " ", "true", false),
            41,
        );
        assert_eq!(reply["reason"], "Give the command a name.");
    }

    #[test]
    fn command_lines_split_into_words_without_a_shell() {
        let home = Path::new("/home/person");
        assert_eq!(
            command_arguments(r#"prog 'a b' "c \"d\"" e\ f ~/x '~/y' ~"#, home).unwrap(),
            [
                "prog",
                "a b",
                "c \"d\"",
                "e f",
                "/home/person/x",
                "~/y",
                "/home/person"
            ]
        );
        assert_eq!(
            command_arguments("firefox https://example.org/?q=1#top", home).unwrap(),
            ["firefox", "https://example.org/?q=1#top"]
        );
        for refused in ["a | b", "a > b", "echo $HOME", "'open", "", "   ", "x\\"] {
            assert!(
                command_arguments(refused, home).is_err(),
                "{refused:?} must be refused"
            );
        }
    }

    #[test]
    fn seeddesk_action_lists_and_runs_the_catalogue() {
        let mut s = state();
        let listed = actions(
            &mut s,
            serde_json::json!({"service":"desktop_actions","version":1,"operation":"list"}),
        );
        let entries = listed["actions"].as_array().unwrap();
        let lock = entries.iter().find(|a| a["id"] == "lock").unwrap();
        assert_eq!(lock["name"], "Lock");
        assert!(lock["shortcut"].is_string(), "{lock}");
        let maximize = entries.iter().find(|a| a["id"] == "maximize").unwrap();
        assert!(maximize["shortcut"].is_null());
        assert!(entries.iter().any(|a| a["id"] == "desktop-2"));

        let missing = actions(
            &mut s,
            serde_json::json!({"service":"desktop_actions","version":1,"operation":"run","id":"nothing"}),
        );
        assert_eq!(missing["result"], "refused");

        let done = actions(
            &mut s,
            serde_json::json!({"service":"desktop_actions","version":1,"operation":"run","id":"lock"}),
        );
        assert_eq!(done["result"], "done");
        assert!(generation_state(&s).locked());
        // Nothing is run behind the lock screen.
        let behind = actions(
            &mut s,
            serde_json::json!({"service":"desktop_actions","version":1,"operation":"run","id":"maximize"}),
        );
        assert_eq!(behind["result"], "refused");
        assert!(!window_is_maximized(&s, 1));

        let newer = actions(
            &mut s,
            serde_json::json!({"service":"desktop_actions","version":2,"operation":"list"}),
        );
        assert_eq!(newer["result"], "refused");
    }

    #[test]
    fn saved_commands_survive_validation_and_bad_ones_are_refused() {
        let mut s = state();
        handle_desktop_command_management(&mut s, 41, "add-command", "", "Editor", "gedit", true);
        assert!(validate_desktop_shortcuts(&s).is_ok());
        update_persistent_state(&mut s, |p| {
            let first = p.custom_commands[0].clone();
            p.custom_commands.push(first);
        });
        assert!(validate_desktop_shortcuts(&s).is_err());
    }

    #[test]
    fn a_place_an_app_declares_is_found_in_start_and_opens_that_app_there() {
        let mut settings = catalog_app(SETTINGS_APPLICATION_ID, 800, 600);
        settings.title = "Settings".into();
        settings.places = vec![RepositoryPlace {
            section: "keyboard-typing".into(),
            title: "Keyboard typing".into(),
            keywords: vec!["repeat".into()],
            locales: Default::default(),
        }];
        let held = hold_catalog(vec![settings]);
        let mut s = state();
        s.repository_catalog_id = held.identity.clone();
        let place = catalogue(&s)
            .into_iter()
            .find(|a| a.id == "open-settings--keyboard-typing")
            .expect("the place is in the catalogue");
        assert_eq!(place.name, "Keyboard typing");
        assert_eq!(place.place, "Settings");
        assert!(place.search.contains("repeat"));
        let launched = run_desktop_command(&mut s, place.command, None);
        assert!(flattened(launched).iter().any(|a| matches!(a,
            DesktopAction::LaunchApplication { application_id, .. } if application_id == SETTINGS_APPLICATION_ID)));
        // Binding one is the same as binding any other action.
        let (rows, _) = desktop_rows(&s);
        assert!(rows
            .iter()
            .any(|r| r["id"] == "open-settings--keyboard-typing" && r["kind"] == "desktop"));
    }

    #[test]
    fn a_repository_apps_place_row_names_its_repository() {
        let keyrings = || RepositoryPlace {
            section: "keyrings".into(),
            title: "Keyrings".into(),
            keywords: Vec::new(),
            locales: Default::default(),
        };
        let mut settings = catalog_app(SETTINGS_APPLICATION_ID, 800, 600);
        settings.title = "Settings".into();
        settings.places = vec![keyrings()];
        let mut preferences = catalog_app("garden-preferences", 800, 600);
        preferences.repository = Some("garden".to_owned());
        preferences.title = "Preferences".into();
        preferences.places = vec![keyrings()];
        let _held = hold_catalog(vec![settings, preferences]);
        let rows = start_menu_actions();
        let place = |application: &str| {
            rows.iter()
                .find(|row| {
                    matches!(row.action, MenuAction::Desktop(DesktopCommand::Place { application: index, .. })
                        if catalog_applications()[index].id == application)
                })
                .unwrap_or_else(|| panic!("{application}'s place is listed"))
        };
        let garden = place("garden-preferences");
        assert_eq!(&*garden.name, "Keyrings");
        assert_eq!(garden.repository.as_deref(), Some("garden"));
        let own = place(SETTINGS_APPLICATION_ID);
        assert_eq!(&*own.name, "Keyrings");
        assert_eq!(own.repository, None);
    }

    fn start_rows() -> Vec<(String, String)> {
        let items = menu_items();
        let layout = menu_layout(shell(output())).expect("the menu lays out on this screen");
        layout
            .matched
            .iter()
            .map(|index| {
                (
                    items[*index].name.to_string(),
                    items[*index].detail.to_string(),
                )
            })
            .collect()
    }

    fn enter(s: DesktopState) -> DesktopState {
        let (s, _, consumed) = press_key(s, MOD_NONE, RETURN_EVDEV_CODE);
        assert!(consumed, "Enter at the menu is the menu's");
        s
    }

    #[test]
    fn typing_what_to_turn_off_finds_the_quick_action_named_for_what_it_does() {
        crate::system_status::stand_in(crate::system_status::SystemStatus {
            network: crate::system_status::NetworkStatus {
                checked: true,
                service: true,
                ..Default::default()
            },
            bluetooth: crate::system_status::BluetoothStatus {
                checked: true,
                ..Default::default()
            },
        });
        let s = type_query(open_menu(state()), "wifi off");
        let rows = start_rows();
        assert_eq!(
            rows.first().map(|(name, _)| name.as_str()),
            Some("Turn Wi-Fi off"),
            "{rows:?}"
        );
        let s = enter(s);
        assert_eq!(
            crate::system_status::asked_radios(),
            (Some(false), None),
            "the radio is asked off, and nothing else"
        );
        let _ = type_query(open_menu(s), "bluetooth");
        assert!(
            !start_rows()
                .iter()
                .any(|(name, _)| name.starts_with("Turn Bluetooth")),
            "a machine without an adapter offers no Bluetooth switch"
        );
    }

    #[test]
    fn do_not_disturb_turns_over_and_start_names_the_way_it_would_turn() {
        let s = type_query(open_menu(state()), "disturb");
        assert_eq!(start_rows()[0].0, "Turn Do Not Disturb on");
        let s = enter(s);
        assert!(persistent_state(&s).do_not_disturb);
        let s = type_query(open_menu(s), "do not disturb off");
        assert_eq!(start_rows()[0].0, "Turn Do Not Disturb off");
        let s = enter(s);
        assert!(!persistent_state(&s).do_not_disturb);
    }

    #[test]
    fn every_theme_can_be_chosen_from_start_and_the_one_in_use_says_so() {
        let mut s = state();
        let current = seeddesk_ui::appearance::current()
            .preferences
            .theme
            .as_str()
            .to_owned();
        let themes = seeddesk_ui::appearance::theme::repository::available();
        assert!(themes.themes.len() > 1, "more than one theme ships");
        let other = themes
            .themes
            .iter()
            .position(|theme| theme.reference != current)
            .expect("a theme that is not in use");
        let action = catalogue(&s)
            .into_iter()
            .find(|action| action.command == DesktopCommand::Theme(other))
            .expect("each theme is in the catalogue");
        assert!(action.id.starts_with("theme-"));
        let scheme = match themes.themes[other].theme.scheme {
            seeddesk_ui::appearance::theme::Scheme::Dark => "dark",
            seeddesk_ui::appearance::theme::Scheme::Light => "light",
        };
        assert!(action.search.contains(scheme), "{}", action.search);
        let _ = run_desktop_command(&mut s, action.command, None);
        assert_eq!(
            CHOSEN_THEME.with(|chosen| chosen.borrow().clone()),
            Some(themes.themes[other].reference.clone())
        );
        let in_use = themes
            .themes
            .iter()
            .find(|theme| theme.reference == current)
            .expect("the theme in use is available")
            .theme
            .label
            .clone();
        let _ = type_query(open_menu(s), &in_use.to_lowercase());
        assert!(
            start_rows()
                .iter()
                .any(|(name, detail)| name.contains(&in_use) && detail.ends_with("in use now")),
            "{:?}",
            start_rows()
        );
    }
}
