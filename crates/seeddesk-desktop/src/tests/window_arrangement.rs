#[test]
fn scene_delta_omits_unchanged_and_rebuilds_changed_scenes() {
    let (_, mut held) = broker_round_trip(&arrangement_state(), pointer_motion(400.0, 300.0));
    assert!(held.scene.len() > 16);
    let shell = held.scene.clone();
    for step in 0..3 {
        let (wire, applied) =
            broker_round_trip(&held, pointer_motion(401.0 + f64::from(step), 300.0));
        assert!(
            wire.scene.is_empty() && wire.scene_id == held.scene_id && applied.scene == shell,
            "step {step}"
        );
        held = applied;
    }

    let (wire, applied) = broker_round_trip(&held, pointer_down_event(1, pt(20.0, 1063.0)));
    assert_ne!(wire.scene_id, held.scene_id);
    assert_eq!(
        applied.scene_id,
        composition_identity(&applied.scene, &applied.scene_rasters)
    );
    assert_ne!(applied.scene, held.scene);
}

#[test]
fn a_window_drag_keeps_the_focus_ring_at_every_position() {
    forget_pointer_motion();
    let (_, held) = broker_round_trip(&arrangement_state(), pointer_motion(400.0, 300.0));
    assert_eq!(border_bands(&held), whole_border(FLOATING));
    let (_, mut held) =
        broker_round_trip(&press_for_client_move(held, 272, 1), window_move_request(1));
    assert!(
        drag_state(&held).is_some()
            && border_bands(&held) == whole_border(FLOATING)
            && held.scene.len() > 16
    );

    for (step, position) in [pt(500.0, 350.0), pt(600.0, 400.0), pt(700.0, 450.0)]
        .into_iter()
        .enumerate()
    {
        let before = window_rectangle(&held, 1);
        let (wire, applied) = broker_round_trip(&held, DesktopEvent::PointerMotion { position });
        assert_ne!(window_rectangle(&applied, 1), before, "step {step}");
        assert_ne!(wire.scene_id, held.scene_id, "step {step}");
        assert_eq!(
            border_bands(&applied),
            whole_border(window_rectangle(&applied, 1)),
            "step {step}"
        );
        held = applied;
    }

    let rel = pointer_button_on(
        272,
        held.pointer,
        DesktopPointerButtonState::Released,
        Some(1),
    );
    let (wire, released) = broker_round_trip(&held, rel);
    assert!(
        drag_state(&released).is_none() && wire.scene_id == held.scene_id && wire.scene.is_empty()
    );
    assert_eq!(
        border_bands(&released),
        whole_border(window_rectangle(&released, 1))
    );
}

#[test]
fn a_scoped_cursor_stays_inside_its_visible_window_and_leaves_human_state_alone() {
    let mut state = arrangement_state();
    refresh_scene(&mut state);
    let content = state.windows[0]
        .presentation
        .frame
        .inset(state.windows[0].rectangle);
    let pos = Some(pt(f64::from(content.width - 3), 20.0));
    state
        .remote_input
        .push(remote_input_for(1, false, pos, vec![content], "", 0));
    let (human, focused) = (state.pointer, state.focused_window);
    refresh_scene(&mut state);
    assert!(!state.appearance.foreground.is_empty());
    assert!(state
        .appearance
        .foreground
        .iter()
        .all(|i| !i.pointer_opaque && i.rectangle.fits(content)));
    assert_eq!((state.pointer, state.focused_window), (human, focused));

    let mut occluder = state.windows[0].clone();
    occluder.id = 2;
    state.windows.push(occluder);
    refresh_scene(&mut state);
    assert!(state.appearance.foreground.is_empty());

    state.windows.pop();
    let visible = state.clone();
    minimize_window(&mut state, 1);
    refresh_scene(&mut state);
    assert!(state.appearance.foreground.is_empty());

    state = visible;
    state.remote_input[0].paused = true;
    refresh_scene(&mut state);
    assert!(state.appearance.foreground.is_empty());
}

fn arrangement_state() -> DesktopState {
    let mut state = screen_state(pt(100.0, 100.0), &two_screens());
    state.revision = 5;
    state.windows = vec![test_window(1, FLOATING).with_app("terminal")];
    state.focused_window = Some(1);
    state
}

