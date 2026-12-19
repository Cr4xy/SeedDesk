//! Form commands use the same row declarations as the controls on the page.
use crate::form::{App, Row, RowKind};
use crate::shared::{
    commands::{Command, Shortcut, Table},
    icon::Common,
};

/// Command IDs are never reused on rebind so a held press on an old binding cannot fire a new one.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Binding {
    row: String,
    action: Option<String>,
    kind: u8,
    role: Role,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Role {
    Activate,
    Picker,
    Dropdown,
}

fn kind_tag(kind: &RowKind) -> u8 {
    match kind {
        RowKind::Text => 0,
        RowKind::Heading => 1,
        RowKind::Button => 2,
        RowKind::Choice(_) => 3,
        RowKind::Field(_) => 4,
        RowKind::Picker(_) => 5,
        RowKind::Number(_) => 6,
        RowKind::Dropdown(_) => 7,
        RowKind::Check(_) => 8,
        RowKind::GroupHeading => 9,
        RowKind::Warning => 10,
    }
}

impl Row {
    pub fn command(id: impl Into<String>, command: Command<()>) -> Self {
        let mut row = Self::button(id, command.name.clone(), command.enabled);
        row.command = Some(command);
        row
    }
}

impl App {
    fn bindings(&self) -> Vec<(usize, Binding)> {
        let binding = |row: &Row, role| Binding {
            row: row.id.clone(),
            action: row.action_id.clone(),
            kind: kind_tag(&row.kind),
            role,
        };
        let rows = self
            .view
            .rows
            .iter()
            .enumerate()
            .filter(|(_, row)| !row.personal);
        let activate = rows
            .clone()
            .filter(|(_, r)| {
                r.kind.pressable() || (r.kind.is_field() && Some(&r.id) == self.focus.as_ref())
            })
            .map(|(index, row)| (index, binding(row, Role::Activate)));
        let open = rows.filter_map(|(index, row)| match row.kind {
            RowKind::Picker(_) => Some((index, binding(row, Role::Picker))),
            RowKind::Dropdown(_) => Some((index, binding(row, Role::Dropdown))),
            _ => None,
        });
        activate.chain(open).collect()
    }
    /// Update command IDs for current rows: unchanged bindings keep theirs, and new or changed ones
    /// get never-before-used IDs.
    /// When IDs run out, the new command is omitted rather than reusing an old ID.
    pub(crate) fn reconcile_commands(&self) -> Vec<(usize, Binding, u32)> {
        let bindings = self.bindings();
        let mut ids = self.command_ids.borrow_mut();
        ids.reconcile(bindings.iter().map(|(_, binding)| binding.clone()));
        bindings
            .into_iter()
            .filter_map(|(index, binding)| {
                let action = ids.action(&binding)?;
                Some((index, binding, action))
            })
            .collect()
    }
    /// The row and role a command number stands for now, or `None` once its
    /// binding has changed or gone.
    fn resolve(&self, action: u32) -> Option<(usize, Role)> {
        self.reconcile_commands()
            .into_iter()
            .find(|(_, _, id)| *id == action)
            .map(|(index, binding, _)| (index, binding.role))
    }
    pub fn command_table(&self) -> Table<u32> {
        let mut table = Table::new([]);
        for (index, binding, action) in self.reconcile_commands() {
            let row = &self.view.rows[index];
            let focused = Some(&row.id) == self.focus.as_ref();
            let entry = match binding.role {
                Role::Activate => {
                    let mut entry =
                        Command::new(action, &row.label, Common::Grip).enabled(self.enabled(row));
                    entry.checked =
                        matches!(row.kind, RowKind::Choice(true) | RowKind::Check(true));
                    if let Some(declared) = &row.command {
                        entry.icon = declared.icon;
                        entry.shortcuts = declared.shortcuts.clone();
                        entry.detail = declared.detail.clone();
                    }
                    if focused {
                        entry
                            .shortcuts
                            .push(Shortcut::named(crate::shared::keys::Key::Enter).any_modifiers());
                    }
                    entry
                }
                Role::Picker | Role::Dropdown => {
                    let icon = if binding.role == Role::Picker {
                        Common::Command(crate::shared::icon::CommandIcon::Clock)
                    } else {
                        Common::Grip
                    };
                    let mut entry = Command::new(
                        action,
                        crate::localization::format("Choose {label}", &[("label", &row.label)]),
                        icon,
                    )
                    .enabled(self.enabled(row));
                    if focused {
                        entry = entry.shortcut(
                            Shortcut::named(crate::shared::keys::Key::Down)
                                .alt()
                                .any_modifiers(),
                        );
                    }
                    entry
                }
            };
            table.commands.push(entry);
        }
        if self.open_picker().is_some() || self.open_dropdown().is_some() {
            for entry in &mut table.commands {
                entry.enabled = false;
                entry.shortcuts.clear();
            }
        }
        if let Some(question) = self.leaving.question() {
            for entry in &mut table.commands {
                entry.enabled = false;
            }
            table.commands.extend(
                question
                    .commands()
                    .map(|index| crate::shared::commands::DOCUMENT_COMMAND_START + index as u32)
                    .commands,
            );
        }
        table
    }
    /// A focused row moved offscreen by a service reply must be revealed first.
    pub fn table_key(
        &mut self,
        press: &crate::shared::keys::KeyPress,
        keysym: u32,
    ) -> Option<bool> {
        let action = self.command_table().matching(press, keysym)?.action;
        if press.named == Some(crate::shared::keys::Key::Enter) {
            if let Some((index, Role::Activate)) = self.resolve(action) {
                if Some(&self.view.rows[index].id) == self.focus.as_ref()
                    && !self.layout().iter().any(|(i, _)| *i == index)
                {
                    self.scroll_to(index);
                    self.pressed = None;
                    return Some(true);
                }
            }
        }
        self.run_table_command(action);
        Some(true)
    }

    pub fn run_table_command(&mut self, action: u32) -> bool {
        if !self.command_table().get(action).is_some_and(|c| c.enabled) {
            return false;
        }
        if let Some(index) = action.checked_sub(crate::shared::commands::DOCUMENT_COMMAND_START) {
            if let Some(question) = self.leaving.question() {
                if let crate::shared::document::question::Outcome::Answered(answer) =
                    question.command(index as usize)
                {
                    self.answer_leaving(answer);
                    return true;
                }
            }
            return false;
        }
        let Some((index, role)) = self.resolve(action) else {
            return false;
        };
        // Revealing the row also keeps the form's ordinary visibility and
        // changed-row guards on every command activation.
        if !self.layout().iter().any(|(i, _)| *i == index) {
            self.scroll_to(index);
        }
        match role {
            Role::Dropdown => {
                let id = self.view.rows[index].id.clone();
                self.open_dropdown_at(&id)
            }
            Role::Picker => {
                let id = self.view.rows[index].id.clone();
                self.open_picker_at(
                    &id,
                    crate::shared::date_picker::Value::now(
                        &crate::shared::localtime::TimeZone::local(),
                    ),
                )
            }
            Role::Activate => {
                self.activate(index);
                true
            }
        }
    }
}
