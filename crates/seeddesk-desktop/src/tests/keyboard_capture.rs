mod keyboard_capture_policy_tests {
    use super::*;
    use seeddesk_core::desktop_protocol::{
        KeyboardDeliveryOwner, KeyboardDeliveryProtocol, KeyboardDeliveryRelease,
        KeyboardDeliveryRequest, KeyboardDeliveryState,
    };

    fn ready() -> DesktopState {
        let mut state = click_focus_state();
        state.activity.serial = 10;
        state.keyboard.policy = Some(KeyboardPolicy {
            rules: "evdev".into(),
            model: "pc105".into(),
            layout: "us".into(),
            variant: String::new(),
            options: String::new(),
            ..desktop_policy().keyboard
        });
        state.windows[0].client_connection = 1;
        let id = state.windows[0].id;
        state.focused_window = Some(id);
        state.keyboard_delivery_state = KeyboardDeliveryState {
            epoch: 1,
            requests: vec![KeyboardDeliveryRequest {
                id: 7,
                owner: KeyboardDeliveryOwner {
                    instance: state.windows[0].application_instance,
                    connection: 1,
                },
                window: id,
                protocol: KeyboardDeliveryProtocol::ShortcutsInhibit,
                focused: true,
                available: true,
            }],
            ..Default::default()
        };
        settle_keyboard_capture(&mut state);
        state
    }
    fn toggle(state: &mut DesktopState, local: bool) -> (DesktopAction, bool) {
        let chord = capture_release_chord();
        keyboard_capture_key(
            state,
            key_press(chord.code)
                .mods(chord.modifiers)
                .with_physical_modifiers(chord.modifiers),
            local,
            false,
        )
        .unwrap_or((DesktopAction::None, false))
    }
    fn untoggle(state: &mut DesktopState) {
        keyboard_capture_key(
            state,
            key_press(1).released().with_physical_modifiers(MOD_NONE),
            true,
            false,
        );
    }

    #[test]
    fn capture_requires_local_approval_and_shows_applied_state() {
        let mut state = ready();
        assert!(keyboard_capture_needs_consent(&state));
        assert!(state.keyboard_delivery.is_none());
        let plate = capture_indicator(&state).unwrap().rectangle;
        retained_scene_tests::assert_protected_plate(&mut state, plate, false);
        assert!(
            ring_stops(&state).iter().any(|node| {
                node.sources.contains(&KEYBOARD_CAPTURE_DRAW.source())
                    && node.label == ui_static("Enable")
                    && node.interaction.enabled
            }),
            "the ordinary keyboard ring can reach capture approval"
        );
        assert!(!toggle(&mut state, false).1);
        assert!(state.keyboard_delivery.is_none());
        let chord = capture_release_chord();
        for physical in [None, Some(MOD_NONE)] {
            let answer = keyboard_capture_key(
                &mut state,
                KeyPress {
                    press_serial: 0,
                    keysym: 0,
                    other_modifiers: false,
                    remote: false,
                    physical_modifiers: physical,
                    modifiers: chord.modifiers,
                    evdev_code: chord.code,
                    state: ShortcutKeyState::Pressed,
                    broker_owned: false,
                    text: None,
                },
                true,
                false,
            );
            assert!(
                answer.is_none(),
                "logical modifiers do not establish a physical consent chord"
            );
            assert!(state.keyboard_delivery.is_none());
        }
        assert!(toggle(&mut state, true).1);
        assert_eq!(state.keyboard_delivery.unwrap().request, 7);
        assert_eq!(capture_indicator(&state).unwrap().action, "Release");
        assert!(capture_indicator(&state).unwrap().label.contains("waiting"));
        state.keyboard_delivery_state.active = Some(7);
        assert_eq!(capture_indicator(&state).unwrap().action, "Release");
        let mut sibling_window = state.windows[0].clone();
        sibling_window.id += 1;
        let sibling_id = sibling_window.id;
        state.windows.push(sibling_window);
        state.focused_window = Some(sibling_id);
        state.keyboard_delivery_state.requests[0].focused = false;
        let mut sibling_request = state.keyboard_delivery_state.requests[0].clone();
        sibling_request.id = 8;
        sibling_request.window = sibling_id;
        sibling_request.focused = true;
        state.keyboard_delivery_state.requests.push(sibling_request);
        state.keyboard_delivery_state.active = None;
        settle_keyboard_capture(&mut state);
        assert!(state.keyboard_delivery.is_none());
        assert!(
            keyboard_capture_needs_consent(&state),
            "another window of the same application needs separate approval"
        );

        for approved in [false, true] {
            let mut scrolling = ready();
            if approved {
                assert!(toggle(&mut scrolling, true).1);
                scrolling.keyboard_delivery_state.active = Some(7);
            }
            scrolling.windows[0].rectangle = scrolling.outputs[0];
            let row = capture_indicator(&scrolling).unwrap();
            scrolling.pointer = pt(
                f64::from(row.rectangle.x + row.rectangle.width / 2),
                f64::from(row.rectangle.y + row.rectangle.height / 2),
            );
            let window = scrolling.windows[0].id;
            assert!(scrolling.windows[0].rectangle.contains(scrolling.pointer));
            assert_eq!(
                InteractionRoute::of(&scrolling).pointer(),
                InteractionOwner::Shell
            );
            assert!(capture_indicator_claims(&scrolling, scrolling.pointer));
            assert!(
                !begin_autoscroll(&mut scrolling, Some(window), AUTOSCROLL_BUTTON),
                "a capture control cannot start scrolling the window beneath it"
            );
            assert!(autoscroll_state(&scrolling).is_none());
        }

        // A nonmodal print panel may own the pointer while the ordinary
        // keyboard still belongs to Shell. Its later paint wins this overlap.
        let mut state = ready();
        state.outputs[0].height = 240;
        let mut request = super::printing_request();
        request.modal = false;
        assert_eq!(
            super::printing_begin(&mut state, request),
            DesktopAction::None
        );
        update_generation_state(&mut state, |g| {
            g.portal_print.as_mut().unwrap().keyboard_active = false;
        });
        let capture = capture_indicator(&state).unwrap();
        let print = generation_state(&state).portal_print.clone().unwrap();
        let (_, panel) = print_panel(&state, &print).unwrap();
        let left = capture.button.x.max(panel.x);
        let top = capture.button.y.max(panel.y);
        let right = capture.button.right().min(panel.right());
        let bottom = capture.button.bottom().min(panel.bottom());
        assert!(
            left < right && top < bottom,
            "the actual painted controls overlap"
        );
        state.pointer = pt(f64::from(left + right) / 2.0, f64::from(top + bottom) / 2.0);
        refresh_scene(&mut state);
        assert!(capture.button.contains(state.pointer) && panel.contains(state.pointer));
        assert_eq!(
            InteractionRoute::of(&state).keyboard(),
            InteractionOwner::Shell
        );
        assert_eq!(
            InteractionRoute::of(&state).pointer(),
            InteractionOwner::Print
        );
        let inspection = shell_widget_inspection(&state).unwrap();
        assert!(inspection
            .nodes
            .iter()
            .any(|node| node.sources.contains(&PRINT_DRAW.source())));
        assert!(inspection
            .nodes
            .iter()
            .all(|node| !node.sources.contains(&KEYBOARD_CAPTURE_DRAW.source())));
        assert!(
            state.keyboard_delivery.is_none(),
            "inspection grants no capture"
        );
    }

    #[test]
    fn a_repeated_enable_press_cannot_toggle_the_lease_off() {
        let mut state = ready();
        toggle(&mut state, true);
        state.keyboard_delivery_state.active = Some(7);
        assert_eq!(toggle(&mut state, true).0, DesktopAction::None);
        assert!(state.keyboard_delivery.is_some());
        untoggle(&mut state);
        assert!(matches!(
            toggle(&mut state, true).0,
            DesktopAction::RevokeKeyboardDelivery { request: 7 }
        ));
        assert!(state.keyboard_delivery.is_none());
    }

    #[test]
    fn released_capture_stays_off_across_refocus_and_recreated_requests() {
        let mut state = ready();
        toggle(&mut state, true);
        let owner = state.keyboard_delivery_state.requests[0].owner;
        state.keyboard_delivery_state.last_release = Some(KeyboardDeliveryRelease {
            owner,
            activity_serial: 10,
        });
        state.keyboard_delivery_state.epoch = 2;
        state.keyboard_delivery_state.approval_epoch += 1;
        state.keyboard_delivery_state.requests[0].focused = false;
        settle_keyboard_capture(&mut state);
        assert!(state.keyboard_delivery.is_none());
        state.keyboard_delivery_state.requests[0].focused = true;
        state.keyboard_delivery_state.requests[0].id = 8;
        settle_keyboard_capture(&mut state);
        assert!(state.keyboard_delivery.is_none());
        assert!(capture_indicator(&state).unwrap().label.contains("is off"));
        state.activity.serial = 11;
        untoggle(&mut state);
        toggle(&mut state, true);
        assert_eq!(state.keyboard_delivery.unwrap().request, 8);
    }

    #[test]
    fn focus_and_keyboard_epochs_suspend_or_retire_capture() {
        let mut state = ready();
        toggle(&mut state, true);
        state.keyboard_delivery_state.requests[0].focused = false;
        settle_keyboard_capture(&mut state);
        assert!(state.keyboard_delivery.is_none());
        state.keyboard_delivery_state.requests[0].focused = true;
        settle_keyboard_capture(&mut state);
        assert!(state.keyboard_delivery.is_some());
        state.keyboard_delivery_state.requests[0].id = 8;
        settle_keyboard_capture(&mut state);
        assert!(
            state.keyboard_delivery.is_none(),
            "replacement requests need fresh approval"
        );
        untoggle(&mut state);
        toggle(&mut state, true);
        assert!(state.keyboard_delivery.is_some());
        state.windows[0].mapped = false;
        state.keyboard_delivery_state.requests[0].available = false;
        settle_keyboard_capture(&mut state);
        state.windows[0].mapped = true;
        state.keyboard_delivery_state.requests[0].available = true;
        settle_keyboard_capture(&mut state);
        assert!(
            state.keyboard_delivery.is_none(),
            "unmapping retires approval"
        );
        untoggle(&mut state);
        toggle(&mut state, true);
        assert!(state.keyboard_delivery.is_some());
        state.keyboard.epoch += 1;
        settle_keyboard_capture(&mut state);
        assert!(state.keyboard_delivery.is_none());
        assert!(keyboard_capture_needs_consent(&state));
    }

    #[test]
    fn an_unfinished_enable_click_does_not_survive_a_revocation_epoch() {
        let mut state = ready();
        let row = capture_indicator(&state).unwrap();
        state.pointer = stable_target_point(row.button);
        assert_eq!(
            keyboard_capture_pointer(
                &mut state,
                PRIMARY_POINTER_BUTTON,
                DesktopPointerButtonState::Pressed,
                true
            ),
            Some(DesktopAction::None)
        );
        state.keyboard_delivery_state.epoch += 1;
        state.keyboard_delivery_state.approval_epoch += 1;
        settle_keyboard_capture(&mut state);
        state.activity.serial += 1;
        keyboard_capture_pointer(
            &mut state,
            PRIMARY_POINTER_BUTTON,
            DesktopPointerButtonState::Released,
            true,
        );
        assert!(state.keyboard_delivery.is_none());
        assert!(keyboard_capture_needs_consent(&state));
    }

    #[test]
    fn capture_suppresses_switching_but_preserves_host_required_actions() {
        let mut state = ready();
        for (id, trigger) in [("close", "CTRL+k"), ("lock", "CTRL+u")] {
            handle_desktop_shortcut_management(&mut state, 41, "change", id, 0);
            choose_desktop_trigger(&mut state, trigger.into(), false);
            finish_desktop_shortcut_prompt(&mut state, true);
        }
        let switcher = shortcut_declarations()
            .iter()
            .find(|d| d.action == FixedShortcut::Switcher)
            .unwrap();
        assert!(!switcher.editable);
        assert_eq!(switcher.capture, CaptureDisposition::Ordinary);
        assert_eq!(
            shortcut_capture_disposition(FixedShortcut::Lock),
            CaptureDisposition::HostRequired
        );
        let release = capture_release_chord();
        assert_eq!(
            fixed_shortcut(release.modifiers, release.code),
            Some(FixedShortcut::CaptureToggle)
        );
        toggle(&mut state, true);
        state.keyboard_delivery_state.active = Some(7);
        let key = key_press(TAB_EVDEV_CODE)
            .mods(MOD_ALT)
            .with_physical_modifiers(MOD_ALT);
        assert_eq!(
            keyboard_capture_key(&mut state, key, true, false),
            Some((DesktopAction::None, false))
        );
        assert_eq!(keyboard_capture_key(&mut state, key, true, true), None);
        let rebound = key_press(37)
            .mods(MOD_CTRL)
            .with_physical_modifiers(MOD_CTRL);
        assert_eq!(
            effective_fixed_shortcut(&state, rebound),
            Some(FixedShortcut::Close)
        );
        assert_eq!(
            handle_key(&mut state, rebound, None),
            (DesktopAction::None, false)
        );
        let lock = KeyPress {
            evdev_code: 22,
            ..rebound
        };
        assert_eq!(
            effective_fixed_shortcut(&state, lock),
            Some(FixedShortcut::Lock)
        );
        assert!(handle_key(&mut state, lock, None).1);
        assert!(generation_state(&state).locked());
        settle_keyboard_capture(&mut state);
        assert!(state.keyboard_delivery.is_none());
        assert!(capture_indicator(&state).is_none());
    }
    #[test]
    fn capture_consent_is_local_only_for_remote_keys_and_pointer_events() {
        let mut state = ready();
        assert!(input_access(&state).local_only);
        assert_eq!(
            InteractionRoute::of(&state).keyboard(),
            InteractionOwner::Shell
        );
        let chord = capture_release_chord();
        let remote = key_press(chord.code).mods(chord.modifiers).remote();
        assert_eq!(
            handle_key(&mut state, remote, None),
            (DesktopAction::None, true)
        );
        assert!(state.keyboard_delivery.is_none());
        let button = capture_indicator(&state).unwrap().button;
        state.pointer = pt(
            f64::from(button.x + button.width / 2),
            f64::from(button.y + button.height / 2),
        );
        for direction in [
            DesktopPointerButtonState::Pressed,
            DesktopPointerButtonState::Released,
        ] {
            let position = state.pointer;
            state = event(
                state,
                DesktopEvent::RemoteInput {
                    input: 77,
                    payload: Box::new(DesktopEvent::PointerButton {
                        origin: PointerButtonOrigin::Synthesized,
                        position,
                        button: 272,
                        state: direction,
                        source_time: test_input_time(),
                        press_sequence: test_pointer_sequence(direction),
                        target_window: None,
                    }),
                },
            )
            .0;
        }
        assert!(state.keyboard_delivery.is_none());
        assert!(input_access(&state).local_only);
        assert!(toggle(&mut state, true).1);
        assert!(!input_access(&state).local_only);
        untoggle(&mut state);
        toggle(&mut state, true);
        assert!(input_access(&state).local_only);
    }
}