fn arrow(state: DesktopState, evdev_code: u32, shift: bool) -> DesktopState {
    let modifiers = ShortcutModifiers {
        logo: true,
        shift,
        ..MOD_NONE
    };
    let state = physical_key_state(state, modifiers);
    let before = state.clone();
    let (after, action, consumed) = press_key(state, modifiers, evdev_code);
    assert!(action == DesktopAction::None && consumed);
    validate_migration(&before, &after).expect("arranged desktop validates");
    after
}

fn placed(state: &DesktopState) -> (Rect, bool) {
    let w = state.windows.iter().find(|w| w.id == 1).unwrap();
    (w.rectangle, w.presentation.maximized)
}

fn holds_a_screen(state: &DesktopState) -> bool {
    state
        .windows
        .iter()
        .find(|w| w.id == 1)
        .unwrap()
        .presentation
        .fullscreen
}

#[test]
fn super_arrow_arrangement_and_fullscreen_step_table() {
    #[derive(Clone, Copy)]
    struct Step(u32, bool, Rect, bool, bool, bool, Option<u64>);
    const fn mv(k: u32, r: Rect) -> Step {
        Step(k, false, r, false, false, true, Some(1))
    }
    const fn sh(k: u32, r: Rect) -> Step {
        Step(k, true, r, false, false, true, Some(1))
    }
    const fn mx(k: u32, r: Rect) -> Step {
        Step(k, false, r, true, false, true, Some(1))
    }
    const fn fs(k: u32, s: bool, r: Rect) -> Step {
        Step(k, s, r, false, true, true, Some(1))
    }
    const L: u32 = LEFT_EVDEV_CODE;
    const R: u32 = RIGHT_EVDEV_CODE;
    const U: u32 = UP_EVDEV_CODE;
    const D: u32 = DOWN_EVDEV_CODE;
    const QTR_R: Rect = rect(1920, 495, 640, 495);
    const TOP_R: Rect = rect(960, 0, 960, 523);
    const HIDE: Step = Step(D, false, FLOATING, false, false, false, None);

    const CASES: &[(&str, bool, &[Step])] = &[
        (
            "halves",
            false,
            &[mv(L, LEFT_HALF), mv(R, RIGHT_HALF), mv(L, LEFT_HALF)],
        ),
        (
            "cross",
            false,
            &[
                mv(R, RIGHT_HALF),
                mv(R, BESIDE_LEFT_HALF),
                mv(L, RIGHT_HALF),
                mv(L, LEFT_HALF),
                mv(L, LEFT_HALF),
            ],
        ),
        (
            "ladder",
            false,
            &[
                mx(U, FILLED),
                fs(U, false, WHOLE_SCREEN),
                fs(U, false, WHOLE_SCREEN),
                mx(D, FILLED),
                mv(D, FLOATING),
            ],
        ),
        ("fs_free", true, &[mv(D, FLOATING)]),
        (
            "fs_stay",
            true,
            &[
                fs(U, false, WHOLE_SCREEN),
                fs(L, false, WHOLE_SCREEN),
                fs(L, true, WHOLE_SCREEN),
            ],
        ),
        (
            "fs_unfree",
            true,
            &[fs(R, false, BESIDE_WHOLE_SCREEN), mv(D, BESIDE_FLOATING)],
        ),
        (
            "fs_unfill",
            false,
            &[
                mx(U, FILLED),
                fs(U, false, WHOLE_SCREEN),
                fs(R, false, BESIDE_WHOLE_SCREEN),
                mx(D, BESIDE_FILLED),
                mv(D, BESIDE_FLOATING),
            ],
        ),
        (
            "quarters",
            false,
            &[
                mv(L, LEFT_HALF),
                mv(U, TOP_LEFT),
                mv(D, LEFT_HALF),
                mv(D, BOTTOM_LEFT),
                mv(U, LEFT_HALF),
                mv(U, TOP_LEFT),
                mx(U, FILLED),
            ],
        ),
        (
            "qtr_row",
            false,
            &[
                mv(L, LEFT_HALF),
                mv(D, BOTTOM_LEFT),
                mv(R, BOTTOM_RIGHT),
                mv(R, QTR_R),
            ],
        ),
        (
            "walk",
            false,
            &[
                mv(L, LEFT_HALF),
                mv(R, RIGHT_HALF),
                mv(D, BOTTOM_RIGHT),
                mv(U, RIGHT_HALF),
                mv(U, TOP_R),
                mx(U, FILLED),
                mv(D, FLOATING),
            ],
        ),
        (
            "minimize",
            false,
            &[mv(L, LEFT_HALF), mv(D, BOTTOM_LEFT), mv(D, FLOATING), HIDE],
        ),
        (
            "shift_free",
            false,
            &[sh(R, BESIDE_FLOATING), sh(L, FLOATING)],
        ),
        (
            "shift_half",
            false,
            &[
                mv(L, LEFT_HALF),
                sh(R, BESIDE_LEFT_HALF),
                sh(R, BESIDE_LEFT_HALF),
            ],
        ),
    ];

    let run = |name: &str, start_fs: bool, steps: &[Step]| {
        let mut state = arrangement_state();
        if start_fs {
            fullscreen_window(&mut state, 1);
            state = migrate_state(state);
            assert_eq!(
                (placed(&state), holds_a_screen(&state)),
                ((WHOLE_SCREEN, false), true),
                "{name}"
            );
        }
        for (i, &Step(k, s, r, m, f, shown, focus)) in steps.iter().enumerate() {
            state = arrow(state, k, s);
            assert_eq!(placed(&state), (r, m), "{name}#{i}");
            assert_eq!(
                (
                    holds_a_screen(&state),
                    state.windows[0].presentation.shown,
                    state.focused_window
                ),
                (f, shown, focus),
                "{name}#{i}"
            );
        }
    };
    for &(name, start_fs, steps) in CASES {
        run(name, start_fs, steps);
    }
    for carry in [false, true] {
        run(
            if carry { "fs_carry" } else { "fs_move" },
            true,
            &[
                fs(R, carry, BESIDE_WHOLE_SCREEN),
                fs(R, carry, BESIDE_WHOLE_SCREEN),
                fs(L, carry, WHOLE_SCREEN),
                mv(D, FLOATING),
            ],
        );
    }
}

