//! Prepared drag ownership across the shell's real refusal and closing paths.

use super::super::Window;
use super::*;
use crate::test_harness::{open_app, TestApp};
use seeddesk_app_ui::clipboard::{ContentRetirement, MAX_FILE_LIST_BYTES};

fn prepared() -> (Drag, *const u8) {
    let bytes = vec![b'x'; 3 * MAX_FILE_LIST_BYTES + 1];
    let at = bytes.as_ptr();
    let content = PreparedContent::prepare(vec![
        ("text/uri-list", bytes),
        ("text/plain", vec![b'x'; 3 * MAX_FILE_LIST_BYTES + 1]),
    ])
    .unwrap();
    (
        Drag::prepared(content, DndAction::Copy | DndAction::Move).icon(80, 40),
        at,
    )
}

fn available_slots() -> usize {
    let mut held = Vec::new();
    while let Some(slot) = ContentRetirement::acquire() {
        held.push(slot);
    }
    held.len()
}

#[test]
fn prepared_drag_moves_shared_storage_and_retires_only_after_its_last_clone() {
    let (drag, at) = prepared();
    assert_eq!(available_slots(), 7);
    assert_eq!(
        drag.payloads
            .iter()
            .map(|(format, _)| format.as_str())
            .collect::<Vec<_>>(),
        ["text/uri-list", "text/plain"]
    );
    assert_eq!(drag.actions, DndAction::Copy | DndAction::Move);
    assert_eq!(drag.icon, Some((80, 40)));
    assert!(drag.payloads.iter().all(|(_, bytes)| bytes.as_ptr() == at));
    let alias = drag.clone();
    drop(drag);
    crate::owned_work::finish_retirements_for_test();
    assert_eq!(available_slots(), 7);
    assert_eq!(alias.payload("text/uri-list").unwrap().as_ptr(), at);
    drop(alias);
    crate::owned_work::finish_retirements_for_test();
    assert_eq!(available_slots(), 8);
}

#[test]
fn prepared_drag_start_refusal_cancellation_and_window_close_release_custody() {
    let mut test = open_app(
        "prepared-drag-probe",
        Window::new("Prepared drag", 64, 48),
        TestApp::new(Vec::new()).on_drag_ended(|ends, _, end| ends.push(end)),
    );
    let window = test.window();
    let (drag, _) = prepared();
    assert!(
        !test.with(|_, desk| desk.start_drag(window, drag)),
        "no held press"
    );
    crate::owned_work::finish_retirements_for_test();
    assert_eq!(available_slots(), 8);

    // Exercise the native Wayland start's unavailable-seat/surface path,
    // rather than treating the bench's accepted start as a protocol start.
    test.shell.desk.carry.bench = None;
    let (drag, _) = prepared();
    start(&mut test.shell, window, drag);
    assert_eq!(test.app().state, [DragEnd::Cancelled]);
    crate::owned_work::finish_retirements_for_test();
    assert_eq!(available_slots(), 8);
    test.shell.desk.carry = Carry::on_bench();
    let remaining = test.with(|_, desk| desk.open(Window::new("Remaining", 64, 48)).unwrap());

    for close in [false, true] {
        let (drag, at) = prepared();
        test.shell.desk.press_serial = Some(1);
        assert!(test.with(|_, desk| desk.start_drag(window, drag)));
        assert_eq!(
            test.carried()
                .unwrap()
                .1
                .payload("text/uri-list")
                .unwrap()
                .as_ptr(),
            at
        );
        if close {
            test.with(|_, desk| desk.close(window));
        } else {
            test.with(|_, desk| desk.end_drag());
        }
        assert!(test.carried().is_none());
        crate::owned_work::finish_retirements_for_test();
        assert_eq!(available_slots(), 8);
    }
    // The last window closes by ending the process; its shell is destroyed
    // after the app, rather than running a per-window close callback.
    let (drag, _) = prepared();
    test.shell.desk.press_serial = Some(2);
    assert!(test.with(|_, desk| desk.start_drag(remaining, drag)));
    drop(test);
    crate::owned_work::finish_retirements_for_test();
    assert_eq!(available_slots(), 8);
}
