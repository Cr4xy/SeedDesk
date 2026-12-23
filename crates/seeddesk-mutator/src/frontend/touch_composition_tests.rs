use super::*;
use seeddesk_ui::composition::{Preedit, Update};
use smithay_client_toolkit::seat::{keyboard::KeyboardData, Capability, SeatHandler};

fn form() -> (HeadlessMutator, (f64, f64)) {
    let mut h = HeadlessMutator::open();
    h.focus();
    h.mutator.select_settings();
    h.mutator.select_settings_page(crate::SettingsPage::General);
    h.settle_filesystem();
    h.mutator.settings.path_editor = seeddesk_ui::text_edit::Editor::with_text("abcdefgh".into());
    h.mutator.settings.path_editor.place_caret(0, false);
    h.mutator.settings.general_path_focused = true;
    h.mutator.sync_composition_context();
    let area = h.mutator.settings_layout_now().path_field;
    let at = (f64::from(area.x + 12), f64::from(area.y + 16));
    assert_eq!(
        h.mutator.click_target(at),
        Some(crate::ClickTarget::SettingsPathField)
    );
    h.settle();
    (h, at)
}
fn preedit(h: &mut HeadlessMutator) {
    h.compose(Update {
        preedit: Some(Preedit {
            text: "候補".into(),
            cursor_begin: 0,
            cursor_end: 6,
        }),
        ..Default::default()
    });
    assert!(h.mutator.composition.preedit.is_some());
}
fn touch(h: &mut HeadlessMutator, at: (f64, f64)) {
    h.mutator.touch_input(Touch::Down {
        id: 1,
        serial: 400,
        time: 100,
        position: at,
    });
}
fn native(h: &mut HeadlessMutator, at: (f64, f64), kind: PointerEventKind) {
    let event = PointerEvent {
        surface: h.mutator.window.wl_surface().clone(),
        position: at,
        kind,
    };
    h.mutator.native_pointer_input(None, &[event]);
}

#[test]
fn touch_same_caret_resets_composition_and_preserves_native_cursor_serial() {
    seeddesk_test_seal::seal_test!();
    let (mut h, at) = form();
    native(&mut h, at, PointerEventKind::Enter { serial: 80 });
    preedit(&mut h);
    let old = h.mutator.composition.context.as_ref().unwrap().target;
    let commits = h.composition_commits();
    touch(&mut h, at);
    assert_eq!(h.mutator.settings.path_editor.caret(), 0);
    assert!(h.mutator.composition.preedit.is_none());
    let current = h.mutator.composition.context.as_ref().unwrap().target;
    assert_eq!(old.identity, current.identity);
    assert_ne!(old.revision, current.revision);
    assert_eq!(h.mutator.pointer_enter_serial, Some(80));
    assert_eq!(h.mutator.last_input_serial, 400);
    h.settle();
    assert!(h.composition_commits() > commits);
    h.mutator.cancel_touch();
    assert_eq!(h.mutator.pointer_enter_serial, Some(80));
    assert_eq!(h.mutator.settings.path_editor.text(), "abcdefgh");
}

#[test]
fn touch_drains_completed_composition_before_moving_the_field_caret() {
    seeddesk_test_seal::seal_test!();
    let (mut h, at) = form();
    h.queue_composition(Update {
        commit: Some("界".into()),
        ..Default::default()
    });
    assert_eq!(h.mutator.composition.pending.len(), 1);
    assert_eq!(h.mutator.settings.path_editor.text(), "abcdefgh");
    touch(&mut h, at);
    assert!(h.mutator.composition.pending.is_empty());
    assert_eq!(h.mutator.settings.path_editor.text(), "界abcdefgh");
    assert_eq!(h.mutator.settings.path_editor.caret(), 0);
    h.mutator.cancel_touch();
    h.settle();
    assert_eq!(h.mutator.settings.path_editor.text(), "界abcdefgh");
}

#[test]
fn touch_rejects_queued_composition_after_a_caret_or_field_change() {
    seeddesk_test_seal::seal_test!();
    for other_field in [false, true] {
        let (mut h, at) = form();
        h.queue_composition(Update {
            commit: Some("stale".into()),
            ..Default::default()
        });
        assert_eq!(h.mutator.composition.pending.len(), 1);
        if other_field {
            h.mutator.settings.general_path_focused = false;
        } else {
            h.mutator.settings.path_editor.place_caret(2, false);
        }
        touch(&mut h, at);
        h.mutator.cancel_touch();
        h.settle();
        assert_eq!(h.mutator.settings.path_editor.text(), "abcdefgh");
        assert!(h.mutator.composition.pending.is_empty());
    }
}

#[test]
fn blocked_mouse_and_secondary_contact_preserve_composition_until_real_up() {
    seeddesk_test_seal::seal_test!();
    let (mut h, at) = form();
    native(&mut h, at, PointerEventKind::Enter { serial: 80 });
    touch(&mut h, at);
    preedit(&mut h);
    let target = h.mutator.composition.context.as_ref().unwrap().target;
    native(
        &mut h,
        at,
        PointerEventKind::Press {
            serial: 81,
            time: 101,
            button: BTN_LEFT,
        },
    );
    h.mutator.touch_input(Touch::Down {
        id: 2,
        serial: 401,
        time: 102,
        position: (at.0 + 30., at.1),
    });
    assert_eq!(
        h.mutator.composition.context.as_ref().unwrap().target,
        target
    );
    assert!(h.mutator.composition.preedit.is_some());
    h.mutator.cancel_touch();
    native(
        &mut h,
        at,
        PointerEventKind::Release {
            serial: 82,
            time: 103,
            button: BTN_LEFT,
        },
    );
    assert_eq!(
        h.mutator.composition.context.as_ref().unwrap().target,
        target
    );
    assert!(h.mutator.composition.preedit.is_some());
    assert_eq!(h.mutator.pointer_enter_serial, Some(80));
    assert_eq!(h.mutator.settings.path_editor.text(), "abcdefgh");
}

#[test]
fn keyboard_capability_and_seat_loss_withdraw_composition_and_cancel_contacts() {
    seeddesk_test_seal::seal_test!();
    for remove_seat in [false, true] {
        let (mut h, at) = form();
        native(&mut h, at, PointerEventKind::Enter { serial: 80 });
        touch(&mut h, at);
        preedit(&mut h);
        let seat = h
            .mutator
            .keyboard
            .as_ref()
            .unwrap()
            .data::<KeyboardData<Mutator, ()>>()
            .unwrap()
            .seat()
            .clone();
        let queue = h.mutator.queue_handle.clone();
        if remove_seat {
            SeatHandler::remove_seat(&mut *h.mutator, &h.connection, &queue, seat);
        } else {
            SeatHandler::remove_capability(
                &mut *h.mutator,
                &h.connection,
                &queue,
                seat,
                Capability::Keyboard,
            );
        }
        h.settle();
        assert!(!h.mutator.keyboard_focus);
        assert!(h.mutator.composition.context.is_none());
        assert!(h.mutator.composition.preedit.is_none());
        assert!(!h.mutator.touch.contacts.owns_pointer());
        assert!(h.mutator.buttons.armed().is_none());
        assert_eq!(h.mutator.pointer_enter_serial, Some(80));
        h.mutator.touch_input(Touch::Up {
            id: 1,
            serial: 402,
            time: 104,
        });
        assert_eq!(h.mutator.settings.path_editor.text(), "abcdefgh");
    }
}