#[test]
fn arrangement_key_passthrough_focus_and_mode_guards() {
    for mods in [MOD_NONE, MOD_SHIFT, MOD_CTRL] {
        for code in [
            LEFT_EVDEV_CODE,
            RIGHT_EVDEV_CODE,
            UP_EVDEV_CODE,
            DOWN_EVDEV_CODE,
        ] {
            let (state, action, consumed) = press_key(arrangement_state(), mods, code);
            assert_eq!(
                (action, consumed, placed(&state)),
                (DesktopAction::None, false, (FLOATING, false))
            );
        }
    }
    for shift in [false, true] {
        let mods = ShortcutModifiers {
            logo: true,
            shift,
            ..MOD_NONE
        };
        let (state, _, consumed) = press_key(arrangement_state(), mods, UP_EVDEV_CODE);
        assert_eq!(consumed, !shift);
        if shift {
            assert_eq!(placed(&state), (FLOATING, false));
        }
    }

    let (settled, _, _) = press_key(arrangement_state(), MOD_NONE, TERMINAL_EVDEV_CODE);
    for (mods, code) in [
        (MOD_NONE, TERMINAL_EVDEV_CODE),
        (MOD_NONE, LEFT_EVDEV_CODE),
        (MOD_CTRL, RIGHT_EVDEV_CODE),
        (MOD_SUPER_SHIFT, UP_EVDEV_CODE),
    ] {
        let before = physical_key_state(settled.clone(), mods);
        let (after, action, consumed) = press_key(before.clone(), mods, code);
        assert_eq!(
            (consumed, action, after),
            (false, DesktopAction::None, before)
        );
    }
    let settled = physical_key_state(settled, MOD_SUPER);
    let rel = key_press(LEFT_EVDEV_CODE).mods(MOD_SUPER).released();
    let (after, action, consumed) = key_event(settled.clone(), rel);
    assert_eq!(
        (consumed, action, after),
        (false, DesktopAction::None, settled)
    );

    let mut unmapped = arrangement_state();
    unmapped.windows[0].mapped = false;
    assert_eq!(
        press_key(unmapped, MOD_NONE, TERMINAL_EVDEV_CODE)
            .0
            .focused_window,
        Some(1)
    );
    let mut withheld = arrangement_state();
    withheld.windows[0].presentation.shown = false;
    withheld.windows[0].presentation.minimized = true;
    assert_eq!(
        press_key(withheld, MOD_NONE, TERMINAL_EVDEV_CODE)
            .0
            .focused_window,
        None
    );

    assert_eq!(
        placed(&arrow(
            with_lock(arrangement_state()),
            LEFT_EVDEV_CODE,
            false
        )),
        (FLOATING, false)
    );
    let mut dragged = arrangement_state();
    update_generation_state(&mut dragged, |g| {
        g.drag = Some(window_drag(1, 272, 10.0, 10.0))
    });
    assert_eq!(
        placed(&arrow(dragged, LEFT_EVDEV_CODE, false)),
        (FLOATING, false)
    );
}

