fn recovery_navigation_state() -> DesktopState {
    let mut state = click_focus_state();
    state.windows.truncate(1);
    state.windows[0].client_connection = 40;
    state.windows[0].title = "Unsaved example".to_owned();
    state.windows[0].rectangle = rect(80, 80, 600, 400);
    state.focused_window = Some(state.windows[0].id);
    let window = state.windows[0].id;
    let action = track_window_closes(
        &mut state,
        DesktopAction::RequestWindow {
            window,
            request: WindowRequest::Close,
        },
    );
    assert!(flattened(action).iter().any(|action| matches!(
        action,
        DesktopAction::RequestWindow {
            request: WindowRequest::Probe { .. },
            ..
        }
    )));
    let token = generation_state(&state).window_recovery.windows[0].token;
    note_window_probe(
        &mut state,
        window,
        40,
        token,
        seeddesk_core::desktop_protocol::WindowProbeOutcome::Sent {
            force_quit_available: true,
        },
    );
    state
}

#[test]
fn recovery_controls_are_named_and_wait_uses_the_exact_window_episode() {
    seeddesk_test_seal::seal_test!();
    let directory = tempfile::tempdir().unwrap();
    let clock = seeddesk_core::clock::harness::HarnessClock::install(directory.path());
    let mut state = recovery_navigation_state();
    refresh_scene(&mut state);
    assert!(
        window_recovery_cards(&state).is_empty(),
        "an ordinary close has no immediate popup"
    );
    clock.advance(Duration::from_micros(WINDOW_PROBE_WAIT_MICROS));
    refresh_scene(&mut state);
    assert_eq!(
        state.focused_window,
        Some(state.windows[0].id),
        "the recovery card takes no application focus"
    );
    assert!(!window_recovery_cards(&state)[0].settled);
    clock.advance(Duration::from_millis(500));
    refresh_scene(&mut state);
    let inventory = shell_ui_inventory(&state);
    validate_widget_inventory_payload(&inventory).unwrap();
    assert!(inventory.nodes_complete);
    for label in ["Wait", "Force quit", "Dismiss"] {
        assert!(
            inventory.nodes.iter().any(|node| node.label == label
                && node.sources.first() == Some(&WINDOW_RECOVERY_DRAW.source())
                && node.interaction.supports_press),
            "the actual point provider exposes {label}"
        );
    }
    let window = state.windows[0].id;
    let token = generation_state(&state).window_recovery.windows[0].token;
    let state = ring_key(state, super_b(), FOCUS_BAR_EVDEV_CODE).0;
    let state = ring_release(state, FOCUS_BAR_EVDEV_CODE).0;
    let state = walk_to(state, |node| {
        node.label == "Wait" && node.sources.first() == Some(&WINDOW_RECOVERY_DRAW.source())
    });
    let (state, action, consumed) = ring_key(state, MOD_NONE, RETURN_EVDEV_CODE);
    assert!(consumed);
    assert!(flattened(action).iter().any(|action| matches!(action,
        DesktopAction::RequestWindow { window: target, request: WindowRequest::Probe { token: asked } }
        if *target == window && *asked == token
    )));
    let recovery = &generation_state(&state).window_recovery.windows[0];
    assert_eq!(
        (recovery.window, recovery.client_connection, recovery.token),
        (window, 40, token)
    );
    assert!(matches!(
        recovery.phase,
        WindowRecoveryPhase::Checking { .. }
    ));
}

#[test]
fn hidden_recovery_cards_offer_no_ring_or_reader_action() {
    seeddesk_test_seal::seal_test!();
    let directory = tempfile::tempdir().unwrap();
    let clock = seeddesk_core::clock::harness::HarnessClock::install(directory.path());
    let mut original = recovery_navigation_state();
    clock.advance(Duration::from_micros(WINDOW_PROBE_WAIT_MICROS));
    refresh_scene(&mut original);
    clock.advance(Duration::from_millis(500));
    refresh_scene(&mut original);
    assert!(ring_stops(&original)
        .iter()
        .any(|node| node.sources.first() == Some(&WINDOW_RECOVERY_DRAW.source())));
    for hidden in 0..4 {
        let mut state = original.clone();
        let window = state.windows[0].id;
        match hidden {
            0 => update_generation_state(&mut state, |g| {
                g.desktops.windows.get_mut(&window).unwrap().minimized = true;
            }),
            1 => update_generation_state(&mut state, |g| {
                g.desktops.windows.get_mut(&window).unwrap().desktop = (g.desktops.active + 1) % 4;
            }),
            2 => update_generation_state(&mut state, |g| {
                g.lock = Some(Lock::default());
            }),
            _ => state.windows[0].client_connection += 1,
        }
        refresh_scene(&mut state);
        assert!(window_recovery_cards(&state).is_empty());
        assert!(ring_stops(&state)
            .iter()
            .all(|node| !node.sources.contains(&WINDOW_RECOVERY_DRAW.source())));
        assert!(
            heard(&state)
                .iter()
                .all(|node| node.name != "Wait" && node.name != "Force quit"),
            "hidden recovery controls are absent from the reader's actual graph"
        );
    }
}
