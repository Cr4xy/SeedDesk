//! Dropdown rows wrap shared::combobox and emit Action::Activate with the chosen id (nothing if
//! already chosen, unless the row says that choosing it again does something).
//! At most one list opens at a time (via press, Enter/Space/Alt+Down, or command), capturing all
//! keys and rendering above other rows.

use crate::form::{Action, App, Key, Row, RowKind};
use crate::shared::combobox::{self, Combobox, List, Response};
use crate::shared::geom::Rect;
use crate::shared::keys::Key as Shared;
use seeddesk_ui::{TextFieldKey, TextFieldModifiers};

/// The most answers a page should offer in one dropdown row. The form shows
/// more, but a list that long wants a search field narrowing it.
pub const MAX_OPTIONS: usize = 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DropdownOption {
    pub id: String,
    pub label: String,
}

impl DropdownOption {
    pub fn new(id: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DropdownRow {
    pub options: Vec<DropdownOption>,
    pub chosen: Option<usize>,
    pub placeholder: String,
    /// Choosing the answer already chosen tells the model too.
    pub repeats: bool,
}

impl DropdownRow {
    #[must_use]
    pub fn shown(&self) -> (&str, bool) {
        match self.chosen.and_then(|index| self.options.get(index)) {
            Some(option) => (&option.label, true),
            None => (&self.placeholder, false),
        }
    }
}

impl Row {
    pub fn dropdown(
        id: &str,
        label: impl Into<String>,
        options: Vec<DropdownOption>,
        chosen: Option<usize>,
        enabled: bool,
    ) -> Self {
        Self {
            id: id.into(),
            action_id: None,
            personal: false,
            label: label.into(),
            command: None,
            kind: RowKind::Dropdown(Box::new(DropdownRow {
                chosen: chosen.filter(|index| *index < options.len()),
                options,
                placeholder: String::new(),
                repeats: false,
            })),
            enabled,
            group: None,
            indent: 0,
        }
    }

    #[must_use]
    pub fn with_placeholder(mut self, words: impl Into<String>) -> Self {
        if let RowKind::Dropdown(row) = &mut self.kind {
            row.placeholder = words.into();
        }
        self
    }

    /// Whether choosing the answer already chosen tells the model as choosing
    /// another does. Only for a row whose shown answer is not yet what its
    /// setting records; without this it tells the model nothing.
    #[must_use]
    pub fn repeating_chosen(mut self, repeats: bool) -> Self {
        if let RowKind::Dropdown(row) = &mut self.kind {
            row.repeats = repeats;
        }
        self
    }
}

impl App {
    fn shown_dropdown(&self, id: &str) -> Option<(usize, Rect, &DropdownRow)> {
        self.layout()
            .into_iter()
            .find(|(index, _)| self.view.rows[*index].id == id)
            .and_then(|(index, rect)| match &self.view.rows[index].kind {
                RowKind::Dropdown(row) => Some((index, rect, row.as_ref())),
                _ => None,
            })
    }

    pub fn dropdown_field(&self, index: usize, rect: Rect) -> Option<Rect> {
        let row = self.view.rows.get(index)?;
        matches!(row.kind, RowKind::Dropdown(_)).then(|| self.field_box(row, rect))
    }

    fn list_for(&self, combobox: &Combobox, field: Rect, count: usize) -> List {
        combobox::list(
            combobox,
            field,
            count,
            Rect::new(0, 0, self.width, self.height),
        )
    }

    pub fn open_dropdown(&self) -> Option<(&DropdownRow, &Combobox, List)> {
        let (id, combobox) = self.dropdown.as_ref()?;
        let (index, rect, row) = self.shown_dropdown(id)?;
        let field = self.dropdown_field(index, rect)?;
        if self.visible_rect(field).is_empty() {
            return None;
        }
        Some((
            row,
            combobox,
            self.list_for(combobox, field, row.options.len()),
        ))
    }

    pub fn dropdown_open_on(&self, id: &str) -> bool {
        self.dropdown.as_ref().is_some_and(|(open, _)| open == id)
    }

    pub fn open_dropdown_at(&mut self, id: &str) -> bool {
        let Some(index) = self.view.rows.iter().position(|row| {
            row.id == id && matches!(row.kind, RowKind::Dropdown(_)) && self.enabled(row)
        }) else {
            return false;
        };
        // Its list opens from the whole field, not from a piece the form's edge cuts off.
        self.scroll_to(index);
        let Some((index, rect, row)) = self.shown_dropdown(id) else {
            return false;
        };
        let Some(field) = self.dropdown_field(index, rect) else {
            return false;
        };
        let count = row.options.len();
        let selected = row.chosen.unwrap_or(0);
        let mut combobox = Combobox::new();
        let visible = self.list_for(&combobox, field, count).rows;
        combobox.open(selected, count, visible);
        self.focus = Some(id.to_owned());
        self.pressed = None;
        self.dropdown = Some((id.to_owned(), combobox));
        true
    }

    fn dropdown_respond(&mut self, response: Response) -> bool {
        let Some((id, combobox)) = self.dropdown.take() else {
            return false;
        };
        if combobox.is_open() {
            self.dropdown = Some((id.clone(), combobox));
        }
        match response {
            Response::Chosen(index) => {
                let chosen = self.shown_dropdown(&id).and_then(|(_, _, row)| {
                    (row.repeats || row.chosen != Some(index))
                        .then(|| row.options.get(index).map(|option| option.id.clone()))
                        .flatten()
                });
                if let Some(answer) = chosen {
                    let fields = self.activation_fields();
                    self.send(Action::Activate { id: answer, fields });
                }
                true
            }
            Response::Moved | Response::Closed => true,
            Response::Unhandled => false,
        }
    }

    /// Consumes all presses while open (selecting an option, or dismissing elsewhere without
    /// triggering underlying rows); opens a closed row on press.
    /// Returns None when the press belongs to the form.
    pub(crate) fn dropdown_press(&mut self, x: f64, y: f64) -> Option<bool> {
        if self.dropdown.is_some() {
            let Some((_, _, list)) = self.open_dropdown() else {
                // Its row scrolled away or went: so did the list.
                self.dropdown = None;
                return None;
            };
            let response = match list.option_at(x, y) {
                Some(index) => Response::Chosen(index),
                None => Response::Closed,
            };
            if let Some((_, combobox)) = self.dropdown.as_mut() {
                combobox.close();
            }
            self.dropdown_respond(response);
            return Some(true);
        }
        let (index, rect) = self.row_at(x, y)?;
        self.dropdown_field(index, rect)?;
        if !self.enabled(&self.view.rows[index]) {
            return Some(true);
        }
        let id = self.view.rows[index].id.clone();
        self.focus_row(id.clone());
        self.open_dropdown_at(&id);
        Some(true)
    }

    pub(crate) fn dropdown_hover(&mut self, at: Option<(f64, f64)>) -> bool {
        let (Some((_, _, list)), Some((x, y))) = (self.open_dropdown(), at) else {
            return false;
        };
        let Some(index) = list.option_at(x, y) else {
            return false;
        };
        let count = list.count();
        self.dropdown
            .as_mut()
            .is_some_and(|(_, combobox)| combobox.highlight(index, count))
    }

    /// The wheel turned while a list is open: over it, it scrolls the list,
    /// and anywhere else nothing, so the form does not scroll its field out
    /// from under it.
    pub(crate) fn dropdown_wheel(&mut self, rows: isize) -> Option<bool> {
        self.dropdown.as_ref()?;
        let (Some((_, _, list)), Some((x, y))) = (self.open_dropdown(), self.pointer) else {
            return Some(false);
        };
        if !Rect::from(list.frame).holds(x, y) {
            return Some(false);
        }
        let (count, visible) = (list.count(), list.rows);
        Some(
            self.dropdown
                .as_mut()
                .is_some_and(|(_, combobox)| combobox.scroll(rows, count, visible)),
        )
    }

    pub(crate) fn dropdown_key(
        &mut self,
        key: Key,
        modifiers: TextFieldModifiers,
        typed: Option<&str>,
    ) -> Option<bool> {
        if self.dropdown.is_none() {
            let id = self.focus.clone()?;
            let (index, _, _) = self.shown_dropdown(&id)?;
            // Out of sight, the key brings it back rather than open it.
            if !self.shown(index) {
                return None;
            }
            let opens = match key {
                Key::Enter => true,
                Key::Character => typed == Some(" "),
                Key::Down => modifiers.alt,
                _ => false,
            };
            if !opens {
                return None;
            }
            self.open_dropdown_at(&id);
            return Some(true);
        }
        let Some((_, _, list)) = self.open_dropdown() else {
            self.dropdown = None;
            return None;
        };
        let shared = match key {
            // Tab leaves the list as Escape does, and the keys stay on its row.
            Key::Tab(_) | Key::Escape => Shared::Escape,
            Key::Up if modifiers.alt => Shared::Escape,
            Key::Up => Shared::Up,
            Key::Down => Shared::Down,
            Key::PageUp => Shared::PageUp,
            Key::PageDown => Shared::PageDown,
            Key::Home | Key::Field(TextFieldKey::Home) => Shared::Home,
            Key::End | Key::Field(TextFieldKey::End) => Shared::End,
            Key::Enter => Shared::Enter,
            Key::Character => Shared::Character,
            // An open list has the keys: nothing reaches the rows under it.
            Key::Field(_) => return Some(true),
        };
        let Some(list_key) = combobox::key(shared, typed) else {
            return Some(true);
        };
        let (count, visible) = (list.count(), list.rows);
        let response = self.dropdown.as_mut()?.1.key(list_key, count, visible);
        self.dropdown_respond(response);
        Some(true)
    }

    pub fn dropdown_look(&self, index: usize, field: Rect) -> combobox::Look {
        let row = &self.view.rows[index];
        let open = self.dropdown_open_on(&row.id);
        combobox::Look {
            enabled: self.enabled(row),
            hovered: self.enabled(row)
                && self
                    .pointer_on_rows()
                    .is_some_and(|(x, y)| field.holds(x, y)),
            pressed: false,
            open,
            focused: self.focus.as_ref() == Some(&row.id),
        }
    }
}

#[cfg(test)]
#[path = "dropdown_tests.rs"]
mod tests;
