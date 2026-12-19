use super::*;
#[allow(unused_imports)]
use crate::pages::bluetooth::model::{
    DevicePresentation as _, KindPresentation as _, SnapshotPresentation as _,
    StatePresentation as _,
};
fn prompt(operation: u64, serial: u32, kind: Kind) -> Prompt {
    Prompt {
        id: RequestId { operation, serial },
        kind,
    }
}
#[test]
fn invalid_pastes_are_refused_whole_and_never_truncated_into_valid_codes() {
    let mut form = Form::new(1);
    form.update(Some(prompt(1, 2, Kind::Pin)));
    for invalid in ["12345678901234567", "123\n", "123\0", "ééééééééé"] {
        form.insert(invalid);
        assert!(form.field.is_empty());
        assert!(form.invalid_edit);
        assert!(!form.can_accept());
    }
    form.insert("000Ab7");
    assert!(form.can_accept());
    assert!(form.field.is_sensitive());
    assert!(form.field.inventory_value().is_none());
    form.field.select_all();
    assert!(form.field.copy_selection().is_none());
    assert!(!form.field.undo(), "pairing codes never enter edit history");
}
#[test]
fn input_is_transient_and_an_answer_cannot_be_repeated() {
    let mut form = Form::new(1);
    form.update(Some(prompt(1, 2, Kind::Passkey)));
    form.insert("000042");
    assert_eq!(
        form.answer(true),
        Some((
            RequestId {
                operation: 1,
                serial: 2
            },
            Answer::Input(Code::entered_passkey("000042").unwrap())
        ))
    );
    assert!(form.field.is_empty());
    assert!(!form.can_accept());
    assert!(form.answer(true).is_none());
}
#[test]
fn foreign_operations_and_progress_updates_never_replace_the_active_input() {
    let mut form = Form::new(1);
    let active = prompt(1, 2, Kind::Pin);
    form.update(Some(active.clone()));
    form.insert("1234");
    assert!(!form.update(Some(prompt(2, 2, Kind::Pin))));
    assert!(!form.update(Some(active)));
    assert_eq!(form.field.text(), "1234");
    form.revoke();
    assert!(form.field.is_empty());
    assert!(!form.update(Some(prompt(1, 3, Kind::Pin))));
    assert!(form.prompt.is_none());
}
#[test]
fn comparison_starts_with_cancel_focused_and_requires_a_separate_action() {
    let mut form = Form::new(1);
    form.update(Some(prompt(1, 2, Kind::Compare(Code::number(42).unwrap()))));
    assert_eq!(form.focus, Focus::Cancel);
    assert!(!form.awaiting);
    form.step_focus(false);
    assert_eq!(form.focus, Focus::Reject);
    form.step_focus(false);
    assert_eq!(form.focus, Focus::Accept);
    assert_eq!(
        form.answer(true),
        Some((
            RequestId {
                operation: 1,
                serial: 2
            },
            Answer::Confirm
        ))
    );
}