fn opened_window(id: u64, parent: Option<u64>, width: i32, height: i32) -> DesktopWindow {
    DesktopWindow {
        parent,
        arrival: WindowArrival::Opened,
        client_size: Some(WindowSize { width, height }),
        ..test_window(id, rect(0, 0, width, height)).with_app(TERMINAL_APPLICATION_ID)
    }
}

fn launched_window(id: u64, rectangle: Rect) -> DesktopWindow {
    DesktopWindow {
        launch_context: 0,
        rectangle,
        arrival: WindowArrival::Launched,
        client_size: None,
        ..opened_window(id, None, rectangle.width, rectangle.height)
    }
}

fn program_sized_window(id: u64, launch: Rect, width: i32, height: i32) -> DesktopWindow {
    DesktopWindow {
        launch_context: 0,
        rectangle: Rect {
            width,
            height,
            ..launch
        },
        arrival: WindowArrival::Launched,
        client_size: Some(WindowSize { width, height }),
        ..opened_window(id, None, width, height)
    }
}

#[test]
fn window_initial_placement_for_dialogs_opened_and_launched_windows() {
    let screen = output();
    let area = work_area(shell(screen));
    let screens = two_screens();
    let place = |outs: &[Rect], ptr: Point, wins: Vec<DesktopWindow>| {
        let mut s = screen_state(ptr, outs);
        s.windows = wins;
        migrate_state(s)
    };
    assert_eq!(
        application_placement(
            pt(400.0, 590.0),
            &[shell(screen)],
            TERMINAL_WIDTH,
            TERMINAL_HEIGHT
        ),
        Some(area)
    );

    let parent_mid = rect(100, 60, 500, 400);
    let dialog_mid = rect(230, 200, 240, 120);
    let mut placed_mid = place(
        &[screen],
        pt(20.0, 20.0),
        vec![
            launched_window(1, parent_mid),
            opened_window(2, Some(1), 240, 120),
        ],
    );
    assert_eq!(
        (
            window_rectangle(&placed_mid, 1),
            window_rectangle(&placed_mid, 2)
        ),
        (parent_mid, dialog_mid)
    );
    let carried = Rect {
        x: 0,
        y: 0,
        ..dialog_mid
    };
    window_mut(&mut placed_mid, 2).rectangle = carried;
    assert_eq!(window_rectangle(&migrate_state(placed_mid), 2), carried);

    let mut legacy = screen_state(pt(20.0, 20.0), &[screen]);
    legacy.windows = vec![
        launched_window(1, parent_mid),
        opened_window(2, Some(1), 240, 120),
    ];
    let mut written = serde_json::to_value(GenerationState::default()).unwrap();
    written
        .as_object_mut()
        .unwrap()
        .remove("placed_windows")
        .unwrap();
    legacy.generation_state = written.into();
    assert_eq!(window_rectangle(&migrate_state(legacy), 2), dialog_mid);

    let parent_s1 = rect(screens[1].x + 200, 100, 400, 300);
    let s = place(
        &[screen],
        pt(20.0, 20.0),
        vec![
            launched_window(1, rect(600, 450, 200, 150)),
            opened_window(2, Some(1), 300, 220),
        ],
    );
    assert_eq!(
        window_rectangle(&s, 2),
        rect(area.right() - 300, area.bottom() - 220, 300, 220)
    );
    let s = place(
        &[screen],
        pt(20.0, 20.0),
        vec![
            launched_window(1, rect(40, 40, 300, 200)),
            opened_window(2, Some(1), 1600, 1200),
        ],
    );
    assert_eq!(window_rectangle(&s, 2), area);
    let s = place(
        &screens,
        pt(30.0, 30.0),
        vec![
            launched_window(1, parent_s1),
            opened_window(2, Some(1), 200, 100),
        ],
    );
    let dlg = window_rectangle(&s, 2);
    assert_eq!(dlg, rect(parent_s1.x + 100, parent_s1.y + 100, 200, 100));
    assert!(rectangle_fits(dlg, work_area(shell(screens[1]))));
    let s = place(
        &screens,
        pt(f64::from(screens[1].x) + 300.0, 400.0),
        vec![opened_window(1, None, 640, 480)],
    );
    assert_eq!(
        window_rectangle(&s, 1),
        centered_in_work_area(shell(screens[1]), 640, 480)
    );
    let s = place(
        &[screen],
        pt(400.0, 300.0),
        vec![opened_window(2, Some(404), 320, 240)],
    );
    assert_eq!(
        window_rectangle(&s, 2),
        centered_in_work_area(shell(screen), 320, 240)
    );

    let launch0 = centered_in_work_area(shell(screen), OPENED_WINDOW_WIDTH, OPENED_WINDOW_HEIGHT);
    let launch1 =
        centered_in_work_area(shell(screens[1]), OPENED_WINDOW_WIDTH, OPENED_WINDOW_HEIGHT);
    let s = place(
        &[screen],
        pt(20.0, 20.0),
        vec![program_sized_window(1, launch0, 372, 528)],
    );
    assert_eq!(
        window_rectangle(&s, 1),
        centered_in_work_area(shell(screen), 372, 528)
    );
    let s = place(
        &screens,
        pt(30.0, 30.0),
        vec![program_sized_window(1, launch1, 420, 300)],
    );
    assert_eq!(
        window_rectangle(&s, 1),
        centered_in_work_area(shell(screens[1]), 420, 300)
    );
    let framed = place(
        &[screen],
        pt(20.0, 20.0),
        vec![DesktopWindow {
            decoration: WindowDecoration::Server,
            ..program_sized_window(1, launch0, 372, 528)
        }],
    );
    let pf = window_rectangle(&framed, 1);
    assert_eq!(
        pf,
        centered_in_work_area(shell(screen), 372, 528 + title_bar_height())
    );
    assert_eq!(window_frame(&framed.windows[0]).inset(pf).height, 528);
    let fallback = place(
        &[screen],
        pt(20.0, 20.0),
        vec![DesktopWindow {
            rectangle: launch0,
            client_size: None,
            ..program_sized_window(1, launch0, launch0.width, launch0.height)
        }],
    );
    assert_eq!(window_rectangle(&fallback, 1), launch0);

    let launched = rect(12, 34, 300, 200);
    let explicit = place(
        &[screen],
        pt(700.0, 500.0),
        vec![launched_window(1, launched)],
    );
    assert_eq!(window_rectangle(&explicit, 1), launched);
    let g = owned_generation_state(&explicit);
    assert!(g.placed_windows.is_empty());
    assert_eq!(
        g.desktops.windows.get(&1),
        Some(&VirtualDesktopWindow {
            desktop: 0,
            minimized: false,
            ..Default::default()
        })
    );
}

