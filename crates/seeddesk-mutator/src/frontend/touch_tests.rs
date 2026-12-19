use super::*;
use crate::frontend::headless::HeadlessMutator;
use smithay_client_toolkit::seat::pointer::BTN_LEFT;
#[path = "touch_composition_tests.rs"]
mod composition;

fn point(h: &HeadlessMutator) -> (f64, f64) {
    let area = h
        .mutator
        .settings_layout_now()
        .general_row(crate::SettingId::BuildPreviewsOnDemand)
        .row;
    (f64::from(area.x + 2), f64::from(area.y + 2))
}
#[test]
fn touch_cancel_and_focus_loss_cannot_activate_a_mutator_button() {
    seeddesk_test_seal::seal_test!();
    let mut h = HeadlessMutator::open();
    h.focus();
    h.mutator.select_settings();
    h.settle_filesystem();
    let at = point(&h);
    let before = h.mutator.settings.build_previews_on_demand;
    h.mutator.touch_input(Touch::Down {
        id: 1,
        serial: 400,
        time: 100,
        position: at,
    });
    assert!(h.mutator.buttons.armed().is_some());
    h.mutator.touch_input(Touch::Cancel);
    h.mutator.touch_input(Touch::Up {
        id: 1,
        serial: 401,
        time: 101,
    });
    assert_eq!(h.mutator.settings.build_previews_on_demand, before);
    assert!(h.mutator.buttons.armed().is_none());
    h.mutator.touch_input(Touch::Down {
        id: 2,
        serial: 402,
        time: 110,
        position: at,
    });
    h.blur();
    h.mutator.touch_input(Touch::Up {
        id: 2,
        serial: 403,
        time: 111,
    });
    assert_eq!(h.mutator.settings.build_previews_on_demand, before);
    assert!(!h.mutator.touch.contacts.owns_pointer());
}
#[test]
fn touch_tap_and_drag_use_one_primary_contact_and_the_original_control() {
    seeddesk_test_seal::seal_test!();
    let mut h = HeadlessMutator::open();
    h.focus();
    h.mutator.select_settings();
    h.settle_filesystem();
    let at = point(&h);
    let before = h.mutator.settings.build_previews_on_demand;
    h.mutator.touch_input(Touch::Down {
        id: 1,
        serial: 400,
        time: 100,
        position: at,
    });
    h.mutator.touch_input(Touch::Down {
        id: 2,
        serial: 401,
        time: 100,
        position: at,
    });
    h.mutator.touch_input(Touch::Up {
        id: 2,
        serial: 402,
        time: 101,
    });
    assert_eq!(h.mutator.settings.build_previews_on_demand, before);
    h.mutator.touch_input(Touch::Up {
        id: 1,
        serial: 403,
        time: 102,
    });
    h.settle_filesystem();
    assert_ne!(h.mutator.settings.build_previews_on_demand, before);
    let after = h.mutator.settings.build_previews_on_demand;
    h.mutator.touch_input(Touch::Down {
        id: 3,
        serial: 404,
        time: 110,
        position: at,
    });
    h.mutator.touch_input(Touch::Motion {
        id: 3,
        time: 111,
        position: (at.0, at.1 + 70.),
    });
    h.mutator.touch_input(Touch::Up {
        id: 3,
        serial: 405,
        time: 112,
    });
    assert_eq!(
        h.mutator.settings.build_previews_on_demand, after,
        "lifting over another control cannot transfer the tap"
    );
}

#[test]
fn touch_cancel_does_not_promote_a_blocked_native_mouse_press() {
    seeddesk_test_seal::seal_test!();
    let mut h = HeadlessMutator::open();
    h.focus();
    h.mutator.select_settings();
    h.settle_filesystem();
    let at = point(&h);
    let before = h.mutator.settings.build_previews_on_demand;
    let native = |h: &mut HeadlessMutator, kind| {
        let event = PointerEvent {
            surface: h.mutator.window.wl_surface().clone(),
            position: at,
            kind,
        };
        h.mutator.native_pointer_input(None, &[event]);
    };
    native(&mut h, PointerEventKind::Enter { serial: 80 });
    h.mutator.touch_input(Touch::Down {
        id: 1,
        serial: 400,
        time: 100,
        position: at,
    });
    native(
        &mut h,
        PointerEventKind::Press {
            button: BTN_LEFT,
            serial: 81,
            time: 101,
        },
    );
    h.mutator.touch_input(Touch::Cancel);
    h.mutator.touch_input(Touch::Down {
        id: 2,
        serial: 401,
        time: 102,
        position: at,
    });
    assert!(h.mutator.buttons.armed().is_none());
    native(
        &mut h,
        PointerEventKind::Release {
            button: BTN_LEFT,
            serial: 82,
            time: 103,
        },
    );
    h.mutator.touch_input(Touch::Up {
        id: 2,
        serial: 402,
        time: 104,
    });
    assert_eq!(h.mutator.settings.build_previews_on_demand, before);
    assert_eq!(h.mutator.pointer_enter_serial, Some(80));
    native(
        &mut h,
        PointerEventKind::Press {
            button: BTN_LEFT,
            serial: 83,
            time: 105,
        },
    );
    native(
        &mut h,
        PointerEventKind::Release {
            button: BTN_LEFT,
            serial: 84,
            time: 106,
        },
    );
    h.settle_filesystem();
    assert_ne!(h.mutator.settings.build_previews_on_demand, before);
}
