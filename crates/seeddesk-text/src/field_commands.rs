#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextFieldKey {
    Backspace,
    Delete,
    Left,
    Right,
    Home,
    End,
    SelectAll,
    Copy,
    Cut,
    Paste,
    Clear,
    Undo,
    Redo,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TextFieldModifiers {
    pub shift: bool,
    pub control: bool,
    pub alt: bool,
    pub logo: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextDirection {
    Backward,
    Forward,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextFieldEdit {
    Delete {
        direction: TextDirection,
        word: bool,
    },
    Move {
        direction: TextDirection,
        word: bool,
        extend: bool,
    },
    Start {
        extend: bool,
    },
    End {
        extend: bool,
    },
    SelectAll,
    Clear,
}

impl TextFieldEdit {
    pub const fn changes_text(self) -> bool {
        matches!(self, Self::Delete { .. } | Self::Clear)
    }
}

/// A normalized text-field command. Clipboard and history commands stay with
/// the frontend because those facilities and their failure policies differ.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextFieldCommand {
    Edit(TextFieldEdit),
    Copy,
    Cut,
    Paste,
    Undo,
    Redo,
}

pub fn text_field_command(
    key: TextFieldKey,
    modifiers: TextFieldModifiers,
) -> Option<TextFieldCommand> {
    use TextDirection::{Backward, Forward};
    use TextFieldCommand::{Copy, Cut, Edit, Paste, Redo, Undo};
    use TextFieldEdit::{Clear, Delete, End, Move, SelectAll, Start};

    if modifiers.alt || modifiers.logo {
        return None;
    }
    let extend = modifiers.shift;
    let word = modifiers.control;
    Some(match key {
        TextFieldKey::Backspace => Edit(Delete {
            direction: Backward,
            word,
        }),
        TextFieldKey::Delete => Edit(Delete {
            direction: Forward,
            word,
        }),
        TextFieldKey::Left => Edit(Move {
            direction: Backward,
            word,
            extend,
        }),
        TextFieldKey::Right => Edit(Move {
            direction: Forward,
            word,
            extend,
        }),
        TextFieldKey::Home => Edit(Start { extend }),
        TextFieldKey::End => Edit(End { extend }),
        TextFieldKey::SelectAll if modifiers.control => Edit(SelectAll),
        TextFieldKey::Copy if modifiers.control => Copy,
        TextFieldKey::Cut if modifiers.control => Cut,
        TextFieldKey::Paste if modifiers.control => Paste,
        TextFieldKey::Clear if modifiers.control => Edit(Clear),
        TextFieldKey::Undo if modifiers.control && modifiers.shift => Redo,
        TextFieldKey::Undo if modifiers.control => Undo,
        TextFieldKey::Redo if modifiers.control => Redo,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn field_commands_normalize_backend_independent_shortcuts() {
        let control = TextFieldModifiers {
            control: true,
            ..TextFieldModifiers::default()
        };
        assert_eq!(
            text_field_command(TextFieldKey::Left, control),
            Some(TextFieldCommand::Edit(TextFieldEdit::Move {
                direction: TextDirection::Backward,
                word: true,
                extend: false,
            }))
        );
        assert_eq!(
            text_field_command(TextFieldKey::Copy, control),
            Some(TextFieldCommand::Copy)
        );
        assert_eq!(
            text_field_command(
                TextFieldKey::Undo,
                TextFieldModifiers {
                    shift: true,
                    ..control
                }
            ),
            Some(TextFieldCommand::Redo)
        );
    }
}
