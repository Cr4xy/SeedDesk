//! The command table: menus, keys, buttons and the shell read these entries.
use crate::app::{App, Command};
use seeddesk_app_documents::commands::{Command as Entry, Shortcut, Table};
use seeddesk_app_drawing::icon::{CommandIcon, Common};
use seeddesk_app_widgets::keys::Key;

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
            ),
            entry(
                Command::RotateCounterclockwise,
                Common::Command(CommandIcon::Rotate),
            ),
            entry(Command::ExportJpeg, Common::Save),
            ctrl_letter(entry(Command::New, Common::New), 'n'),
            ctrl_letter(entry(Command::Open, Common::Open), 'o'),
            entry(Command::Save, Common::Save).shortcut(Shortcut::letter('s').ctrl()),
            entry(Command::SaveAs, Common::Save).shortcut(Shortcut::letter('s').ctrl().shift()),
            ctrl_letter(entry(Command::Paste, Common::Paste), 'v'),
            ctrl_letter(entry(Command::Copy, Common::Copy), 'c'),
            ctrl_letter(entry(Command::Cut, Common::Cut), 'x'),
            entry(Command::Undo, Common::Undo).shortcut(Shortcut::letter('z').ctrl()),
            ctrl_letter(
                entry(Command::Redo, Common::Redo).shortcut(Shortcut::letter('z').ctrl().shift()),
                'y',
            ),
            entry(Command::Crop, Common::Command(CommandIcon::Crop))
                .shortcut(Shortcut::named(Key::Enter)),
            ctrl_letter(
                entry(Command::Resize, Common::Command(CommandIcon::Move)),
                'r',
            ),
            ctrl_letter(
                entry(Command::FlipAcross, Common::Command(CommandIcon::Rotate)),
                'h',
            ),
            ctrl_letter(
                entry(Command::FlipDown, Common::Command(CommandIcon::Rotate)),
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
