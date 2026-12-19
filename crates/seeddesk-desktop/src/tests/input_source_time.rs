/// Actual generation requests with independent source and delivery clocks.
fn source_button(
    state: DesktopState,
    position: Point,
    sequence: u64,
    time: InputTime,
    pressed: bool,
    target_window: Option<u64>,
) -> (DesktopState, DesktopAction) {
    let response = handle_request(
        BrokerRequest::Event {
            state,
            event: DesktopEvent::PointerButton {
                origin: seeddesk_core::desktop_protocol::PointerButtonOrigin::Native,
                position,
                button: PRIMARY_POINTER_BUTTON,
                state: if pressed {
                    DesktopPointerButtonState::Pressed
                } else {
                    DesktopPointerButtonState::Released
                },
                source_time: time,
                press_sequence: sequence,
                target_window,
            },
        },
        &DesktopPolicy::default(),
    );
    let (state, action) = expect_updated(response);
    (state, action)
}

fn source_time_cases() -> [(InputTime, Duration, bool); 5] {
    [
        (
            InputTime {
                epoch: 1,
                micros: 1_160_000,
            },
            Duration::ZERO,
            true,
        ),
        (
            InputTime {
                epoch: 1,
                micros: 1_160_000,
            },
            Duration::from_secs(2),
            true,
        ),
        (
            InputTime {
                epoch: 1,
                micros: 1_700_000,
            },
            Duration::ZERO,
            false,
        ),
        (
            InputTime {
                epoch: 2,
                micros: 1_160_000,
            },
            Duration::ZERO,
            false,
        ),
        (
            InputTime {
                epoch: 1,
                micros: 900_000,
            },
            Duration::ZERO,
            false,
        ),
    ]
}

#[test]
fn desktop_folder_pairs_use_source_time_despite_delivery_delay_or_compression() {
    let catalog = desktop_file_explorer_catalog();
    for (second, delivery_delay, opens) in source_time_cases() {
        let _home = desktop_session(&[(b"album", true)]);
        let (entries, _) = desktop_listing();
        let position = tile_center(&entries, 0);
        let mut state = bare_desktop_state();
        state.repository_catalog_id.clone_from(&catalog.identity);
        let delivered = seeddesk_core::clock::behaviour();
        fix_pointer_clock(delivered);
        let first = InputTime {
            epoch: 1,
            micros: 1_000_000,
        };
        let (state, action) = source_button(state, position, 1, first, true, None);
        assert_eq!(action, DesktopAction::None);
        let (state, _) = source_button(state, position, 1, first, false, None);
        fix_pointer_clock(delivered + delivery_delay);
        let (_, action) = source_button(state, position, 2, second, true, None);
        assert_eq!(
            matches!(action, DesktopAction::LaunchApplication { .. }),
            opens,
            "source={second:?}, delivery delay={delivery_delay:?}"
        );
        forget_pointer_motion();
    }
}

#[test]
fn server_title_bar_pairs_use_source_time_despite_delivery_delay_or_compression() {
    for (second, delivery_delay, pairs) in source_time_cases() {
        let state = framed_state();
        let (x, y) = strip_point(framed_bar(&state));
        let position = Point { x, y };
        let delivered = seeddesk_core::clock::behaviour();
        fix_pointer_clock(delivered);
        let first = InputTime {
            epoch: 1,
            micros: 1_000_000,
        };
        let (state, _) = source_button(state, position, 1, first, true, Some(1));
        let (state, _) = source_button(state, position, 1, first, false, Some(1));
        fix_pointer_clock(delivered + delivery_delay);
        let (state, _) = source_button(state, position, 2, second, true, Some(1));
        assert_eq!(
            presentation(&state, 1).maximized,
            pairs,
            "source={second:?}, delivery delay={delivery_delay:?}"
        );
        forget_pointer_motion();
    }
}

fn source_move_request(state: DesktopState, origin: Option<MovePressOrigin>) -> DesktopState {
    drag_event(
        state,
        DesktopEvent::WindowMoveRequested {
            drag_id: None,
            window: 1,
            button: PRIMARY_POINTER_BUTTON,
            grab_offset: None,
            move_origin: origin,
        },
    )
}

#[test]
fn native_and_inferred_x11_client_pairs_use_source_time_and_spend_each_press_once() {
    for inferred in [false, true] {
        for (second, delivery_delay, pairs) in source_time_cases() {
            let state = client_framed_state("Steam");
            let position = state.pointer;
            let first = InputTime {
                epoch: 1,
                micros: 1_000_000,
            };
            let origin = |sequence, time| {
                let press = seeddesk_core::desktop_protocol::PointerPress {
                    sequence,
                    time,
                    button: PRIMARY_POINTER_BUTTON,
                    position,
                };
                // X11 still has the existing pair feature. Its current-held
                // evidence does not assert which press caused the request.
                if inferred {
                    MovePressOrigin::CurrentHeld(press)
                } else {
                    MovePressOrigin::ImplicitGrab(press)
                }
            };
            let delivered = seeddesk_core::clock::behaviour();
            fix_pointer_clock(delivered);
            let (state, _) = source_button(state, position, 1, first, true, Some(1));
            let state = source_move_request(state, Some(origin(1, first)));
            let state = source_move_request(state, Some(origin(1, first)));
            assert!(
                !presentation(&state, 1).maximized,
                "one press requesting twice is not a pair"
            );
            let (state, _) = source_button(state, position, 1, first, false, Some(1));
            fix_pointer_clock(delivered + delivery_delay);
            let (state, _) = source_button(state, position, 2, second, true, Some(1));
            let state = source_move_request(state, Some(origin(2, second)));
            assert_eq!(
                presentation(&state, 1).maximized,
                pairs,
                "inferred={inferred}, source={second:?}, delivery delay={delivery_delay:?}"
            );
            let state = source_move_request(state, Some(origin(2, second)));
            assert_eq!(
                presentation(&state, 1).maximized,
                pairs,
                "repeating the request cannot undo the pair"
            );
            forget_pointer_motion();
        }
    }
}

#[test]
fn client_movement_without_press_evidence_cannot_manufacture_a_pair() {
    let state = client_framed_state("Steam");
    let state = source_move_request(state, None);
    let state = source_move_request(state, None);
    assert!(!presentation(&state, 1).maximized);
    assert!(
        drag_state(&state).is_some(),
        "ordinary movement remains available"
    );
}
