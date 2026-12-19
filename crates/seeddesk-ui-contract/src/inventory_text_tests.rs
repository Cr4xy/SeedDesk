use super::{validate, MAX_BYTES};

#[test]
fn a_combo_box_states_the_answer_it_shows_as_read_only_text() {
    // A form's dropdown reports what its field shows; refusing it refused the
    // whole window's inventory, so Point at... and a screen reader saw nothing.
    assert_eq!(validate("combobox", true, "Balanced", true, None), Ok(()));
    assert!(validate("combobox", true, "Balanced", true, Some((0, 0))).is_err());
    assert!(validate("combobox", false, "Balanced", true, None).is_err());
}

#[test]
fn only_input_fields_carry_a_selection_and_every_value_has_a_stable_identity() {
    assert_eq!(
        validate("text-field", true, "wallp", true, Some((5, 5))),
        Ok(())
    );
    assert_eq!(validate("label", true, "Ready", true, None), Ok(()));
    assert!(validate("label", true, "Ready", true, Some((0, 0))).is_err());
    assert!(validate("button", true, "Save", true, None).is_err());
    assert!(validate("text-field", false, "wallp", true, None).is_err());
    assert!(validate("text-field", true, "ä", true, Some((1, 1))).is_err());
    assert!(validate("text-field", true, "wallp", false, Some((1, 1))).is_err());
    assert!(validate("label", true, &"x".repeat(MAX_BYTES + 1), true, None).is_err());
}
