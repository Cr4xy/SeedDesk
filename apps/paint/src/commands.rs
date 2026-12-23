//! The command table: menus, keys, buttons and the shell read these entries.
use crate::app::{App, Command};
use crate::tool::Tool;
use seeddesk_app_documents::commands::{Command as Entry, Shortcut, Table};
use seeddesk_app_drawing::icon::{CommandIcon, Common};
use seeddesk_app_widgets::keys::Key;

/// What the window's command table runs. The shell, the palette, a screen reader and app calls
/// know each by its number, which therefore never changes; the numbers of the shared document,
/// print and window commands all lie above [`Self::FAILURES`]'s.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowCommand {
    Own(Command),
    Tool(Tool),
    FilledShapes,
    SwapColours,
    Smaller,
    Larger,
    /// What Enter does with whatever is under way: a panel, a picked colour, a draft, a piece.
    Accept,
    /// What Escape does with it.
    Cancel,
    RemoveCorner,
    /// The failed export it is about, by [`Self::tag`].
    RetryExport(u32),
    DismissExport(u32),
}

impl WindowCommand {
    const TOOLS: u32 = 100;
    const RETRIES: u32 = 0x4000_0000;
    const DISMISSALS: u32 = 0x8000_0000;
    /// The part of a number that tells one failed export from another.
    const FAILURES: u32 = 0x3fff_ffff;

    /// As much of a failure's own number as fits beside what is to be done with it.
    const fn tag(failure: u64) -> u32 {
        (failure & Self::FAILURES as u64) as u32
    }

    pub const fn retry_export(failure: u64) -> Self {
        Self::RetryExport(Self::tag(failure))
    }

    pub const fn dismiss_export(failure: u64) -> Self {
        Self::DismissExport(Self::tag(failure))
    }

    pub fn id(self) -> u32 {
        match self {
            Self::Own(command) => command as u32,
            Self::Tool(tool) => {
                let place = Tool::ALL.iter().position(|one| *one == tool);
                Self::TOOLS + place.expect("every tool is listed") as u32
            }
            Self::FilledShapes => 200,
            Self::SwapColours => 201,
            Self::Smaller => 202,
            Self::Larger => 203,
            Self::Accept => 300,
            Self::Cancel => 301,
            Self::RemoveCorner => 302,
            Self::RetryExport(tag) => Self::RETRIES | (tag & Self::FAILURES),
            Self::DismissExport(tag) => Self::DISMISSALS | (tag & Self::FAILURES),
        }
    }

    /// The command `id` is the number of, if it is one of Paint's own.
    pub fn read(id: u32) -> Option<Self> {
        let tag = id & Self::FAILURES;
        Some(match id {
            200 => Self::FilledShapes,
            201 => Self::SwapColours,
            202 => Self::Smaller,
            203 => Self::Larger,
            300 => Self::Accept,
            301 => Self::Cancel,
            302 => Self::RemoveCorner,
            _ if id & !Self::FAILURES == Self::RETRIES => Self::RetryExport(tag),
            _ if id & !Self::FAILURES == Self::DISMISSALS => Self::DismissExport(tag),
            Self::TOOLS.. => Self::Tool(*Tool::ALL.get((id - Self::TOOLS) as usize)?),
            _ => Self::Own(Command::ALL.into_iter().find(|one| *one as u32 == id)?),
        })
    }
}

fn entry(command: Command, icon: Common) -> Entry<Command> {
    Entry::new(command, command.label(), icon)
}

fn ctrl_letter(entry: Entry<Command>, letter: char) -> Entry<Command> {
    entry
        .shortcut(Shortcut::letter(letter).ctrl())
        .shortcut(Shortcut::letter(letter).ctrl().shift())
}

