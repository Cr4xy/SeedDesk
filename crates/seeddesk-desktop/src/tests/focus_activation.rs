#[track_caller]
fn window_event(state: DesktopState, event: DesktopEvent) -> DesktopState {
    let (state, action) = send_event(state, event);
    assert_eq!(action, DesktopAction::None);
    state
}

#[track_caller]
fn window_arrived(state: DesktopState, window: u64, desktop_initiated: bool) -> DesktopState {
    window_event(
        state,
        DesktopEvent::WindowArrived {
            window,
            desktop_initiated,
        },
    )
}

fn arriving_window(id: u64, arrival: WindowArrival, parent: Option<u64>) -> DesktopWindow {
    DesktopWindow {
        arrival,
        parent,
        client_app_id: format!("focus-policy-{id}"),
        ..window_at(id, "focus-policy")
    }
}

fn window_stands_above(state: &DesktopState, above: u64, below: u64) -> bool {
    let standing = |target: u64| state.windows.iter().position(|window| window.id == target);
    match (standing(above), standing(below)) {
        (Some(above), Some(below)) => above > below,
        _ => false,
    }
}

#[track_caller]
fn woken_after(state: DesktopState, elapsed_micros: u64) -> DesktopState {
    send_answered_event(state, DesktopEvent::Wake { elapsed_micros }).0
}

fn attention_drawn(state: &DesktopState) -> bool {
    state
        .scene
        .iter()
        .any(|element| element.rgba == window_attention_rgba())
}

