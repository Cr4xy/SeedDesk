mod window_rule_tests {
    use super::*;

    fn program_window(id: u64, program: &str) -> DesktopWindow {
        DesktopWindow {
            client_app_id: program.to_owned(),
            ..opened_window(id, None, 400, 300)
        }
    }

    fn rule(program: &str) -> WindowRule {
        WindowRule {
            program: PinnedProgram::Declared(program.to_owned()),
            desktop: None,
            display: None,
            placement: RulePlacement::Usual,
            keep_above: false,
        }
    }

    fn ruled_desk(rules: Vec<WindowRule>) -> DesktopState {
        let mut state = arrangement_state();
        state.windows.clear();
        state.focused_window = None;
        update_persistent_state(&mut state, |persistent| persistent.window_rules = rules);
        migrate_state(state)
    }

    fn open(mut state: DesktopState, window: DesktopWindow) -> DesktopState {
        state.windows.push(window);
        migrate_state(state)
    }

    fn membership(state: &DesktopState, window: u64) -> VirtualDesktopWindow {
        owned_generation_state(state).desktops.windows[&window]
    }

    #[test]
    fn a_ruled_program_opens_on_its_desktop_above_the_others_and_others_open_as_usual() {
        let mut calculator = rule("org.gnome.Calculator");
        calculator.desktop = Some(2);
        calculator.keep_above = true;
        let state = ruled_desk(vec![calculator]);
        let state = open(state, program_window(1, "org.gnome.Calculator"));
        let state = open(state, program_window(2, "org.gnome.TextEditor"));
        let ruled = membership(&state, 1);
        assert_eq!(ruled.desktop, 1, "the rule's desktop 2 is the second");
        assert!(ruled.keep_above, "the rule keeps it above the others");
        assert!(
            !window(&state, 1).presentation.shown,
            "a window sent to another desktop is not shown on this one"
        );
        let usual = membership(&state, 2);
        assert_eq!(usual.desktop, 0, "a program without a rule opens here");
        assert!(!usual.keep_above);
    }

    fn window(state: &DesktopState, id: u64) -> &DesktopWindow {
        state
            .windows
            .iter()
            .find(|window| window.id == id)
            .expect("the window is still there")
    }

    #[test]
    fn a_rule_is_applied_once_and_the_person_may_move_the_window_afterwards() {
        let mut left = rule("org.gnome.Calculator");
        left.placement = RulePlacement::Left;
        let state = ruled_desk(vec![left]);
        let mut state = open(state, program_window(1, "org.gnome.Calculator"));
        assert_eq!(rectangle_of(&state, 1), LEFT_HALF);
        let moved = rect(300, 200, 500, 400);
        state.windows[0].rectangle = moved;
        state.windows[0].presentation.maximized = false;
        let state = migrate_state(state);
        assert_eq!(
            rectangle_of(&state, 1),
            moved,
            "where the person put a ruled window afterwards is theirs"
        );
    }

    #[test]
    fn windows_open_before_rules_existed_or_changed_stay_where_they_are() {
        let mut state = arrangement_state();
        state.windows.clear();
        // Launched at the rectangle it stands on, so ordinary arrival
        // placement leaves it there too.
        let mut standing = program_window(1, "org.gnome.Calculator");
        standing.arrival = WindowArrival::Launched;
        standing.client_size = None;
        standing.rectangle = rect(100, 100, 400, 300);
        state.windows.push(standing.clone());
        update_generation_state(&mut state, |generation| generation.ruled_windows = None);
        let mut maximized = rule("org.gnome.Calculator");
        maximized.placement = RulePlacement::Maximized;
        update_persistent_state(&mut state, |persistent| {
            persistent.window_rules = vec![maximized.clone()]
        });
        let state = migrate_state(state);
        assert_eq!(rectangle_of(&state, 1), standing.rectangle);
        let mut state = open(state, program_window(2, "org.gnome.TextEditor"));
        let placed = rectangle_of(&state, 2);
        let mut editor = rule("org.gnome.TextEditor");
        editor.placement = RulePlacement::Maximized;
        update_persistent_state(&mut state, |persistent| {
            persistent.window_rules.push(editor)
        });
        let state = migrate_state(state);
        assert_eq!(rectangle_of(&state, 2), placed);
        let state = open(state, program_window(3, "org.gnome.Calculator"));
        assert_eq!(rectangle_of(&state, 3), FILLED);
        assert!(window(&state, 3).presentation.maximized);
    }

    #[test]
    fn a_window_waits_for_its_rule_until_it_has_drawn() {
        let mut maximized = rule("org.gnome.Calculator");
        maximized.placement = RulePlacement::Maximized;
        let state = ruled_desk(vec![maximized]);
        let mut unmapped = program_window(1, "org.gnome.Calculator");
        unmapped.mapped = false;
        let mut state = open(state, unmapped);
        assert!(!owned_generation_state(&state)
            .ruled_windows
            .expect("a running desktop remembers what it decided")
            .contains(&1));
        state.windows[0].mapped = true;
        let state = migrate_state(state);
        assert_eq!(rectangle_of(&state, 1), FILLED);
    }

    #[test]
    fn a_rule_puts_a_window_on_its_display_and_an_absent_display_changes_nothing() {
        let mut right = rule("org.gnome.Calculator");
        right.display = Some("card0-DP-2".to_owned());
        let mut absent = rule("org.gnome.TextEditor");
        absent.display = Some("card0-HDMI-A-1".to_owned());
        let state = ruled_desk(vec![right, absent]);
        let state = open(state, program_window(1, "org.gnome.Calculator"));
        let placed = rectangle_of(&state, 1);
        assert!(
            BESIDE_FILLED.contains(rectangle_middle(placed)),
            "the window opens on the second display, not under the pointer: {placed:?}"
        );
        let state = open(state, program_window(2, "org.gnome.TextEditor"));
        assert!(
            FILLED.contains(rectangle_middle(rectangle_of(&state, 2))),
            "a display that is not connected leaves the window where it would open"
        );
    }

    #[test]
    fn a_floating_rule_keeps_a_window_out_of_a_split_desktops_tiles() {
        let mut floating = rule("org.gnome.Calculator");
        floating.placement = RulePlacement::Floating;
        let mut state = split_desktop(&FREE[..1]);
        update_persistent_state(&mut state, |persistent| {
            persistent.window_rules = vec![floating]
        });
        let state = open(
            migrate_state(state),
            program_window(9, "org.gnome.Calculator"),
        );
        assert!(owned_generation_state(&state).floating.contains(&9));
        assert_eq!(
            rectangle_of(&state, 1),
            FILLED,
            "the tiled window keeps the whole work area"
        );
        let state = open(state, program_window(10, "org.gnome.TextEditor"));
        assert_eq!(
            rectangle_of(&state, 1),
            LEFT_HALF,
            "a program without a rule takes a tile as usual"
        );
    }

    fn ask(state: &mut DesktopState, body: serde_json::Value) -> serde_json::Value {
        let action = handle_window_rules_service_request(
            state,
            7,
            &serde_json::to_vec(&body).expect("encode the request"),
            false,
        );
        let DesktopAction::AnswerDesktopServiceRequest { request, body } = action else {
            panic!("the service answers every request: {action:?}");
        };
        assert_eq!(request, 7);
        serde_json::from_slice(&body).expect("the answer is JSON")
    }

    #[test]
    fn settings_reads_and_replaces_the_rules_and_learns_the_programs_and_displays() {
        let state = ruled_desk(Vec::new());
        let mut state = open(state, program_window(1, "test.window-rules.Unnamed"));
        let standing = ask(
            &mut state,
            serde_json::json!({"operation":"query","service":"window_rules","version":1}),
        );
        assert_eq!(standing["result"], "window_rules");
        assert_eq!(standing["rules"], serde_json::json!([]));
        assert_eq!(standing["maximum"], 32);
        assert_eq!(
            standing["programs"][0]["program"],
            serde_json::json!({"declared":"test.window-rules.Unnamed"})
        );
        assert_eq!(standing["programs"][0]["open"], true);
        assert!(
            standing["programs"][0]["name"].is_string(),
            "the program is named as the bar names it"
        );
        assert_eq!(standing["programs"].as_array().map(Vec::len), Some(1));
        assert_eq!(
            standing["displays"],
            serde_json::json!([
                {"name":"card0-DP-1","connector":"DP-1","primary":true},
                {"name":"card0-DP-2","connector":"DP-2","primary":false},
            ])
        );
        let kept = ask(
            &mut state,
            serde_json::json!({"operation":"set","service":"window_rules","version":1,"rules":[
                {"program":{"declared":"test.window-rules.Unnamed"},"desktop":3,"placement":"top-right"},
            ]}),
        );
        assert_eq!(
            kept["rules"],
            serde_json::json!([
                {"program":{"declared":"test.window-rules.Unnamed"},"desktop":3,"placement":"top-right"},
            ])
        );
        assert_eq!(persistent_state(&state).window_rules[0].desktop, Some(3));
        assert!(validate_private_state(&state).is_ok());
    }

    #[test]
    fn settings_is_told_why_a_list_cannot_be_kept_and_nothing_changes() {
        let mut state = ruled_desk(Vec::new());
        for rules in [
            serde_json::json!([{"program":{"declared":"org.gnome.Calculator"}}]),
            serde_json::json!([
                {"program":{"declared":"a"},"keep_above":true},
                {"program":{"declared":"a"},"desktop":1},
            ]),
            serde_json::json!([{"program":{"declared":"a"},"desktop":11}]),
            serde_json::json!([{"program":{"declared":" "},"desktop":1}]),
            serde_json::json!((0..33)
                .map(|n| serde_json::json!({"program":{"declared":format!("p{n}")},"desktop":1}))
                .collect::<Vec<_>>()),
        ] {
            let answer = ask(
                &mut state,
                serde_json::json!({"operation":"set","service":"window_rules","version":1,"rules":rules}),
            );
            assert_eq!(answer["result"], "unavailable", "{rules}");
            assert!(answer["reason"]
                .as_str()
                .is_some_and(|reason| !reason.is_empty()));
            assert!(persistent_state(&state).window_rules.is_empty());
        }
        let unknown = ask(
            &mut state,
            serde_json::json!({"operation":"set","service":"window_rules","version":2,"rules":[]}),
        );
        assert_eq!(unknown["result"], "unavailable");
    }

    #[test]
    fn a_saved_desktop_with_unusable_rules_is_refused() {
        let mut state = ruled_desk(Vec::new());
        update_persistent_state(&mut state, |persistent| {
            persistent.window_rules = vec![rule("org.gnome.Calculator")]
        });
        assert!(validate_private_state(&state).is_err());
    }
}