pub fn definitions() -> Table<Command> {
    let mut table = Table::new(
        [
            Entry::print(Command::Print),
            entry(Command::ReadQr, Common::Command(CommandIcon::Select)),
            entry(Command::RetryRecovery, Common::Save),
            entry(
                Command::RotateClockwise,
                Common::Command(CommandIcon::Rotate),
            )
            .shortcut(Shortcut::letter(']').ctrl()),
            entry(
                Command::RotateCounterclockwise,
                Common::Command(CommandIcon::Rotate),
            )
            .shortcut(Shortcut::letter('[').ctrl()),
            entry(Command::ExportJpeg, Common::Save).shortcut(Shortcut::letter('e').ctrl().shift()),
            ctrl_letter(entry(Command::New, Common::New), 'n'),
            ctrl_letter(entry(Command::Open, Common::Open), 'o'),
            entry(Command::Save, Common::Save).shortcut(Shortcut::letter('s').ctrl()),
            entry(Command::SaveAs, Common::Save).shortcut(Shortcut::letter('s').ctrl().shift()),
            ctrl_letter(entry(Command::Paste, Common::Paste), 'v'),
            ctrl_letter(entry(Command::Copy, Common::Copy), 'c'),
            entry(Command::Cut, Common::Cut).shortcut(Shortcut::letter('x').ctrl()),
            entry(Command::Undo, Common::Undo).shortcut(Shortcut::letter('z').ctrl()),
            ctrl_letter(
                entry(Command::Redo, Common::Redo).shortcut(Shortcut::letter('z').ctrl().shift()),
                'y',
            ),
            entry(Command::Crop, Common::Command(CommandIcon::Crop))
                .shortcut(Shortcut::letter('x').ctrl().shift()),
            ctrl_letter(
                entry(Command::Resize, Common::Command(CommandIcon::Resize)),
                'r',
            ),
            ctrl_letter(
                entry(
                    Command::FlipAcross,
                    Common::Command(CommandIcon::FlipAcross),
                ),
                'h',
            ),
            ctrl_letter(
                entry(Command::FlipDown, Common::Command(CommandIcon::FlipDown)),
                'u',
            ),
            entry(Command::Delete, Common::Delete)
                .shortcut(Shortcut::named(Key::Delete))
                .shortcut(Shortcut::named(Key::Backspace)),
            ctrl_letter(
                entry(Command::Pixelate, Common::Command(CommandIcon::Grid)),
                'b',
            ),
            ctrl_letter(
                entry(Command::SelectAll, Common::Command(CommandIcon::Select)),
                'a',
            ),
            entry(Command::Deselect, Common::Close),
            entry(Command::ZoomOut, Common::Minus),
            entry(Command::ZoomIn, Common::Plus),
            entry(Command::ZoomActual, Common::Command(CommandIcon::ZoomIn)),
            entry(Command::ZoomFit, Common::Command(CommandIcon::ZoomOut)),
        ]
        .into_iter()
        .map(|mut entry| {
            let command = entry.action;

            entry.detail = command.hint().to_owned();
            entry.toolbar = Command::BAR.contains(&command);
            entry
        }),
    );
    for entry in seeddesk_app_documents::commands::zoom_commands(true).commands {
        let action = match entry.action {
            seeddesk_app_widgets::zoom_pan::Command::ZoomIn => Command::ZoomIn,
            seeddesk_app_widgets::zoom_pan::Command::ZoomOut => Command::ZoomOut,
            seeddesk_app_widgets::zoom_pan::Command::ActualSize => Command::ZoomActual,
            seeddesk_app_widgets::zoom_pan::Command::Fit => Command::ZoomFit,
        };
        if let Some(command) = table.commands.iter_mut().find(|c| c.action == action) {
            for shortcut in entry.shortcuts {
                if !command.shortcuts.contains(&shortcut) {
                    command.shortcuts.push(shortcut);
                }
            }
        }
    }
    table.commands.sort_by_key(|entry| {
        Command::BAR
            .iter()
            .position(|action| *action == entry.action)
            .unwrap_or(usize::MAX)
    });
    table
}

pub fn table(app: &App) -> Table<Command> {
    let mut table = definitions();
    for c in &mut table.commands {
        c.enabled = app.command_available(c.action);
    }
    table
}

#[cfg(test)]
mod tests {
    use super::*;
    use seeddesk_app_documents::commands::{DOCUMENT_COMMAND_START, PRINT_COMMAND};

    #[test]
    fn every_window_command_is_known_by_a_number_of_its_own_that_reads_back() {
        let failure = 0x1_2345_6789_u64;
        let all: Vec<WindowCommand> = Command::ALL
            .into_iter()
            .map(WindowCommand::Own)
            .chain(Tool::ALL.into_iter().map(WindowCommand::Tool))
            .chain([
                WindowCommand::FilledShapes,
                WindowCommand::SwapColours,
                WindowCommand::Smaller,
                WindowCommand::Larger,
                WindowCommand::Accept,
                WindowCommand::Cancel,
                WindowCommand::RemoveCorner,
                WindowCommand::retry_export(failure),
                WindowCommand::dismiss_export(failure),
                WindowCommand::retry_export(u64::MAX),
                WindowCommand::dismiss_export(u64::MAX),
            ])
            .collect();
        for (index, command) in all.iter().enumerate() {
            let id = command.id();
            assert_eq!(WindowCommand::read(id), Some(*command));
            assert!(all[index + 1..].iter().all(|other| other.id() != id));
            assert!(id < DOCUMENT_COMMAND_START.min(PRINT_COMMAND));
        }
        for unknown in [
            Command::ALL.len() as u32,
            99,
            WindowCommand::TOOLS + Tool::ALL.len() as u32,
            199,
            204,
            303,
            0x3fff_ffff,
            0xc000_0000,
            DOCUMENT_COMMAND_START,
            PRINT_COMMAND,
            u32::MAX,
        ] {
            assert_eq!(WindowCommand::read(unknown), None, "{unknown:#x}");
        }
    }

    #[test]
    fn no_two_commands_of_the_table_answer_the_same_keys() {
        let table = definitions();
        for (index, entry) in table.commands.iter().enumerate() {
            for other in &table.commands[index + 1..] {
                for shortcut in &entry.shortcuts {
                    assert!(
                        !other.shortcuts.contains(shortcut),
                        "{:?} and {:?}",
                        entry.action,
                        other.action
                    );
                }
            }
        }
    }
}
