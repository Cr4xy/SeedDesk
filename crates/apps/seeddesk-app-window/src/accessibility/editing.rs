use super::Action;
use crate::field::Field;
use seeddesk_ui::TextFieldEdit;

/// Only the UI thread calls this, after current inventory and hit confirmation.
/// Editing uses Field's own limits, normalization and undo history.
pub(crate) fn edit_field(field: &mut Field, action: &Action) -> bool {
    if field.is_sensitive() {
        return false;
    }
    let count = field.text().chars().count() as i32;
    let offset = |index: i32| {
        usize::try_from(index).ok().and_then(|index| {
            field
                .text()
                .char_indices()
                .map(|(byte, _)| byte)
                .chain([field.text().len()])
                .nth(index)
        })
    };
    let selection = match action {
        Action::Caret(cursor) => Some((*cursor, *cursor)),
        Action::Selection(anchor, cursor) | Action::Delete(anchor, cursor) => {
            Some((*anchor, *cursor))
        }
        Action::Insert(at, _) => Some((*at, *at)),
        Action::Replace(_) => Some((0, count)),
        _ => None,
    };
    let Some((anchor, cursor)) = selection else {
        return false;
    };
    let (Some(anchor), Some(cursor)) = (offset(anchor), offset(cursor)) else {
        return false;
    };
    field.place_caret(anchor, false);
    field.place_caret(cursor, true);
    match action {
        Action::Replace(text) if text.is_empty() => {
            field.edit(TextFieldEdit::Clear);
        }
        Action::Replace(text) | Action::Insert(_, text) => {
            field.insert(text);
        }
        Action::Delete(_, _) if field.has_selection() => {
            field.take_selection();
        }
        _ => {}
    }
    true
}