#[test]
fn generation_manifest_controller_companions_and_wm_policy() {
    let home = tempfile::tempdir().unwrap();
    let layout = seeddesk_core::locations::RuntimeLocations::test_account(
        unsafe { libc::geteuid() },
        home.path(),
    );
    let controller = layout
        .resolve(TRUSTED_CONTROLLER_PATH)
        .to_string_lossy()
        .into_owned();
    let manifest =
        super::manifest::generation_manifest_with_controller(desktop_policy(), controller.clone());
    assert!(validate_application_registry(&manifest.applications).is_ok());

    let mutator = manifest
        .applications
        .iter()
        .find(|a| a.id == MUTATOR_APPLICATION_ID)
        .unwrap();
    for var in [
        "SEEDDESK_CODEX_PATH",
        "SEEDDESK_CLAUDE_PATH",
        "SEEDDESK_GEMINI_PATH",
    ] {
        assert!(!mutator.environment.contains_key(var), "{var}");
    }
    let expected_path = ApplicationValue::SessionHome {
        prefix: String::new(),
        suffix: "/.local/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin".into(),
    };
    assert_eq!(mutator.environment.get("PATH"), Some(&expected_path));
    assert_eq!(
        mutator.environment.get(TRUSTED_CONTROLLER_ENV),
        Some(&ApplicationValue::Literal {
            text: controller.clone()
        })
    );
    let opt = |n: &str, p: &str| ApplicationValue::OptionalLaunchParameter {
        name: n.into(),
        prefix: p.into(),
        suffix: String::new(),
    };
    assert_eq!(
        mutator.arguments,
        vec![
            opt(
                MUTATOR_APPLICATION_CRASH_PARAMETER,
                MUTATOR_APPLICATION_CRASH_ARGUMENT_PREFIX
            ),
            opt(
                MUTATOR_APPEARANCE_CRASH_PARAMETER,
                seeddesk_ui::appearance::investigation::ARGUMENT_PREFIX
            ),
            opt(
                DEPENDENCY_UPDATES_PARAMETER,
                DEPENDENCY_UPDATES_ARGUMENT_PREFIX
            ),
            opt(
                RUST_TOOLCHAIN_UPGRADE_PARAMETER,
                RUST_TOOLCHAIN_UPGRADE_ARGUMENT_PREFIX
            ),
        ]
    );

    let manager = manifest
        .applications
        .iter()
        .find(|a| a.id == MERGE_MANAGER_APPLICATION_ID)
        .unwrap();
    assert_eq!(
        manager.source,
        ApplicationSource::Bundled {
            artifact: MERGE_MANAGER_APPLICATION_ID.into()
        }
    );
    assert!(manager.arguments.is_empty());
    assert_eq!(
        manager.environment.get(TRUSTED_CONTROLLER_ENV),
        Some(&ApplicationValue::Literal { text: controller })
    );

    let policy = desktop_policy();
    assert_eq!(
        policy.x_window_manager_name.as_deref(),
        Some(X_WINDOW_MANAGER_NAME)
    );
    const RECOGNIZED: &[&str] = &[
        "Blackbox",
        "Compiz",
        "compiz",
        "Enlightenment",
        "Fluxbox",
        "KWin",
        "Metacity",
        "Mutter",
        "Mutter (Muffin)",
        "GNOME Shell",
        "Openbox",
        "Xfwm4",
        "matchbox",
        "e16",
    ];
    assert!(RECOGNIZED.contains(&X_WINDOW_MANAGER_NAME) && validate_policy(&policy).is_ok());
}

