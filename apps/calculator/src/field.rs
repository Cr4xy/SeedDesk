//! Calculator-specific insertion rules wrapping the shared field widget: closing parens step over
//! existing ones, and function keys insert paired parens.
use seeddesk_app_widgets::field::Field as Shared;
use seeddesk_ui::{TextDirection, TextFieldEdit};
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Field {
    pub(crate) inner: Shared,
}
impl Default for Field {
    fn default() -> Self {
        Self::new()
    }
}
impl Field {
    pub fn new() -> Self {
        Self {
            inner: Shared::default(),
        }
    }
    pub fn text(&self) -> &str {
        self.inner.text()
    }
    pub const fn caret(&self) -> usize {
        self.inner.caret()
    }
    pub fn is_empty(&self) -> bool {
        self.inner.is_empty()
    }

    pub const fn has_selection(&self) -> bool {
        self.inner.has_selection()
    }
    pub fn selected_text(&self) -> &str {
        self.inner.selected()
    }
    pub fn set_text(&mut self, text: &str) -> bool {
        if self.text() == text {
            return false;
        }
        let before = self.text().to_owned();
        self.inner.set(text);
        self.text() != before
    }
    pub fn insert(&mut self, typed: &str) -> bool {
        if typed == ")" && !self.has_selection() && self.text()[self.caret()..].starts_with(')') {
            return self.place_caret(self.caret() + 1, false);
        }
        self.inner.insert(typed)
    }
    pub fn insert_pair(&mut self, before: &str, after: &str) -> bool {
        let before: String = before.chars().filter(|c| !c.is_control()).collect();
        let after: String = after.chars().filter(|c| !c.is_control()).collect();
        let changed = self.inner.insert(&format!("{before}{after}"));
        if changed {
            self.inner
                .place_caret(self.inner.caret().saturating_sub(after.len()), false);
        }
        changed
    }
    pub fn rub(&mut self) -> bool {
        self.inner.edit(TextFieldEdit::Delete {
            direction: TextDirection::Backward,
            word: false,
        })
    }
    pub fn clear(&mut self) -> bool {
        self.inner.edit(TextFieldEdit::Clear)
    }
    pub fn select_all(&mut self) -> bool {
        self.inner.edit(TextFieldEdit::SelectAll)
    }
    pub fn place_caret(&mut self, index: usize, extend: bool) -> bool {
        let before = (self.inner.caret(), self.inner.selection());
        self.inner.place_caret(index, extend);
        before != (self.inner.caret(), self.inner.selection())
    }
}
#[cfg(test)]
mod tests {

    #[test]
    fn bracket_pairs_beyond_the_old_limit_are_atomic_and_undo_together() {
        let mut field = Field::new();
        field.insert(&"1".repeat(70_000));
        assert!(field.insert_pair("(", ")"));
        assert_eq!(field.caret(), 70_001);
        assert!(field.inner.undo());
        assert_eq!(field.text().len(), 70_000);
        field.select_all();
        assert!(field.insert_pair("sin(", ")"));
        assert_eq!(field.text(), "sin()");
        assert!(field.inner.undo());
        assert_eq!(field.text().len(), 70_000);
    }

    use super::Field;

    fn typed(text: &str) -> Field {
        let mut field = Field::new();
        assert!(field.insert(text));
        field
    }

    #[test]
    fn a_new_line_is_empty() {
        let field = Field::new();
        assert_eq!(field.text(), "");
        assert_eq!(field.caret(), 0);
        assert!(field.is_empty());
        assert!(!field.has_selection());
    }

    #[test]
    fn typing_puts_characters_where_the_caret_is() {
        let mut field = typed("2+3");
        assert_eq!(field.text(), "2+3");
        assert_eq!(field.caret(), 3);
        field.place_caret(1, false);
        assert!(field.insert("5"));
        assert_eq!(field.text(), "25+3");
        assert_eq!(field.caret(), 2);
        assert!(
            !field.insert("\u{3}"),
            "a control character is not a number"
        );
        assert!(!field.insert(""));
    }

    #[test]
    fn complete_lines_beyond_the_shared_default_keep_set_copy_and_undo() {
        let mut field = Field::new();
        let text = "1".repeat(70_000);
        assert!(field.insert(&text));
        assert_eq!(field.text(), text);
        field.select_all();
        assert_eq!(field.selected_text(), text);
        assert!(field.insert("2"));
        assert!(field.inner.undo());
        assert_eq!(field.text(), text);
        let other = "3".repeat(80_000);
        assert!(field.set_text(&other));
        assert_eq!(field.text(), other);
    }

    #[test]
    fn a_bracket_and_its_closing_one_are_typed_together() {
        let mut field = Field::new();
        assert!(field.insert_pair("sin(", ")"));
        assert_eq!(field.text(), "sin()");
        assert_eq!(field.caret(), 4, "and the caret waits between them");
        field.insert("x");
        assert_eq!(field.text(), "sin(x)");
        assert!(field.insert(")"));
        assert_eq!(field.text(), "sin(x)");
        assert_eq!(field.caret(), 6);
        assert!(field.insert(")"), "and past the end it is typed as usual");
        assert_eq!(field.text(), "sin(x))");
    }

    #[test]
    fn a_selection_is_replaced_by_what_is_typed_over_it() {
        let mut field = typed("2+3");
        field.select_all();
        assert!(field.has_selection());
        assert_eq!(field.selected_text(), "2+3");
        field.insert("7");
        assert_eq!(field.text(), "7");
        assert!(!field.has_selection());
    }

    #[test]
    fn rubbing_out_takes_the_character_before_the_caret_or_the_selection() {
        let mut field = typed("sin(x)");
        assert!(field.rub());
        assert_eq!(field.text(), "sin(x");
        field.place_caret(0, false);
        field.place_caret(4, true);
        assert!(field.rub());
        assert_eq!(field.text(), "x", "a selection goes whole");
        field.place_caret(0, false);
        assert!(!field.rub(), "and at the start there is nothing to take");
    }

    #[test]
    fn select_all_and_clear_are_the_two_whole_line_commands() {
        let mut field = typed("2+2");
        assert!(field.select_all());
        assert_eq!(field.selected_text(), "2+2");
        assert!(field.clear());
        assert_eq!(field.text(), "");
        assert!(!field.clear(), "and clearing nothing changes nothing");
        assert!(!field.select_all());
    }

    #[test]
    fn a_whole_line_can_be_put_back_from_somewhere_else() {
        let mut field = typed("2+2");
        assert!(field.set_text("x^2 + y^2 = 9"));
        assert_eq!(field.text(), "x^2 + y^2 = 9");
        assert_eq!(field.caret(), field.text().len());
        assert!(!field.set_text("x^2 + y^2 = 9"), "and again is no change");
        assert!(
            field.set_text("a\nb"),
            "a pasted newline is not a line break"
        );
        assert_eq!(field.text(), "ab");
    }
}