mod window_rule_example_tests {
    use super::*;

    const NOTES: &str = "org.example.Notes";

    fn example_desk() -> DesktopState {
        let mut state = desk_state();
        for window in &mut state.windows {
            if window.id == 2 {
                window.client_app_id = NOTES.to_owned();
            }
        }
        state.focused_window = Some(2);
        migrate_state(state)
    }

    fn notes_rule(state: &DesktopState) -> Option<WindowRule> {
        persistent_state(state)
            .window_rules
            .iter()
            .find(|rule| rule.program == PinnedProgram::Declared(NOTES.to_owned()))
            .cloned()
    }

    fn rule_row_checked(state: &DesktopState, window: u64) -> Option<bool> {
        compose_window_menu_items(state, &BarTarget::Window(window), None)
            .into_iter()
            .find_map(|item| match item {
                WindowMenuItem::Check {
                    action: WindowMenuAction::WindowRule,
                    checked,
                    ..
                } => Some(checked),
                _ => None,
            })
    }

    fn ruled_by_example() -> DesktopState {
        let mut state = example_desk();
        move_window_to_desktop(&mut state, 2, 2);
        set_window_keep_above(&mut state, 2, true);
        let mut state = migrate_state(state);
        assert_eq!(rule_row_checked(&state, 2), Some(false));
        toggle_window_rule(&mut state, 2);
        migrate_state(state)
    }

