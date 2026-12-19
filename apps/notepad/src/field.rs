//! Dialog fields use the standard shared editing implementation.
use seeddesk_app_widgets::field::{Field, Outcome};
use seeddesk_ui::{TextFieldCommand, TextFieldKey, TextFieldModifiers};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldRequest {
    Copy,
    Cut,
    Paste,
}
#[derive(Clone, Debug, Default)]
pub struct TextField {
    pub(crate) inner: Field,
}
impl TextField {
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            inner: Field::new(text),
        }
    }
    pub fn text(&self) -> &str {
        self.inner.text()
    }
    #[cfg(test)]
    pub const fn caret(&self) -> usize {
        self.inner.caret()
    }
    #[cfg(test)]
    pub fn selection(&self) -> Option<std::ops::Range<usize>> {
        let (a, b) = self.inner.selection();
        (a != b).then_some(a..b)
    }
    pub fn insert(&mut self, text: &str) {
        if text.is_empty() && self.inner.has_selection() {
            self.inner.take_selection();
            return;
        }
        self.inner.insert(
            &text
                .chars()
                .map(|c| if c.is_control() { ' ' } else { c })
                .collect::<String>(),
        );
    }
    #[cfg(test)]
    pub fn place_caret(&mut self, offset: usize, extend: bool) {
        self.inner.place_caret(offset, extend);
    }
    #[cfg(test)]
    pub fn select_all(&mut self) {
        self.inner.select_all();
    }
    pub fn key(
        &mut self,
        key: TextFieldKey,
        modifiers: TextFieldModifiers,
    ) -> Option<FieldRequest> {
        request(self.inner.key(key, modifiers))
    }
}

/// What a field asked the window for with one key: the clipboard, which
/// belongs to the window rather than to the field.
pub fn request(outcome: Outcome) -> Option<FieldRequest> {
    match outcome {
        Outcome::Command(TextFieldCommand::Copy) => Some(FieldRequest::Copy),
        Outcome::Command(TextFieldCommand::Cut) => Some(FieldRequest::Cut),
        Outcome::Command(TextFieldCommand::Paste) => Some(FieldRequest::Paste),
        _ => None,
    }
}
impl TextField {
    pub fn selected_text(&self) -> Option<&str> {
        self.inner.has_selection().then(|| self.inner.selected())
    }
}
#[cfg(test)]
mod tests {
    use super::{FieldRequest, TextField};
    use seeddesk_ui::{TextFieldKey, TextFieldModifiers};

    fn control() -> TextFieldModifiers {
        TextFieldModifiers {
            control: true,
            ..TextFieldModifiers::default()
        }
    }

    #[test]
    fn typing_replaces_the_selection_and_flattens_what_a_line_cannot_hold() {
        let mut field = TextField::new("hello");
        field.select_all();
        field.insert("a\nb\tc");
        assert_eq!(field.text(), "a b c");
        assert_eq!(field.caret(), 5);
        assert_eq!(field.selection(), None);
    }

    #[test]
    fn the_desktops_meaning_for_a_key_is_what_the_field_does() {
        let mut field = TextField::new("one two");
        field.key(TextFieldKey::Backspace, control());
        assert_eq!(field.text(), "one ", "control backspace took the word");
        field.key(TextFieldKey::Home, TextFieldModifiers::default());
        assert_eq!(field.caret(), 0);
        field.key(TextFieldKey::Delete, TextFieldModifiers::default());
        assert_eq!(field.text(), "ne ");
        assert_eq!(
            field.key(TextFieldKey::Paste, control()),
            Some(FieldRequest::Paste),
            "the clipboard belongs to the window, not the field"
        );
    }

    #[test]
    fn selecting_extends_with_shift_and_collapses_without_it() {
        let mut field = TextField::new("abcd");
        field.place_caret(0, false);
        let shift = TextFieldModifiers {
            shift: true,
            ..TextFieldModifiers::default()
        };
        field.key(TextFieldKey::Right, shift);
        field.key(TextFieldKey::Right, shift);
        assert_eq!(field.selected_text(), Some("ab"));
        field.key(TextFieldKey::Right, TextFieldModifiers::default());
        assert_eq!(field.selection(), None);
        assert_eq!(
            field.caret(),
            2,
            "and lands at the end of what was selected"
        );
    }

    #[test]
    fn a_caret_never_lands_inside_a_character() {
        let mut field = TextField::new("äb");
        field.place_caret(1, false);
        assert_eq!(field.caret(), 0);
        field.key(TextFieldKey::End, TextFieldModifiers::default());
        assert_eq!(field.caret(), 3);
        field.key(TextFieldKey::Backspace, TextFieldModifiers::default());
        assert_eq!(field.text(), "ä");
    }
}