#[test]
fn window_arrival_focus_attention_and_stacking_policy() {
    #[derive(Clone, Copy)]
    enum Owner {
        Busy,
        Idle,
        Conn(&'static str, u64),
        Dialog(&'static str, u64),
        OwnTerm(u64),
        Launch(&'static str, u64),
    }
    #[derive(Clone, Copy)]
    enum Kind {
        Launched,
        Opened,
        Dialog,
        X11,
    }
    const BROWSER: &str = "org.example.Browser";
    const MAIL: &str = "org.example.Mail";
    const LAUNCHER: &str = "com.example.Launcher";
    const CGAME: &str = "com.example.Game";
    const OGAME: &str = "org.example.Game";
    const TERM: &str = "org.example.Terminal";
    const ACT: &str = "org.seeddesk.ActivationSource";
    const FP: &str = "focus-policy";
    const FP4: Option<&str> = Some("focus-policy-4");
    const TID: &str = TERMINAL_APPLICATION_ID;

    // (name, owner, kind, app, client_id, conn, expected_focus)
    type Row = (
        &'static str,
        Owner,
        Kind,
        &'static str,
        Option<&'static str>,
        u64,
        u64,
    );
    const CASES: &[Row] = &[
        ("desktop launch", Owner::Busy, Kind::Launched, FP, FP4, 0, 4),
        (
            "background toplevel",
            Owner::Busy,
            Kind::Opened,
            FP,
            FP4,
            0,
            1,
        ),
        (
            "same conn",
            Owner::Conn(BROWSER, 7),
            Kind::Opened,
            "browser",
            Some(BROWSER),
            7,
            4,
        ),
        (
            "other conn",
            Owner::Conn(BROWSER, 7),
            Kind::Opened,
            "mail",
            Some(MAIL),
            9,
            1,
        ),
        (
            "shared conn app",
            Owner::Conn(LAUNCHER, 7),
            Kind::Opened,
            "game",
            Some(CGAME),
            7,
            4,
        ),
        (
            "dialog owner",
            Owner::Dialog(BROWSER, 7),
            Kind::Opened,
            "browser",
            Some(BROWSER),
            7,
            4,
        ),
        (
            "own program",
            Owner::OwnTerm(7),
            Kind::Opened,
            TID,
            Some(TID),
            7,
            4,
        ),
        (
            "inherited helper",
            Owner::OwnTerm(0),
            Kind::Opened,
            TID,
            None,
            0,
            1,
        ),
        (
            "forked conn",
            Owner::Conn(ACT, 7),
            Kind::Opened,
            "activation",
            Some(ACT),
            8,
            1,
        ),
        ("child dialog", Owner::Busy, Kind::Dialog, FP, FP4, 0, 4),
        ("idle keyboard", Owner::Idle, Kind::Opened, FP, FP4, 0, 4),
        (
            "x11 with class",
            Owner::Launch(TERM, 7),
            Kind::X11,
            "game",
            Some(OGAME),
            8,
            4,
        ),
        (
            "x11 no class",
            Owner::Launch(TERM, 7),
            Kind::X11,
            "game",
            Some(""),
            8,
            4,
        ),
        (
            "wayland no token",
            Owner::Launch(TERM, 7),
            Kind::Opened,
            "game",
            Some(OGAME),
            8,
            1,
        ),
    ];

    let launch = DesktopApplicationInstance::Launch { serial: 44 };
    for &(name, owner, kind, app, client_id, conn, focus) in CASES {
        let mut state = migrate_state(click_focus_state());
        let mut same_launch = false;
        match owner {
            Owner::Busy => assert!(state.focused_window.is_some(), "case {name}"),
            Owner::Idle => {
                state.focused_window = None;
                state.windows.clear();
            }
            Owner::Conn(id, c) => {
                state.windows[0].client_app_id = id.to_owned();
                state.windows[0].client_connection = c;
            }
            Owner::Dialog(id, c) => {
                state.windows[0].client_app_id = id.to_owned();
                state.windows[0].client_connection = c;
                state.windows.push(DesktopWindow {
                    parent: Some(1),
                    client_app_id: id.to_owned(),
                    client_connection: c,
                    ..window_at(5, app)
                });
                state.focused_window = Some(5);
                state = migrate_state(state);
                assert_eq!(state.focused_window, Some(5), "case {name}");
            }
            Owner::OwnTerm(c) => {
                state.windows[0].application_id = Some(TID.to_owned());
                state.windows[0].client_app_id = TID.to_owned();
                state.windows[0].client_connection = c;
            }
            Owner::Launch(id, c) => {
                same_launch = true;
                state.windows[0].client_app_id = id.to_owned();
                state.windows[0].client_connection = c;
                state.windows[0].application_instance = Some(launch);
            }
        }
        let mut incoming = DesktopWindow {
            arrival: match kind {
                Kind::Launched => WindowArrival::Launched,
                _ => WindowArrival::Opened,
            },
            parent: matches!(kind, Kind::Dialog).then_some(1),
            client_connection: conn,
            application_instance: same_launch.then_some(launch),
            external_parent_handles: matches!(kind, Kind::X11)
                .then(|| "x11:1a00002".to_owned())
                .into_iter()
                .collect(),
            ..window_at(4, app)
        };
        if let Some(cid) = client_id {
            incoming.client_app_id = cid.to_owned();
        }
        state.windows.push(incoming);

        let state = window_arrived(state, 4, matches!(kind, Kind::Launched));
        assert_eq!(state.focused_window, Some(focus), "case {name}");
        let attn = &owned_generation_state(&state).attention_windows;
        if focus == 4 {
            assert!(
                attn.is_empty() && top_window_id(&state) == Some(4),
                "case {name}"
            );
        } else {
            assert_eq!(attn, &[4], "case {name}");
            assert!(
                attention_drawn(&state) && window_stands_above(&state, 1, 4),
                "case {name}"
            );
        }
    }

    // Dialog arriving into a family whose print dialog holds focus stays above its parent.
    let mut state = migrate_state(click_focus_state());
    assert_eq!(state.focused_window, Some(1));
    assert_eq!(
        printing_begin(&mut state, printing_request()),
        DesktopAction::None
    );
    assert!(print_claims_keyboard(&state));
    state.windows.push(DesktopWindow {
        mapped: false,
        ..arriving_window(4, WindowArrival::Opened, Some(1))
    });
    let state = window_arrived(state, 4, false);
    assert_eq!(state.focused_window, Some(1));
    assert!(window_stands_above(&state, 4, 1));
    assert!(owned_generation_state(&state).attention_windows.is_empty());
}

#[test]
fn a_print_dialogs_own_window_arriving_after_its_request_comes_forward_under_it() {
    let mut state = migrate_state(click_focus_state());
    assert_eq!(state.focused_window, Some(1));
    let mut request = printing_request();
    request.parent_window = "wayland:print-parent".into();
    state.windows.push(DesktopWindow {
        application_id: Some("trusted-browser".into()),
        application_instance: Some(DesktopApplicationInstance::Launch { serial: 44 }),
        external_parent_handles: vec![request.parent_window.clone()],
        ..arriving_window(4, WindowArrival::Opened, None)
    });
    assert_eq!(printing_begin(&mut state, request), DesktopAction::None);
    assert!(print_claims_keyboard(&state));
    let state = window_arrived(state, 4, false);
    assert_eq!(state.focused_window, Some(4));
    assert!(
        window_stands_above(&state, 4, 1),
        "the dialog's window, and the dialog drawn over it, stand in front"
    );
    assert!(owned_generation_state(&state).attention_windows.is_empty());

    // Any other window arriving while the dialog holds the keyboard waits.
    let mut state = state;
    state
        .windows
        .push(arriving_window(5, WindowArrival::Opened, None));
    let state = window_arrived(state, 5, false);
    assert_eq!(state.focused_window, Some(4));
    assert_eq!(owned_generation_state(&state).attention_windows, vec![5]);
}

#[test]
fn window_activation_requests_handle_waiting_unmapped_and_locked_states() {
    const CASES: &[(&str, bool, bool, Option<u64>, bool)] = &[
        ("mapped waiting", true, false, Some(4), false),
        ("unmapped before first frame", false, false, Some(4), false),
        ("behind lock curtain", true, true, None, true),
    ];
    for &(name, mapped, locked, expected_focus, expect_attention) in CASES {
        let mut state = migrate_state(click_focus_state());
        state.windows.push(DesktopWindow {
            mapped,
            ..arriving_window(4, WindowArrival::Opened, None)
        });
        let state = if locked {
            let _ = lock_desktop(&mut state);
            state
        } else {
            let arrived = window_arrived(state, 4, false);
            assert!(window_stands_above(&arrived, 1, 4), "case {name}");
            arrived
        };
        let state = window_event(state, DesktopEvent::WindowActivationRequested { window: 4 });
        assert_eq!(state.focused_window, expected_focus, "case {name}");
        let attn = &owned_generation_state(&state).attention_windows;
        if expect_attention {
            assert_eq!(attn, &[4], "case {name}");
        } else {
            assert!(
                attn.is_empty() && top_window_id(&state) == Some(4),
                "case {name}"
            );
        }
    }
}

#[test]
fn attention_and_foreground_state_survive_reload_prune_and_stay_bounded() {
    let mut state = migrate_state(click_focus_state());
    state
        .windows
        .push(arriving_window(4, WindowArrival::Opened, None));
    let waiting = window_arrived(state, 4, false);

    let reloaded = migrate_state(waiting.clone());
    assert_eq!(reloaded.focused_window, Some(1));
    assert_eq!(owned_generation_state(&reloaded).attention_windows, vec![4]);
    assert_eq!(window_order(&reloaded), window_order(&waiting));

    let mut closed = waiting;
    closed.windows.retain(|window| window.id != 4);
    let restored = restore_state(closed);
    assert!(owned_generation_state(&restored)
        .attention_windows
        .is_empty());
    assert_eq!(restored.focused_window, Some(1));

    let mut oversized = migrate_state(click_focus_state());
    update_generation_state(&mut oversized, |g| {
        g.attention_windows = (1..=MAX_ATTENTION_WINDOWS as u64 + 1).collect();
    });
    assert!(matches!(
        restore(oversized),
        DesktopResponse::Rejected { reason } if reason.contains("focus policy state exceeds")
    ));

    let mut legacy = migrate_state(click_focus_state());
    let old: ForegroundLaunch = serde_json::from_value(
        serde_json::json!({"application_id":"viewer","remaining_micros":20_000_000}),
    )
    .unwrap();
    update_generation_state(&mut legacy, |g| g.foreground_launches.push(old));
    assert!(generation_state(&migrate_state(legacy))
        .foreground_launches
        .is_empty());
}

#[test]
fn a_waiting_window_flashes_its_bar_button_and_then_stays_lit() {
    let mut state = migrate_state(click_focus_state());
    state
        .windows
        .push(arriving_window(4, WindowArrival::Opened, None));
    let state = window_arrived(state, 4, false);
    assert!(attention_drawn(&state));
    assert!(state
        .wake_after_micros
        .is_some_and(|w| w <= ATTENTION_FLASH_HALF_MICROS));
    let state = woken_after(state, ATTENTION_FLASH_HALF_MICROS);
    assert!(!attention_drawn(&state));
    let state = woken_after(state, ATTENTION_FLASH_HALF_MICROS);
    assert!(attention_drawn(&state));
    let state = woken_after(state, ATTENTION_FLASH_MICROS);
    assert!(attention_drawn(&state));
    let state = woken_after(state, ATTENTION_FLASH_HALF_MICROS);
    assert!(attention_drawn(&state));
    assert_eq!(
        owned_generation_state(&state).attention_flash.get(&4),
        Some(&ATTENTION_FLASH_MICROS)
    );
    let state = window_event(state, DesktopEvent::WindowActivationRequested { window: 4 });
    assert!(!attention_drawn(&state));
    assert!(owned_generation_state(&state).attention_flash.is_empty());
}

#[test]
fn foreground_launch_permissions_follow_service_stamps_and_arrival_order() {
    let tagged_viewer = |state: &mut DesktopState, request: u64| {
        let mut launch = launch_application_from_service(
            "viewer",
            state.windows[0].rectangle,
            LaunchSize::Desktop,
            BTreeMap::new(),
            request,
        );
        tag_application_launches(state, &mut launch);
        launch
    };

    for (asked_by_in_use, expected_focus) in [(true, 4), (false, 1)] {
        let mut state = migrate_state(click_focus_state());
        let in_use = DesktopApplicationInstance::Launch { serial: 44 };
        let elsewhere = DesktopApplicationInstance::Launch { serial: 45 };
        state.windows[0].application_instance = Some(in_use);
        let launch = tagged_viewer(&mut state, 91);
        let launch_context = expect_launch(&launch).launch_context;
        let requester = if asked_by_in_use { in_use } else { elsewhere };
        if service_request_is_in_use(&state, requester) {
            remember_service_launches(&mut state, 91, &launch);
        }
        state.windows.push(DesktopWindow {
            arrival: WindowArrival::Launched,
            launch_context,
            client_app_id: "org.example.Viewer".to_owned(),
            ..window_at(4, "viewer")
        });
        let state = window_arrived(state, 4, false);
        assert_eq!(
            state.focused_window,
            Some(expected_focus),
            "in_use={asked_by_in_use}"
        );
        assert!(owned_generation_state(&state)
            .foreground_launches
            .is_empty());
    }

    for reversed in [false, true] {
        let mut state = migrate_state(click_focus_state());
        let background = tagged_viewer(&mut state, 92);
        let launch = tagged_viewer(&mut state, 91);
        remember_service_launches(
            &mut state,
            91,
            &desktop_actions([background.clone(), launch.clone()]),
        );
        for (id, launch_context) in [
            (4, expect_launch(&launch).launch_context),
            (5, expect_launch(&background).launch_context),
        ] {
            state.windows.push(DesktopWindow {
                launch_context,
                arrival: WindowArrival::Launched,
                ..window_at(id, "viewer")
            });
        }
        for id in if reversed { [5, 4] } else { [4, 5] } {
            assert_eq!(
                take_foreground_launch(&mut state, id),
                id == 4,
                "rev={reversed} id={id}"
            );
            if id == 5 && reversed {
                assert_eq!(generation_state(&state).foreground_launches.len(), 1);
            }
        }
        assert!(generation_state(&state).foreground_launches.is_empty());
    }

    let catalog = hold_catalog(vec![catalog_app("viewer", 1000, 640)]);
    let mut state = migrate_state(click_focus_state());
    state.repository_catalog_id = catalog.identity.clone();
    let instance = DesktopApplicationInstance::Launch { serial: 44 };
    state.windows[0].application_id = Some(FILE_EXPLORER_APPLICATION_ID.into());
    state.windows[0].application_instance = Some(instance);
    let (state, action) = pointer_event(
        state,
        DesktopEvent::DesktopServiceRequest {
            request: 91,
            confined_network: None,
            source: DesktopServiceRequestSource::Application,
            principal: None,
            authenticated_relay: false,
            authenticated_image: None,
            application_id: FILE_EXPLORER_APPLICATION_ID.into(),
            application_instance: instance,
            origin: own_program("/usr/bin/file-explorer", 4242),
            body: open_with_open_body(
                "text/plain",
                b"/tmp/example.txt",
                OpenWithProgramKind::App,
                "viewer",
            ),
            descriptor: false,
        },
    );
    let launches: Vec<_> = flatten_actions(action.clone())
        .into_iter()
        .filter(|item| matches!(item, DesktopAction::LaunchApplication { .. }))
        .collect();
    assert_eq!(launches.len(), 1, "{action:?}");
    let launch_context = expect_launch(&launches[0]).launch_context;
    assert_ne!(launch_context, 0);
    let fg = &generation_state(&state).foreground_launches;
    assert_eq!(fg.len(), 1);
    assert_eq!(fg[0].launch_context, launch_context);
}
