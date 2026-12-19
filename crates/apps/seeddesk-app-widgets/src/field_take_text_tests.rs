use super::{Field, Outcome};
use crate::test_harness::MOD_CTRL;
use seeddesk_ui::TextFieldKey;

#[test]
fn taking_text_moves_the_buffer_and_resets_the_editor() {
    let mut field = Field::secret();
    field.insert("päss界🔑");
    field.place_caret(2, true);
    field.horizontal_scroll.set(37);
    let text = crate::text::Text::new().unwrap();
    crate::field_input::View {
        field: &field,
        text: &text,
        area: crate::geom::Rect::new(0, 0, 160, 30),
        size: 14.0,
    }
    .cursor_rectangle();
    assert!(field.inline.borrow().is_some());
    let pointer = field.text().as_ptr();
    let capacity = field.text.capacity();
    let token = field.token();
    let content_token = field.content_token();

    let taken = field.take_text();

    assert_eq!(taken, "päss界🔑");
    assert_eq!(taken.as_ptr(), pointer, "the original allocation moves out");
    assert_eq!(taken.capacity(), capacity);
    assert!(field.is_empty());
    assert!(
        field.inline.borrow().is_none(),
        "retire derived display and glyph state"
    );
    assert_eq!(
        field.text.capacity(),
        0,
        "no old buffer remains in the field"
    );
    assert_eq!(field.display(), "");
    assert_eq!(field.caret(), 0);
    assert_eq!(field.selection(), (0, 0));
    assert_eq!(field.selected(), "");
    assert!(!field.has_selection());
    assert_eq!(field.horizontal_scroll.get(), 0);
    assert_eq!(field.token().0, token.0);
    assert_ne!(field.token().1, token.1, "invalidate pending paste tokens");
    assert_eq!(field.content_token().0, content_token.0);
    assert_ne!(field.content_token().1, content_token.1);
    assert_eq!(field.take_text(), "", "an empty field can be taken again");
}

#[test]
fn taking_text_forgets_both_history_directions_and_reuse_starts_empty() {
    // Ordinary fields have history; secret fields never record it. Prime
    // both directions so forgetting just one cannot satisfy this contract.
    let mut field = Field::new("old contents");
    field.insert(" plus one");
    field.insert(" plus two");
    assert!(field.undo());
    assert!(field.history.can_undo());
    assert!(field.history.can_redo());
    field.select_all();
    let activation = super::FieldActivation::default();
    activation.set(true);
    let before = field
        .accessibility_state(Some(&activation))
        .unwrap()
        .revision;
    use seeddesk_ui::composition::{CursorRectangle, Preedit, Transaction, Update};
    let context = field
        .composition_context(CursorRectangle::default())
        .unwrap();
    let pending = Transaction {
        target: context.target,
        serial: 1,
        update: Update {
            preedit: Some(Preedit {
                text: "候補".into(),
                cursor_begin: 0,
                cursor_end: 6,
            }),
            ..Update::default()
        },
    };
    field.apply_composition(&context, &pending).unwrap();
    let composition = field.composition_cancellation().unwrap();

    assert_eq!(field.take_text(), "old contents plus one");
    assert!(field.preedit().is_none());
    assert!(!composition.active());
    assert!(field.apply_composition(&context, &pending).is_err());
    let updates = field.accessibility_updates();
    assert_eq!(updates.len(), 1);
    assert_eq!(updates[0].before_revision, before);
    assert_eq!(updates[0].revision, before + 1);
    let seeddesk_ui::accessibility::TextChange::Delete { offset, text } = &updates[0].changes[0]
    else {
        panic!("taking public text must publish its deletion")
    };
    assert_eq!((*offset, text.as_str()), (0, "old contents plus one"));
    assert_eq!(field.accessibility_state(None).unwrap().characters, 0);
    assert!(!field.undo());
    assert!(!field.redo());
    assert_eq!(field.text(), "");
    assert!(field.insert("new contents"));
    assert!(field.undo());
    assert_eq!(field.text(), "", "reuse remembers the empty starting state");
    assert!(!field.undo());
    assert!(field.redo());
    assert_eq!(field.text(), "new contents");
    assert!(!field.redo());
}

#[test]
fn taking_and_reusing_a_revealed_secret_keeps_copy_and_inventory_private() {
    let mut field = Field::secret();
    let control = MOD_CTRL;
    for secret in ["first päss界", "second 🔑"] {
        assert!(field.insert(secret));
        for hidden in [false, true] {
            field.set_secret(hidden);
            field.select_all();
            assert!(field.is_sensitive());
            assert!(field.inventory_value().is_none());
            assert!(field.copy_selection().is_none());
            assert_eq!(field.take_selection(), "");
            assert_eq!(field.key(TextFieldKey::Copy, control), Outcome::Edited);
            assert_eq!(field.key(TextFieldKey::Cut, control), Outcome::Edited);
            assert_eq!(
                field.text(),
                secret,
                "copy and cut cannot remove the secret"
            );
            assert!(!field.undo());
            assert!(!field.redo());
        }
        field.set_secret(false);
        assert_eq!(field.take_text(), secret);
        assert!(field.is_sensitive());
        assert!(
            !field.is_secret(),
            "taking retains the caller's reveal setting"
        );
        assert!(field.inventory_value().is_none());
        assert!(field.copy_selection().is_none());
        assert!(!field.undo());
        assert!(!field.redo());
        assert_eq!(field.text(), "");
    }
}
