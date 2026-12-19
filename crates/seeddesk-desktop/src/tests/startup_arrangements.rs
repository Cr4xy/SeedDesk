mod startup_arrangement_tests {
    use super::*;

    const TERMINAL_LAUNCH: u64 = 11;
    const FILES_LAUNCH: u64 = 12;
    const TERMINAL_HANDLE: &str = "wayland:terminal-window";

    fn instance(serial: u64) -> DesktopApplicationInstance {
        DesktopApplicationInstance::Launch { serial }
    }

    /// Desk with SeedTerm (focused, exporting a window handle) and File Explorer; the caller must
    /// keep the returned HeldCatalog guard alive for the test's duration.
    fn startup_desk() -> (HeldCatalog, DesktopState) {
        let catalog = hold_catalog(vec![
            catalog_app(SEEDTERM_APPLICATION_ID, 940, 620),
            catalog_app(FILE_EXPLORER_APPLICATION_ID, 1000, 640),
        ]);
        let mut state = desk_state();
        state.repository_catalog_id.clone_from(&catalog.identity);
        let mut terminal = test_window(1, rect(100, 120, 500, 400))
            .with_app(SEEDTERM_APPLICATION_ID)
            .with_instance(instance(TERMINAL_LAUNCH));
        terminal.client_app_id = SEEDTERM_APPLICATION_ID.to_owned();
        terminal.external_parent_handles = vec![TERMINAL_HANDLE.to_owned()];
        let mut files = test_window(2, rect(300, 200, 600, 420))
            .with_app(FILE_EXPLORER_APPLICATION_ID)
            .with_instance(instance(FILES_LAUNCH));
        files.client_app_id = FILE_EXPLORER_APPLICATION_ID.to_owned();
        state.windows = vec![terminal, files];
        state.focused_window = Some(1);
        (catalog, migrate_state(state))
    }

    fn terminal() -> PinnedProgram {
        PinnedProgram::Declared(SEEDTERM_APPLICATION_ID.to_owned())
    }

    fn files() -> PinnedProgram {
        PinnedProgram::Declared(FILE_EXPLORER_APPLICATION_ID.to_owned())
    }

    fn start_row(state: &DesktopState, window: u64) -> Option<(String, bool)> {
        compose_window_menu_items(state, &BarTarget::Window(window), None)
            .into_iter()
            .find_map(|item| match item {
                WindowMenuItem::Check {
                    action: WindowMenuAction::StartAutomatically,
                    label,
                    checked,
                } => Some((label, checked)),
                _ => None,
            })
    }

    fn saved(state: &DesktopState) -> Vec<StartupArrangement> {
        persistent_state(state).startup_arrangements.clone()
    }

    fn standing(state: &DesktopState, window: u64) -> Rect {
        state
            .windows
            .iter()
            .find(|entry| entry.id == window)
            .expect("the window is still there")
            .rectangle
    }

    fn work(state: &DesktopState) -> Rect {
        work_area(shell_outputs(state)[0])
    }

    fn relative(state: &DesktopState, rectangle: Rect) -> Rect {
        let work = work(state);
        Rect {
            x: rectangle.x - work.x,
            y: rectangle.y - work.y,
            ..rectangle
        }
    }

    fn origin(context: &[(&str, &str)]) -> DesktopServiceOrigin {
        DesktopServiceOrigin {
            installed_program: Default::default(),
            confined_application: None,
            service_context: context
                .iter()
                .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
                .collect(),
            peer: DesktopServiceProcess {
                pid: 4_100,
                start_ticks: 41_000,
                program: "/usr/libexec/seeddesk/seedterm".to_owned(),
            },
            delegated: None,
            bus_application_id: None,
        }
    }

    fn state_call(
        state: &mut DesktopState,
        request: u64,
        serial: u64,
        context: &[(&str, &str)],
        body: serde_json::Value,
    ) -> DesktopAction {
        app_service_call(
            state,
            request,
            SEEDTERM_APPLICATION_ID,
            serial,
            origin(context),
            serde_json::to_vec(&body).unwrap(),
        )
    }

    fn reply(action: &DesktopAction) -> serde_json::Value {
        decode_service_reply(action)
    }

    #[test]
    fn the_window_menu_saves_a_window_to_start_again_as_it_stands_and_forgets_it() {
        let (_catalog, mut state) = startup_desk();
        assert_eq!(
            start_row(&state, 1),
            Some((START_WINDOW_LABEL.to_owned(), false))
        );
        set_window_keep_above(&mut state, 1, true);
        let mut state = migrate_state(state);
        let before = standing(&state, 1);
        toggle_startup_window(&mut state, 1);
        let state = migrate_state(state);
        validate_private_state(&state).unwrap();
        assert_eq!(
            saved(&state),
            vec![StartupArrangement {
                id: 1,
                desktop: None,
                windows: vec![StartupWindow {
                    id: 1,
                    program: terminal(),
                    desktop: 1,
                    display: None,
                    area: relative(&state, before),
                    placement: RulePlacement::Usual,
                    keep_above: true,
                    group: None,
                    front: false,
                    state: None,
                }],
            }],
            "the window as it stands: its desktop counted from 1, its box on the work area, \
             kept above; one display names none"
        );
        assert_eq!(
            start_row(&state, 1),
            Some((START_WINDOW_LABEL.to_owned(), true))
        );
        assert_eq!(
            start_row(&state, 2),
            Some((START_WINDOW_LABEL.to_owned(), false)),
            "only the window it was saved from has its row ticked"
        );
        assert_eq!(standing(&state, 1), before, "saving moves no window");

        let mut state = state;
        toggle_startup_window(&mut state, 1);
        let state = migrate_state(state);
        assert!(saved(&state).is_empty());
        assert_eq!(
            start_row(&state, 1),
            Some((START_WINDOW_LABEL.to_owned(), false))
        );
        assert_eq!(
            standing(&state, 1),
            before,
            "forgetting moves no window either"
        );
    }

    #[test]
    fn a_tab_saves_its_whole_group_in_tab_order_with_the_front_tab() {
        let (_catalog, mut state) = startup_desk();
        join_tab_group(&mut state, 2, 1);
        let mut state = migrate_state(state);
        let group = tab_group_of(&state, 1).expect("the two windows are one group");
        assert_eq!(
            start_row(&state, 2),
            Some((START_GROUP_LABEL.to_owned(), false))
        );
        toggle_startup_window(&mut state, 2);
        let state = migrate_state(state);
        validate_private_state(&state).unwrap();
        let arrangements = saved(&state);
        assert_eq!(arrangements.len(), 1);
        let windows = &arrangements[0].windows;
        assert_eq!(
            windows
                .iter()
                .map(|window| window.program.clone())
                .collect::<Vec<_>>(),
            group
                .windows
                .iter()
                .map(|window| match *window {
                    1 => terminal(),
                    _ => files(),
                })
                .collect::<Vec<_>>(),
            "the saved windows are in tab order"
        );
        assert!(windows.iter().all(|window| window.group == Some(0)));
        assert_eq!(
            windows
                .iter()
                .zip(&group.windows)
                .filter(|(saved, _)| saved.front)
                .map(|(_, live)| *live)
                .collect::<Vec<_>>(),
            vec![group.front],
            "the tab in front is saved as the one in front"
        );
        assert_eq!(
            start_row(&state, 1),
            Some((START_GROUP_LABEL.to_owned(), true))
        );
        assert_eq!(
            start_row(&state, 2),
            Some((START_GROUP_LABEL.to_owned(), true))
        );

        // Clearing the row of either tab forgets the whole group.
        let mut state = state;
        toggle_startup_window(&mut state, 1);
        let state = migrate_state(state);
        assert!(saved(&state).is_empty());
    }

    fn chip_row(state: &DesktopState, window: u64) -> Option<(String, bool)> {
        compose_chip_menu_items(state, &BarTarget::Window(window), None)
            .into_iter()
            .find_map(|item| match item {
                WindowMenuItem::Check {
                    action: WindowMenuAction::StartAllAutomatically,
                    label,
                    checked,
                } => Some((label, checked)),
                _ => None,
            })
    }

    #[test]
    fn a_bar_button_standing_for_several_windows_saves_them_all() {
        let (_catalog, mut state) = startup_desk();
        let mut second = test_window(3, rect(700, 160, 520, 380))
            .with_app(SEEDTERM_APPLICATION_ID)
            .with_instance(instance(13));
        second.client_app_id = SEEDTERM_APPLICATION_ID.to_owned();
        state.windows.push(second);
        let mut state = migrate_state(state);
        assert_eq!(
            chip_row(&state, 1),
            Some((START_GROUP_LABEL.to_owned(), false))
        );
        assert_eq!(
            chip_row(&state, 2),
            None,
            "a button for one window has no such menu"
        );
        toggle_startup_windows(&mut state, &[1, 3]);
        let state = migrate_state(state);
        validate_private_state(&state).unwrap();
        let arrangements = saved(&state);
        assert_eq!(
            arrangements.len(),
            1,
            "the button's windows are one arrangement"
        );
        assert_eq!(arrangements[0].desktop, None);
        assert_eq!(
            arrangements[0]
                .windows
                .iter()
                .map(|window| (window.program.clone(), window.group))
                .collect::<Vec<_>>(),
            vec![(terminal(), None), (terminal(), None)],
            "two windows that are not tabs of one group keep no group"
        );
        assert_eq!(
            chip_row(&state, 1),
            Some((START_GROUP_LABEL.to_owned(), true))
        );
        assert_eq!(
            start_row(&state, 3),
            Some((START_WINDOW_LABEL.to_owned(), true))
        );

        let mut state = state;
        toggle_startup_window(&mut state, 3);
        let mut state = migrate_state(state);
        assert_eq!(saved(&state)[0].windows.len(), 1);
        assert_eq!(
            chip_row(&state, 1),
            Some((START_GROUP_LABEL.to_owned(), false)),
            "the button's row is ticked only while all of its windows are saved"
        );

        toggle_startup_windows(&mut state, &[1, 3]);
        let mut state = migrate_state(state);
        assert_eq!(saved(&state).len(), 1);
        assert_eq!(saved(&state)[0].windows.len(), 2);
        toggle_startup_windows(&mut state, &[1, 3]);
        let state = migrate_state(state);
        assert!(saved(&state).is_empty());
    }

    #[test]
    fn the_desktop_menu_saves_every_window_on_its_desktop() {
        let (_catalog, mut state) = startup_desk();
        assert_eq!(startup_desktop_row(&state, 0), Some(false));
        assert_eq!(
            startup_desktop_row(&state, 1),
            None,
            "an empty desktop has nothing to save"
        );
        toggle_startup_desktop(&mut state, 0);
        let state = migrate_state(state);
        validate_private_state(&state).unwrap();
        let arrangements = saved(&state);
        assert_eq!(arrangements.len(), 1);
        assert_eq!(arrangements[0].desktop, Some(1));
        assert_eq!(arrangements[0].windows.len(), 2);
        assert_eq!(startup_desktop_row(&state, 0), Some(true));
        assert_eq!(
            start_row(&state, 1),
            Some((START_WINDOW_LABEL.to_owned(), true))
        );

        let mut state = state;
        toggle_startup_window(&mut state, 2);
        let mut state = migrate_state(state);
        let arrangements = saved(&state);
        assert_eq!(arrangements.len(), 1);
        assert_eq!(arrangements[0].windows[0].program, terminal());
        assert_eq!(arrangements[0].windows.len(), 1);

        toggle_startup_desktop(&mut state, 0);
        let state = migrate_state(state);
        assert!(saved(&state).is_empty());
        assert_eq!(
            start_row(&state, 1),
            Some((START_WINDOW_LABEL.to_owned(), false))
        );
    }

    #[test]
    fn a_new_session_starts_each_saved_window_once_and_puts_it_where_it_was() {
        let (_catalog, mut state) = startup_desk();
        move_window_to_desktop(&mut state, 1, 2);
        let mut state = migrate_state(state);
        toggle_startup_window(&mut state, 1);
        let state = migrate_state(state);
        let saved_window = saved(&state)[0].windows[0].clone();
        assert_eq!(saved_window.desktop, 3);

        let mut session = state.clone();
        session.windows.clear();
        session.focused_window = None;
        session.generation_state = PrivateState::default();
        let session = restore_state(session);
        let (session, action) = validated_wake_action(session, 250_000);
        let launches = flatten_actions(action)
            .into_iter()
            .filter(|action| matches!(action, DesktopAction::LaunchApplication { .. }))
            .collect::<Vec<_>>();
        assert_eq!(launches.len(), 1, "one saved window, one launch");
        let launch = expect_launch(&launches[0]);
        assert_eq!(launch.application_id, SEEDTERM_APPLICATION_ID);
        assert_eq!(
            launch
                .service_context
                .get("startup_window")
                .map(String::as_str),
            Some("1"),
            "the launch carries the saved window its program asks for data with"
        );
        let work = work(&session);
        assert_eq!(
            launch.rectangle,
            Rect {
                x: work.x + saved_window.area.x,
                y: work.y + saved_window.area.y,
                ..saved_window.area
            }
        );
        let context = launch.launch_context;
        assert_ne!(context, 0);
        let (session, again) = validated_wake_action(session, 250_000);
        assert!(
            !flatten_actions(again)
                .iter()
                .any(|action| matches!(action, DesktopAction::LaunchApplication { .. })),
            "each saved window starts once"
        );

        let mut session = session;
        let mut arriving = test_window(7, rect(0, 0, 640, 480))
            .with_app(SEEDTERM_APPLICATION_ID)
            .with_instance(instance(31));
        arriving.client_app_id = SEEDTERM_APPLICATION_ID.to_owned();
        arriving.launch_context = context;
        session.windows.push(arriving);
        let session = migrate_state(session);
        validate_private_state(&session).unwrap();
        assert_eq!(
            generation_state(&session).desktops.windows[&7].desktop,
            2,
            "it opens on desktop 3, as it was saved"
        );
        assert_eq!(
            standing(&session, 7),
            Rect {
                x: work.x + saved_window.area.x,
                y: work.y + saved_window.area.y,
                ..saved_window.area
            }
        );
        assert_eq!(
            start_row(&session, 7),
            Some((START_WINDOW_LABEL.to_owned(), true)),
            "a window started from a saved window stands for it"
        );

        // Where the person moves it afterwards is theirs.
        let mut session = session;
        let moved = rect(40, 50, 640, 480);
        session.windows.last_mut().unwrap().rectangle = moved;
        let session = migrate_state(session);
        assert_eq!(standing(&session, 7), moved);
    }

    #[test]
    fn a_saved_group_starts_again_as_one_group() {
        let (_catalog, mut state) = startup_desk();
        join_tab_group(&mut state, 2, 1);
        let mut state = migrate_state(state);
        let front_program = window_program(
            state
                .windows
                .iter()
                .find(|window| Some(window.id) == tab_group_of(&state, 1).map(|g| g.front))
                .unwrap(),
        )
        .unwrap();
        toggle_startup_window(&mut state, 1);
        let mut session = migrate_state(state);
        session.windows.clear();
        session.focused_window = None;
        session.generation_state = PrivateState::default();
        let mut session = restore_state(session);
        let mut contexts = Vec::new();
        for _ in 0..2 {
            let (next, action) = validated_wake_action(session, 250_000);
            session = next;
            for action in flatten_actions(action) {
                if let DesktopAction::LaunchApplication {
                    application_id,
                    launch_context,
                    ..
                } = action
                {
                    contexts.push((application_id, launch_context));
                }
            }
        }
        assert_eq!(contexts.len(), 2);
        for (index, (application_id, context)) in contexts.into_iter().enumerate() {
            let id = 20 + index as u64;
            let mut arriving = test_window(id, rect(0, 0, 500, 400))
                .with_app(&application_id)
                .with_instance(instance(40 + id));
            arriving.client_app_id.clone_from(&application_id);
            arriving.launch_context = context;
            session.windows.push(arriving);
            session = migrate_state(session);
        }
        validate_private_state(&session).unwrap();
        let group = tab_group_of(&session, 20).expect("the two windows are one group again");
        assert_eq!(group.windows.len(), 2);
        let front = session
            .windows
            .iter()
            .find(|window| window.id == group.front)
            .unwrap();
        assert_eq!(window_program(front), Some(front_program));
    }

    #[test]
    fn a_desktop_taking_over_mid_session_starts_nothing() {
        let (_catalog, mut state) = startup_desk();
        toggle_startup_window(&mut state, 1);
        let mut state = migrate_state(state);
        // A generation that predates arrangements handed over its state.
        update_generation_state(&mut state, |generation| generation.startup = None);
        let state = restore_state(state);
        let (_, action) = validated_wake_action(state, 250_000);
        assert!(!flatten_actions(action)
            .iter()
            .any(|action| matches!(action, DesktopAction::LaunchApplication { .. })));
    }

    #[test]
    fn a_program_gives_its_data_when_saved_and_gets_it_back_when_started() {
        let (_catalog, mut state) = startup_desk();
        let watching = state_call(
            &mut state,
            21,
            TERMINAL_LAUNCH,
            &[],
            serde_json::json!({
                "service": "startup_state", "version": 1,
                "operation": "watch", "window": TERMINAL_HANDLE,
            }),
        );
        assert!(matches!(
            watching,
            DesktopAction::EstablishDesktopServiceSubscription { request: 21, .. }
        ));
        let action = toggle_startup_window(&mut state, 1);
        let DesktopAction::SendDesktopServiceEvent { request, body } = action else {
            panic!("saving asks the watching shell for its data, not {action:?}");
        };
        assert_eq!(request, 21);
        let event: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(event["event"], "capture");
        let capture = event["capture"].as_u64().unwrap();
        let data = serde_json::json!({"tab": 2, "directory": "/home/person/notes"});
        let store = |capture: u64, value: serde_json::Value| {
            serde_json::json!({
                "service": "startup_state", "version": 1,
                "operation": "store", "capture": capture, "state": value,
            })
        };

        // Another program cannot answer for it.
        let refused = state_call(
            &mut state,
            22,
            FILES_LAUNCH,
            &[],
            store(capture, data.clone()),
        );
        assert_eq!(reply(&refused)["result"], "unavailable");
        let large = serde_json::json!({ "text": "x".repeat(MAX_WINDOW_STATE_BYTES) });
        let refused = state_call(&mut state, 23, TERMINAL_LAUNCH, &[], store(capture, large));
        assert_eq!(reply(&refused)["result"], "unavailable");
        // A refused answer used the capture up; saving again asks anew.
        toggle_startup_window(&mut state, 1);
        let action = toggle_startup_window(&mut state, 1);
        let DesktopAction::SendDesktopServiceEvent { body, .. } = action else {
            panic!("saving again asks again, not {action:?}");
        };
        let event: serde_json::Value = serde_json::from_slice(&body).unwrap();
        let capture = event["capture"].as_u64().unwrap();
        let stored = state_call(
            &mut state,
            24,
            TERMINAL_LAUNCH,
            &[],
            store(capture, data.clone()),
        );
        assert_eq!(reply(&stored)["result"], "stored");
        let state = migrate_state(state);
        validate_private_state(&state).unwrap();
        let saved_window = saved(&state)[0].windows[0].clone();
        assert_eq!(saved_window.state, Some(data.clone()));

        // The launch started for that window gets the data back; any other
        // launch gets none.
        let mut state = state;
        let restore = serde_json::json!({
            "service": "startup_state", "version": 1, "operation": "restore",
        });
        let id = saved_window.id.to_string();
        let restored = state_call(
            &mut state,
            25,
            31,
            &[("startup_window", id.as_str())],
            restore.clone(),
        );
        assert_eq!(reply(&restored)["result"], "restored");
        assert_eq!(reply(&restored)["state"], data);
        let unrelated = state_call(&mut state, 26, 32, &[], restore);
        assert_eq!(reply(&unrelated)["state"], serde_json::Value::Null);

        startup_watch_closed(&mut state, 21);
        toggle_startup_window(&mut state, 1);
        assert_eq!(toggle_startup_window(&mut state, 1), DesktopAction::None);
    }

    #[test]
    fn saved_arrangements_out_of_bounds_are_refused() {
        let window = |id: u32| StartupWindow {
            id,
            program: terminal(),
            desktop: 1,
            display: None,
            area: rect(0, 0, 400, 300),
            placement: RulePlacement::Usual,
            keep_above: false,
            group: None,
            front: false,
            state: None,
        };
        let one = |windows: Vec<StartupWindow>| {
            vec![StartupArrangement {
                id: 1,
                desktop: None,
                windows,
            }]
        };
        assert!(valid_startup_arrangements(&one(vec![window(1)])));
        assert!(!valid_startup_arrangements(&one(Vec::new())), "empty");
        assert!(
            !valid_startup_arrangements(&one(vec![window(1), window(1)])),
            "two saved windows with one identity"
        );
        assert!(
            !valid_startup_arrangements(&one((1..=u32::try_from(MAX_STARTUP_WINDOWS).unwrap()
                + 1)
                .map(window)
                .collect())),
            "more windows than the desktop starts"
        );
        let mut lone_tab = window(1);
        lone_tab.group = Some(0);
        lone_tab.front = true;
        assert!(
            !valid_startup_arrangements(&one(vec![lone_tab])),
            "a group of one"
        );
        let mut nowhere = window(1);
        nowhere.desktop = 0;
        assert!(
            !valid_startup_arrangements(&one(vec![nowhere])),
            "desktop 0"
        );
        let heavy = |id| StartupWindow {
            state: Some(serde_json::json!({ "text": "x".repeat(MAX_WINDOW_STATE_BYTES - 32) })),
            ..window(id)
        };
        assert!(valid_startup_arrangements(&one(vec![heavy(1)])));
        assert!(
            !valid_startup_arrangements(&one((1..=5).map(heavy).collect())),
            "more program data than all saved windows keep together"
        );
    }

    #[test]
    fn repository_window_data_stays_with_its_repository() {
        let mut photos_app = catalog_app("viewer", 800, 600);
        photos_app.repository = Some("photos".to_owned());
        let mut helper_app = catalog_app("other-app", 800, 600);
        helper_app.repository = Some("tools".to_owned());
        let photos_catalog = hold_catalog(vec![photos_app, helper_app.clone()]);

        let mut state = desk_state();
        state
            .repository_catalog_id
            .clone_from(&photos_catalog.identity);
        let mut w1 = test_window(1, rect(100, 100, 500, 400))
            .with_app("viewer")
            .with_instance(instance(101));
        w1.client_app_id = "viewer".to_owned();
        w1.external_parent_handles = vec!["wayland:viewer-1".to_owned()];
        let mut w2 = test_window(2, rect(200, 140, 500, 400))
            .with_app("viewer")
            .with_instance(instance(102));
        w2.client_app_id = "viewer".to_owned();
        w2.external_parent_handles = vec!["wayland:viewer-2".to_owned()];
        state.windows = vec![w1, w2];
        state.focused_window = Some(1);
        let mut state = migrate_state(state);

        let call_app = |state: &mut DesktopState,
                        request: u64,
                        app_id: &str,
                        serial: u64,
                        context: &[(&str, &str)],
                        body: serde_json::Value| {
            app_service_call(
                state,
                request,
                app_id,
                serial,
                origin(context),
                serde_json::to_vec(&body).unwrap(),
            )
        };
        let restore_body = serde_json::json!({
            "service": "startup_state",
            "version": 1,
            "operation": "restore",
        });
        let store_body = |capture: u64, data: serde_json::Value| {
            serde_json::json!({
                "service": "startup_state",
                "version": 1,
                "operation": "store",
                "capture": capture,
                "state": data,
            })
        };

        // Start with unnamed saved data (as from an older build) on window 1.
        toggle_startup_window(&mut state, 1);
        let saved_id_1 = saved(&state)[0].windows[0].id;
        update_persistent_state(&mut state, |persistent| {
            persistent.startup_arrangements[0].windows[0].state =
                Some(serde_json::json!({ "tab": "legacy" }));
            persistent.startup_data_repositories.clear();
        });

        // Desktop Restore records "photos" beside the unnamed window data.
        let DesktopResponse::Restored { mut state } = restore(state) else {
            panic!("expected restored response");
        };
        assert_eq!(
            owned_persistent_state(&state)
                .startup_data_repositories
                .get("viewer")
                .map(String::as_str),
            Some("photos")
        );

        let id1 = saved_id_1.to_string();
        let photos_restored = call_app(
            &mut state,
            10,
            "viewer",
            201,
            &[
                ("startup_window", id1.as_str()),
                ("catalog_repository", "photos"),
            ],
            restore_body.clone(),
        );
        assert_eq!(
            reply(&photos_restored)["state"],
            serde_json::json!({ "tab": "legacy" })
        );
        let studio_restored = call_app(
            &mut state,
            11,
            "viewer",
            202,
            &[
                ("startup_window", id1.as_str()),
                ("catalog_repository", "studio"),
            ],
            restore_body.clone(),
        );
        assert_eq!(reply(&studio_restored)["state"], serde_json::Value::Null);

        // Save a second window of viewer and store data from photos on it too.
        call_app(
            &mut state,
            12,
            "viewer",
            102,
            &[("catalog_repository", "photos")],
            serde_json::json!({
                "service": "startup_state",
                "version": 1,
                "operation": "watch",
                "window": "wayland:viewer-2",
            }),
        );
        let capture_action = toggle_startup_window(&mut state, 2);
        let DesktopAction::SendDesktopServiceEvent { body, .. } = capture_action else {
            panic!("expected capture event for window 2, got {capture_action:?}");
        };
        let capture_2 = serde_json::from_slice::<serde_json::Value>(&body).unwrap()["capture"]
            .as_u64()
            .unwrap();
        let stored_2 = call_app(
            &mut state,
            13,
            "viewer",
            102,
            &[("catalog_repository", "photos")],
            store_body(capture_2, serde_json::json!({ "tab": "photos-2" })),
        );
        assert_eq!(reply(&stored_2)["result"], "stored");
        let saved_id_2 = saved(&state)[1].windows[0].id;

        // A store from another app whose id differs from the saved window's
        // Declared program leaves startup_data_repositories and other windows untouched.
        call_app(
            &mut state,
            14,
            "other-app",
            101,
            &[("catalog_repository", "tools")],
            serde_json::json!({
                "service": "startup_state",
                "version": 1,
                "operation": "watch",
                "window": "wayland:viewer-1",
            }),
        );
        toggle_startup_window(&mut state, 1);
        let capture_other_action = toggle_startup_window(&mut state, 1);
        let DesktopAction::SendDesktopServiceEvent { body, .. } = capture_other_action else {
            panic!("expected capture event for window 1, got {capture_other_action:?}");
        };
        let capture_other = serde_json::from_slice::<serde_json::Value>(&body).unwrap()["capture"]
            .as_u64()
            .unwrap();
        let other_stored = call_app(
            &mut state,
            15,
            "other-app",
            101,
            &[("catalog_repository", "tools")],
            store_body(capture_other, serde_json::json!({ "tab": "other" })),
        );
        assert_eq!(reply(&other_stored)["result"], "stored");
        assert_eq!(
            owned_persistent_state(&state)
                .startup_data_repositories
                .get("viewer")
                .map(String::as_str),
            Some("photos")
        );
        assert_eq!(
            saved(&state)
                .iter()
                .flat_map(|a| &a.windows)
                .find(|w| w.id == saved_id_2)
                .unwrap()
                .state,
            Some(serde_json::json!({ "tab": "photos-2" }))
        );

        // Switch catalog to studio. Studio stores data for window 1: window 2's
        // earlier photos data is cleared, "studio" is recorded, and studio gets
        // its data back while photos gets null.
        drop(photos_catalog);
        let mut studio_app = catalog_app("viewer", 800, 600);
        studio_app.repository = Some("studio".to_owned());
        let studio_catalog = hold_catalog(vec![studio_app, helper_app]);
        state
            .repository_catalog_id
            .clone_from(&studio_catalog.identity);

        toggle_startup_window(&mut state, 1);
        let capture_studio_action = toggle_startup_window(&mut state, 1);
        let DesktopAction::SendDesktopServiceEvent { body, .. } = capture_studio_action else {
            panic!("expected capture event for studio, got {capture_studio_action:?}");
        };
        let capture_studio = serde_json::from_slice::<serde_json::Value>(&body).unwrap()["capture"]
            .as_u64()
            .unwrap();
        let studio_stored = call_app(
            &mut state,
            16,
            "viewer",
            101,
            &[("catalog_repository", "studio")],
            store_body(capture_studio, serde_json::json!({ "tab": "studio-1" })),
        );
        assert_eq!(reply(&studio_stored)["result"], "stored");
        assert_eq!(
            owned_persistent_state(&state)
                .startup_data_repositories
                .get("viewer")
                .map(String::as_str),
            Some("studio")
        );
        assert_eq!(
            saved(&state)
                .iter()
                .flat_map(|a| &a.windows)
                .find(|w| w.id == saved_id_2)
                .unwrap()
                .state,
            None,
            "storing for a new repository clears earlier saved windows' data for that app id"
        );
        let new_id1 = saved(&state)
            .iter()
            .flat_map(|a| &a.windows)
            .find(|w| w.id != saved_id_2)
            .unwrap()
            .id
            .to_string();
        let studio_gets = call_app(
            &mut state,
            17,
            "viewer",
            203,
            &[
                ("startup_window", new_id1.as_str()),
                ("catalog_repository", "studio"),
            ],
            restore_body.clone(),
        );
        assert_eq!(
            reply(&studio_gets)["state"],
            serde_json::json!({ "tab": "studio-1" })
        );
        let photos_denied = call_app(
            &mut state,
            18,
            "viewer",
            204,
            &[
                ("startup_window", new_id1.as_str()),
                ("catalog_repository", "photos"),
            ],
            restore_body.clone(),
        );
        assert_eq!(reply(&photos_denied)["state"], serde_json::Value::Null);

        // Removing the last window with data removes the repository entry, and
        // reusing a saved-window id afterwards works normally.
        toggle_startup_window(&mut state, 1);
        assert!(!owned_persistent_state(&state)
            .startup_data_repositories
            .contains_key("viewer"));
        toggle_startup_window(&mut state, 2);
        assert!(saved(&state).is_empty());

        let reused_capture_action = toggle_startup_window(&mut state, 1);
        let DesktopAction::SendDesktopServiceEvent { body, .. } = reused_capture_action else {
            panic!("expected capture event for reused id, got {reused_capture_action:?}");
        };
        let reused_capture = serde_json::from_slice::<serde_json::Value>(&body).unwrap()["capture"]
            .as_u64()
            .unwrap();
        let reused_stored = call_app(
            &mut state,
            19,
            "viewer",
            101,
            &[("catalog_repository", "studio")],
            store_body(reused_capture, serde_json::json!({ "tab": "reused" })),
        );
        assert_eq!(reply(&reused_stored)["result"], "stored");
        let reused_id = saved(&state)[0].windows[0].id.to_string();
        let reused_restored = call_app(
            &mut state,
            20,
            "viewer",
            205,
            &[
                ("startup_window", reused_id.as_str()),
                ("catalog_repository", "studio"),
            ],
            restore_body,
        );
        assert_eq!(
            reply(&reused_restored)["state"],
            serde_json::json!({ "tab": "reused" })
        );
    }

    #[test]
    fn window_data_nested_too_deep_is_refused() {
        fn nested_array(depth: usize) -> serde_json::Value {
            let mut value = serde_json::json!(1);
            for _ in 0..depth {
                value = serde_json::Value::Array(vec![value]);
            }
            value
        }

        let (_catalog, mut state) = startup_desk();
        let watching = state_call(
            &mut state,
            31,
            TERMINAL_LAUNCH,
            &[],
            serde_json::json!({
                "service": "startup_state", "version": 1,
                "operation": "watch", "window": TERMINAL_HANDLE,
            }),
        );
        assert!(matches!(
            watching,
            DesktopAction::EstablishDesktopServiceSubscription { request: 31, .. }
        ));
        let store = |capture: u64, value: serde_json::Value| {
            serde_json::json!({
                "service": "startup_state", "version": 1,
                "operation": "store", "capture": capture, "state": value,
            })
        };

        // 33 levels of nesting is refused without saving.
        let action = toggle_startup_window(&mut state, 1);
        let DesktopAction::SendDesktopServiceEvent { body, .. } = action else {
            panic!("saving asks the watching shell for its data, not {action:?}");
        };
        let capture = serde_json::from_slice::<serde_json::Value>(&body).unwrap()["capture"]
            .as_u64()
            .unwrap();
        let too_deep = nested_array(MAX_WINDOW_STATE_DEPTH + 1);
        let refused = state_call(
            &mut state,
            32,
            TERMINAL_LAUNCH,
            &[],
            store(capture, too_deep),
        );
        assert_eq!(reply(&refused)["result"], "unavailable");
        assert_eq!(reply(&refused)["reason"], "The data is too large to keep.");
        assert_eq!(saved(&state)[0].windows[0].state, None);

        // 32 levels of nesting is stored, passes whole-state validation, and
        // comes back on restore.
        toggle_startup_window(&mut state, 1);
        let action = toggle_startup_window(&mut state, 1);
        let DesktopAction::SendDesktopServiceEvent { body, .. } = action else {
            panic!("saving again asks again, not {action:?}");
        };
        let capture = serde_json::from_slice::<serde_json::Value>(&body).unwrap()["capture"]
            .as_u64()
            .unwrap();
        let at_limit = nested_array(MAX_WINDOW_STATE_DEPTH);
        let stored = state_call(
            &mut state,
            33,
            TERMINAL_LAUNCH,
            &[],
            store(capture, at_limit.clone()),
        );
        assert_eq!(reply(&stored)["result"], "stored");
        let mut state = migrate_state(state);
        validate_private_state(&state).unwrap();
        let saved_window = saved(&state)[0].windows[0].clone();
        assert_eq!(saved_window.state, Some(at_limit.clone()));

        let id = saved_window.id.to_string();
        let restored = state_call(
            &mut state,
            34,
            TERMINAL_LAUNCH,
            &[("startup_window", id.as_str())],
            serde_json::json!({
                "service": "startup_state", "version": 1, "operation": "restore",
            }),
        );
        assert_eq!(reply(&restored)["state"], at_limit);
    }
}