#[test]
fn generation_application_registry_environment_bus_and_display_server_contracts() {
    let _guard = AppearanceGuard::capture();
    let protected = [
        "DESKTOP_SESSION",
        "XDG_CURRENT_DESKTOP",
        "XDG_SESSION_DESKTOP",
        "XDG_SESSION_TYPE",
    ];
    let check_env = |env: &BTreeMap<String, ApplicationValue>, label: &str| {
        for (name, val) in appearance::ENVIRONMENT {
            assert_eq!(
                env.get(*name),
                Some(&ApplicationValue::Literal {
                    text: (*val).into()
                }),
                "{label} {name}"
            );
        }
        assert!(!env.contains_key("GTK_THEME"), "{label}");
        assert!(
            protected.iter().all(|name| !env.contains_key(*name)),
            "{label}"
        );
    };
    for theme in ["original", "paper"] {
        let mut snap = seeddesk_ui::appearance::Snapshot::default();
        snap.preferences.theme = seeddesk_ui::appearance::theme::ThemeName::new(theme).unwrap();
        seeddesk_ui::appearance::adopt(snap);
        let manifest = generation_manifest(desktop_policy());
        assert!(!manifest.applications.is_empty());
        for app in &manifest.applications {
            check_env(&app.environment, &format!("{theme} {}", app.id));
        }
        check_env(
            &manifest.repository_application_environment,
            &format!("{theme} repo"),
        );
        assert!(validate_application_registry(&manifest.applications).is_ok());
        assert!(
            seeddesk_core::desktop_protocol::validate_application_environment(
                &manifest.repository_application_environment
            )
            .is_ok()
        );
    }
    drop(_guard);

    let manifest = generation_manifest(desktop_policy());
    assert!(manifest.applications.iter().all(|a| {
        !matches!(a.id.as_str(), "files" | "file-manager")
            && a.arguments.iter().all(
                |arg| !matches!(arg, ApplicationValue::Literal { text } if text == "/usr/bin/nemo"),
            )
    }));
    assert_eq!(
        manifest
            .repository_application_environment
            .get("GVFS_REMOTE_VOLUME_MONITOR_IGNORE"),
        Some(&ApplicationValue::Literal { text: "1".into() })
    );

    let xwayland_apps = [
        "desktop-autostart",
        FILE_OPENER_APPLICATION_ID,
        DESKTOP_ENTRY_APPLICATION_ID,
        DESKTOP_ENTRY_DBUS_APPLICATION_ID,
        super::screen_reader_policy::SCREEN_READER_APPLICATION_ID,
        DESKTOP_ENTRY_DBUS_PAYLOAD_APPLICATION_ID,
        DESKTOP_ENTRY_DBUS_OPEN_APPLICATION_ID,
        DESKTOP_ENTRY_NATIVE_PAYLOAD_APPLICATION_ID,
    ];
    let bus_launches = [
        "desktop-autostart",
        FILE_OPENER_APPLICATION_ID,
        DESKTOP_ENTRY_APPLICATION_ID,
        DESKTOP_ENTRY_DBUS_APPLICATION_ID,
        INPUT_METHOD_APPLICATION_ID,
        DESKTOP_ENTRY_DBUS_PAYLOAD_APPLICATION_ID,
        DESKTOP_ENTRY_DBUS_OPEN_APPLICATION_ID,
        DESKTOP_ENTRY_NATIVE_PAYLOAD_APPLICATION_ID,
        super::screen_reader_policy::SCREEN_READER_APPLICATION_ID,
    ];
    let services = [
        (
            seeddesk_core::gvfs_protocol::SERVICE_APPLICATION,
            seeddesk_core::gvfs_protocol::SERVICE_ARGUMENT,
        ),
        (
            seeddesk_core::network_locations_protocol::SERVICE_APPLICATION,
            seeddesk_core::network_locations_protocol::SERVICE_ARGUMENT,
        ),
        (
            seeddesk_core::removable_devices_protocol::SERVICE_APPLICATION,
            seeddesk_core::removable_devices_protocol::SERVICE_ARGUMENT,
        ),
    ];
    let planned = session_bus_arguments(None);
    for app in &manifest.applications {
        let server = if xwayland_apps.contains(&app.id.as_str()) {
            ApplicationDisplayServer::XWayland
        } else {
            ApplicationDisplayServer::Wayland
        };
        assert_eq!(app.display_server, server, "{:?}", app.id);

        let held = app.source
            == ApplicationSource::Bundled {
                artifact: SESSION_BUS_HOLDER_ARTIFACT.into(),
            };
        if let Some((_, arg)) = services.iter().find(|(id, _)| *id == app.id) {
            let args = vec![ApplicationValue::Literal {
                text: (*arg).into(),
            }];
            assert!(held && app.arguments == args && app.background == Some(args));
            continue;
        }
        if app.id == PICTURE_SAVER_APPLICATION_ID {
            assert!(held && app.background.is_none());
            assert_eq!(
                app.arguments,
                vec![
                    ApplicationValue::Literal {
                        text: PICTURE_SAVER_ARGUMENT.into()
                    },
                    ApplicationValue::LaunchParameter {
                        name: PICTURE_NAME_PARAMETER.into(),
                        prefix: String::new(),
                        suffix: String::new()
                    },
                ]
            );
            continue;
        }
        assert_eq!(
            held,
            bus_launches.contains(&app.id.as_str()),
            "{:?}",
            app.id
        );
        if held {
            let sep = app
                .arguments
                .iter()
                .position(|a| matches!(a, ApplicationValue::Literal { text } if text == "--"))
                .unwrap();
            use crate::session_bus_contract as sbc;
            assert!(
                app.arguments[..sep].iter().all(|arg| {
                    matches!(
                        arg,
                        ApplicationValue::Literal { text }
                            if text.starts_with("--config-file=")
                                || text.starts_with(sbc::SANDBOX_CONFIGURATION_ARGUMENT_PREFIX)
                                || text.starts_with(sbc::SOCKET_DIRECTORY_ARGUMENT_PREFIX)
                                || text == DOCUMENT_SERVICES_ARGUMENT
                                || text == sbc::SESSION_SERVICES_ARGUMENT
                                || text.starts_with(sbc::COOPERATION_REGISTRY_ARGUMENT_PREFIX)
                                || text.starts_with(SUCCESSFUL_PROGRAM_EXIT_ARGUMENT_PREFIX)
                                || text == sbc::INSTALLED_PROGRAM_ARGUMENT
                    ) || matches!(
                        arg,
                        ApplicationValue::OptionalLaunchParameter { name, prefix, suffix }
                            if name == cooperation::DISABLED_PARAMETER && prefix.is_empty() && suffix.is_empty()
                    )
                }) && sep + 1 < app.arguments.len(),
                "{:?}",
                app.id
            );
            for opt in &planned[..planned.len() - 1] {
                assert!(app.arguments[..sep].contains(opt), "{:?}", app.id);
            }
        }
    }
    assert!(validate_application_registry(&manifest.applications).is_ok());
}

