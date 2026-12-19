use super::*;

fn ready() -> DesktopState {
    let mut state = super::super::state::state();
    state.activity.serial = 10;
    state.windows[0].client_connection = 1;
    state.keyboard_delivery_state.epoch = 2;
    state.keyboard_delivery_state.requests = vec![KeyboardDeliveryRequest {
        id: 1,
        owner: KeyboardDeliveryOwner {
            instance: state.windows[0].application_instance,
            connection: 1,
        },
        window: state.windows[0].id,
        protocol: KeyboardDeliveryProtocol::ShortcutsInhibit,
        focused: true,
        available: true,
    }];
    state.focused_window = Some(state.windows[0].id);
    state.keyboard_delivery = Some(KeyboardDeliveryLease {
        request: 1,
        epoch: 2,
        keyboard_epoch: state.keyboard.epoch,
        authorization_serial: 10,
        authorization_epoch: state.keyboard_delivery_state.approval_epoch,
        release: KeyboardReleaseChord {
            code: 1,
            modifiers: ShortcutModifiers {
                ctrl: true,
                alt: true,
                ..Default::default()
            },
        },
    });
    state
}

#[test]
fn keyboard_delivery_approvals_revocations_and_release_chords() {
    let before = ready();
    validate_keyboard_delivery(&before).unwrap();
    for change in [
        (|s: &mut DesktopState| s.keyboard_delivery_state.requests[0].focused = false)
            as fn(&mut DesktopState),
        |s| s.keyboard_delivery_state.requests[0].available = false,
        |s| s.keyboard_delivery_state.requests[0].owner.connection = 2,
        |s| s.keyboard_delivery.as_mut().unwrap().epoch += 1,
        |s| s.keyboard_delivery.as_mut().unwrap().keyboard_epoch += 1,
        |s| s.keyboard_delivery.as_mut().unwrap().authorization_serial = 11,
        |s| s.power.lock_required = true,
    ] {
        let mut bad = before.clone();
        change(&mut bad);
        assert!(validate_keyboard_delivery(&bad).is_err());
    }

    let mut state = ready();
    state.keyboard_delivery_state.last_release = Some(KeyboardDeliveryRelease {
        owner: state.keyboard_delivery_state.requests[0].owner,
        activity_serial: 10,
    });
    state.keyboard_delivery_state.approval_epoch += 1;
    assert!(validate_keyboard_delivery(&state).is_err());
    state.keyboard_delivery_state.requests[0].id = 2;
    state.keyboard_delivery.as_mut().unwrap().request = 2;
    assert!(validate_keyboard_delivery(&state).is_err());
    state.activity.serial = 11;
    state
        .keyboard_delivery
        .as_mut()
        .unwrap()
        .authorization_serial = 11;
    state
        .keyboard_delivery
        .as_mut()
        .unwrap()
        .authorization_epoch = state.keyboard_delivery_state.approval_epoch;
    validate_keyboard_delivery(&state).unwrap();
    state.keyboard_delivery_state.approval_epoch += 1;
    state.keyboard_delivery_state.last_release = Some(KeyboardDeliveryRelease {
        owner: KeyboardDeliveryOwner {
            instance: None,
            connection: 99,
        },
        activity_serial: 11,
    });
    assert!(validate_keyboard_delivery(&state).is_err());

    for code in [17, 18, 59, 68, 87, 88] {
        let modifiers = if code == 17 {
            ShortcutModifiers {
                logo: true,
                ..Default::default()
            }
        } else {
            ShortcutModifiers {
                ctrl: true,
                alt: true,
                shift: code == 18,
                ..Default::default()
            }
        };
        assert!(KeyboardReleaseChord { code, modifiers }.validate().is_err());
    }
    assert!(KeyboardReleaseChord {
        code: 1,
        modifiers: ShortcutModifiers::default()
    }
    .validate()
    .is_err());
}