    #[test]
    fn the_window_menu_makes_a_rule_from_a_window_as_it_stands() {
        let state = ruled_by_example();
        validate_private_state(&state).unwrap();
        assert_eq!(rule_row_checked(&state, 2), Some(true));
        assert_eq!(
            notes_rule(&state),
            Some(WindowRule {
                program: PinnedProgram::Declared(NOTES.to_owned()),
                desktop: Some(3),
                display: None,
                placement: RulePlacement::Usual,
                keep_above: true,
            }),
            "desktop 3 counted as the person counts it; one display names none"
        );

        let mut state = state;
        toggle_window_rule(&mut state, 2);
        let state = migrate_state(state);
        assert_eq!(notes_rule(&state), None);
        assert_eq!(rule_row_checked(&state, 2), Some(false));
        assert_eq!(generation_state(&state).desktops.windows[&2].desktop, 2);
    }

    #[test]
    fn a_rule_made_by_example_opens_the_programs_next_window_the_same_way() {
        let mut state = ruled_by_example();
        state.windows.push(DesktopWindow {
            client_app_id: NOTES.to_owned(),
            ..opened_window(30, None, 400, 300)
        });
        let state = migrate_state(state);
        let membership = generation_state(&state).desktops.windows[&30];
        assert_eq!(membership.desktop, 2);
        assert!(membership.keep_above);
    }
}