#[test]
fn topology_migration_rehomes_stranded_windows_and_stamps_cursor() {
    let mut removed = screen_state(pt(50.0, 50.0), &[rect(0, 0, 800, 600)]);
    removed.revision = 3;
    removed.windows = vec![test_window(44, rect(1920, 0, 900, 600)).with_app("terminal")];
    removed.focused_window = Some(44);
    let m = migrate_state(removed);
    assert_eq!((m.windows[0].id, m.focused_window), (44, Some(44)));
    assert_eq!(m.windows[0].rectangle, work_area(shell(m.outputs[0])));
    assert_eq!(m.appearance, desktop_appearance(&m));

    let area = work_area(shell(output()));
    let hang = rect(
        WINDOW_KEPT_ON_SCREEN - 300,
        WINDOW_KEPT_ON_SCREEN - 300,
        300,
        300,
    );
    let three = vec![
        output(),
        Rect { x: 800, ..output() },
        Rect {
            x: 1_600,
            ..output()
        },
    ];
    for (name, outputs, before, expected) in [
        ("reachable hanging", vec![output()], hang, hang),
        (
            "past reachability",
            vec![output()],
            Rect {
                x: hang.x - 1,
                ..hang
            },
            rect(area.x, area.y, 300, 300),
        ),
        (
            "oversized stranded",
            vec![output()],
            rect(4_000, 4_000, 2_000, 1_600),
            area,
        ),
        (
            "nearest of 3 screens",
            three,
            rect(2_500, 100, 300, 300),
            rect(2_100, 100, 300, 300),
        ),
    ] {
        let mut s = click_focus_state();
        s.outputs = outputs;
        rehome_displays(&mut s);
        let standing = window_rectangle(&s, 1);
        s.windows[1].rectangle = before;
        let settled = migrate_state(s);
        assert_eq!(
            (window_rectangle(&settled, 2), window_rectangle(&settled, 1)),
            (expected, standing),
            "{name}"
        );
    }

    let state = click_focus_state();
    let m = migrate_state(state.clone());
    assert_eq!(m.appearance, desktop_appearance(&m));
    assert!(m
        .appearance
        .cursor
        .iter()
        .any(|s| (s.dx..s.dx + s.width).contains(&0) && (s.dy..s.dy + s.height).contains(&0)));
    validate_migration(&state, &m).expect("cursor validates");
}

fn cursor_reach(cursor: PointerCursor, scale_percent: u32, growth: u32) -> (i32, i32, i32, i32) {
    let overshoot = device_pixel_scene_units(1, scale_percent);
    let size = cursor_size(growth);
    let (left, top, right, bottom) = CursorFigure::new(cursor_ink(cursor)).reach();
    let low = |pixels: f32| (pixels * size).floor() as i32 * SCENE_UNITS_PER_PIXEL - overshoot;
    let high = |pixels: f32| (pixels * size).ceil() as i32 * SCENE_UNITS_PER_PIXEL + overshoot;
    (low(left), low(top), high(right), high(bottom))
}
