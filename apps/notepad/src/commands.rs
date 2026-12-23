//! The command table: menus, keys, buttons and the shell read these entries.
use crate::app::{App, Command};
use crate::messages::text;
use seeddesk_app_documents::commands::{Command as Entry, Shortcut, Table};
use seeddesk_app_drawing::icon::{CommandIcon, Common};
use seeddesk_app_widgets::keys::Key;

pub fn table(app: &App) -> Table<Command> {
    let entry = |command: Command, icon| Entry::new(command, command.label(), icon);
    let mut table = Table::new(
        [
            Entry::help(Command::Help),
            entry(Command::SideBySide,Common::Command(CommandIcon::Previews)),
            entry(Command::Wipe,Common::Grip),
            entry(Command::Blend,Common::Command(CommandIcon::Gradient)),
            entry(Command::Difference,Common::Command(CommandIcon::Glow)),
            entry(Command::PreviousRegion,Common::ChevronUp).shortcut(Shortcut::function(7).shift()),
            entry(Command::NextRegion,Common::ChevronDown).shortcut(Shortcut::function(7)),
            entry(Command::PictureBackground,Common::Command(CommandIcon::Grid)),
            entry(Command::FitPicture,Common::Command(CommandIcon::ZoomOut)),
            entry(Command::ActualPixels,Common::Command(CommandIcon::ZoomIn)),

            entry(Command::PreviousDiffPart, Common::ChevronLeft),
            entry(Command::NextDiffPart, Common::ChevronRight),
            entry(Command::PreviousDifference, Common::ChevronUp)
                .shortcut(Shortcut::function(7).shift()),
            entry(Command::NextDifference, Common::ChevronDown).shortcut(Shortcut::function(7)),
            entry(Command::ShowMoreLines, Common::Plus)
                .detail(text("Show unchanged lines above and below this change")),
            entry(Command::ShowWholeFile, Common::ChevronDown)
                .detail(text("Show every unchanged line of this file")),
            entry(Command::OpenVersion, Common::Open)
                .detail(text("Open this version of the file on its own, at this line")),
            entry(Command::CheckSpellingFile, Common::Search),
            entry(Command::CheckSpellingSelection, Common::Search),
            entry(Command::Reload, Common::Redo).shortcut(Shortcut::letter('r').ctrl()),
            entry(Command::Open, Common::Open)
                .shortcut(Shortcut::letter('o').ctrl())
                .shortcut(Shortcut::letter('o').ctrl().shift()),
            entry(Command::Save, Common::Save).shortcut(Shortcut::letter('s').ctrl()),
            entry(Command::SaveAs, Common::Save).shortcut(Shortcut::letter('s').ctrl().shift()),
            Entry::print(Command::Print),
            entry(Command::ClearRecentFiles, Common::Close)
                .detail(text("Forget file suggestions only; keep every document")),
            entry(Command::DeleteLocalNote, Common::Close)
                .detail(text("Delete this saved Notepad file after confirmation")),
            entry(Command::CancelLocalNoteDeletion, Common::Close),
            entry(Command::ShowDifferences, Common::Grip),
            entry(Command::CompareWithLeft, Common::Grip),
            entry(Command::CompareWithRight, Common::Grip),
            entry(Command::CancelComparison, Common::Close),
            entry(Command::FocusReference, Common::ChevronLeft)
                .shortcut(Shortcut::named(Key::F6)),
            entry(Command::FocusDraft, Common::ChevronRight)
                .shortcut(Shortcut::named(Key::F6).shift()),
            entry(Command::Rename, Common::Grip).shortcut(Shortcut::named(Key::F2)),
            entry(Command::NewTab, Common::New).shortcut(Shortcut::letter('t').ctrl()),
            entry(Command::ReopenClosedTab, Common::Undo)
                .shortcut(Shortcut::letter('t').ctrl().shift())
                .detail(text("Open the file or saved note closed last again")),
            entry(Command::CloseTab, Common::Close)
                .shortcut(Shortcut::letter('w').ctrl())
                .shortcut(Shortcut::letter('w').ctrl().shift()),
            entry(Command::CloseOtherTabs, Common::Close),
            entry(Command::CloseTabsToRight, Common::Close),
            entry(Command::CopyPath, Common::Copy),
            entry(Command::NextTab, Common::ChevronRight)
                .shortcut(Shortcut::named(Key::Tab).ctrl())
                .shortcut(Shortcut::named(Key::PageDown).ctrl())
                .shortcut(Shortcut::named(Key::PageDown).ctrl().shift()),
            entry(Command::PreviousTab, Common::ChevronLeft)
                .shortcut(Shortcut::named(Key::Tab).ctrl().shift())
                .shortcut(Shortcut::named(Key::PageUp).ctrl())
                .shortcut(Shortcut::named(Key::PageUp).ctrl().shift()),
            entry(Command::NewWindow, Common::New)
                .shortcut(Shortcut::letter('n').ctrl())
                .shortcut(Shortcut::letter('n').ctrl().shift()),
            entry(Command::Undo, Common::Undo).shortcut(Shortcut::letter('z').ctrl()),
            entry(Command::Redo, Common::Redo)
                .shortcut(Shortcut::letter('z').ctrl().shift())
                .shortcut(Shortcut::letter('y').ctrl())
                .shortcut(Shortcut::letter('y').ctrl().shift()),
            entry(Command::Copy, Common::Copy)
                .shortcut(Shortcut::letter('c').ctrl())
                .shortcut(Shortcut::letter('c').ctrl().shift()),
            entry(Command::Cut, Common::Cut)
                .shortcut(Shortcut::letter('x').ctrl())
                .shortcut(Shortcut::letter('x').ctrl().shift()),
            entry(Command::Paste, Common::Paste)
                .shortcut(Shortcut::letter('v').ctrl())
                .shortcut(Shortcut::letter('v').ctrl().shift()),
            entry(Command::SelectAll, Common::Command(CommandIcon::Select))
                .shortcut(Shortcut::letter('a').ctrl())
                .shortcut(Shortcut::letter('a').ctrl().shift()),
            entry(Command::Find, Common::Search)
                .shortcut(Shortcut::letter('f').ctrl())
                .shortcut(Shortcut::letter('f').ctrl().shift()),
            entry(Command::FindNext, Common::Grip).shortcut(Shortcut::letter('g').ctrl()),
            entry(Command::FindPrevious, Common::Grip)
                .shortcut(Shortcut::letter('g').ctrl().shift()),
            entry(Command::GoToLine, Common::ChevronRight)
                .shortcut(Shortcut::letter('l').ctrl())
                .detail(text("Move the caret to a line, or to a line and a column")),
            entry(Command::ToggleWrap, Common::Command(CommandIcon::Text)),
            entry(Command::RenderMarkdown, Common::Command(CommandIcon::Text))
                .shortcut(Shortcut::letter('m').ctrl().shift()),
            entry(Command::ChooseSyntax, Common::Command(CommandIcon::List)).detail(text(
                "Colour this text as another language, or let Notepad tell which it is",
            )),
            // Where each text command works is in its own name: the whole
            // file, or the selection, never one standing in for the other.
            entry(Command::ReplaceInFile, Common::Search)
                .shortcut(Shortcut::letter('h').ctrl())
                .detail(text("Replace what Find looks for everywhere in this file")),
            entry(Command::ReplaceInSelection, Common::Search)
                .detail(text("Replace what Find looks for only inside the selection")),
            entry(Command::IndentLines, Common::ChevronRight)
                .shortcut(Shortcut::letter(']').ctrl())
                .detail(text("Put a tab before every line the selection or a caret is on")),
            entry(Command::UnindentLines, Common::ChevronLeft)
                .shortcut(Shortcut::letter('[').ctrl())
                .detail(text(
                    "Take one tab, or up to four spaces, from the start of every line the selection or a caret is on",
                )),
            // German keyboards have / only with Shift, which is the window's key for its list of
            // shortcuts; # stands on a key of its own there.
            entry(Command::ToggleLineComment, Common::Command(CommandIcon::Text))
                .shortcut(Shortcut::letter('/').ctrl())
                .shortcut(Shortcut::letter('#').ctrl())
                .detail(text(
                    "Turn the lines a caret or the selection is on into comments, or back",
                )),
            entry(Command::DuplicateLines, Common::Copy)
                .shortcut(Shortcut::letter('d').ctrl().shift())
                .detail(text("Copy the selection, or the line of every caret, below itself")),
            entry(Command::DeleteLines, Common::Close)
                .shortcut(Shortcut::letter('k').ctrl().shift())
                .detail(text("Delete every line a caret or the selection is on")),
            entry(Command::MoveLinesUp, Common::ChevronUp)
                .shortcut(Shortcut::named(Key::Up).alt()),
            entry(Command::MoveLinesDown, Common::ChevronDown)
                .shortcut(Shortcut::named(Key::Down).alt()),
            entry(Command::SelectNextOccurrence, Common::Command(CommandIcon::Select))
                .shortcut(Shortcut::letter('d').ctrl())
                .detail(text(
                    "Select the word at the caret, then each further place it stands",
                )),
            entry(Command::AddCaretAbove, Common::ChevronUp)
                .shortcut(Shortcut::named(Key::Up).ctrl().alt()),
            entry(Command::AddCaretBelow, Common::ChevronDown)
                .shortcut(Shortcut::named(Key::Down).ctrl().alt()),
            entry(Command::SortLines, Common::Command(CommandIcon::List)).detail(text(
                "Sort the selected lines exactly by their characters and keep one of each",
            )),
            entry(Command::CountWordsInFile, Common::Command(CommandIcon::Text)).detail(text(
                "Count the runs of characters between spaces and line breaks in this file",
            )),
            entry(
                Command::CountWordsInSelection,
                Common::Command(CommandIcon::Text),
            )
            .detail(text(
                "Count the runs of characters between spaces and line breaks in the selection",
            )),
            entry(Command::CancelTextOperation, Common::Close),
        ]
        .into_iter()
        .chain(zoom_commands())
        .filter(|entry| if let Some(view)=app.picture(){view.offers(entry.action)}else{!entry.action.picture_only()})
        .filter(|entry| !app.viewer() || entry.action.allowed_in_viewer())
        .map(|mut entry| {
            let command = entry.action;
            let asked = match command {
                Command::Find => Some(seeddesk_app_widgets::find_bar::Asked::Open),
                Command::FindNext => Some(seeddesk_app_widgets::find_bar::Asked::Step(
                    seeddesk_app_widgets::find_bar::Toward::Later,
                )),
                Command::FindPrevious => Some(seeddesk_app_widgets::find_bar::Asked::Step(
                    seeddesk_app_widgets::find_bar::Toward::Earlier,
                )),
                _ => None,
            };
            if let Some(asked) = asked {
                if let Some(find) =
                    seeddesk_app_documents::commands::find_commands(&app.find, text("Find"))
                        .get(asked)
                {
                    entry.icon = find.icon;
                    for shortcut in &find.shortcuts {
                        if !entry.shortcuts.contains(shortcut) {
                            entry.shortcuts.push(*shortcut);
                        }
                    }
                }
            }
            entry.enabled = app.command_available(command);
            entry.toolbar = app.command_on_toolbar(command);
            entry.check_box = command.is_checkbox();
            entry.checked = match command {
                Command::ToggleWrap => app.wrap,
                Command::RenderMarkdown => app.active_tab().is_some_and(|tab| tab.render_markdown),
                _ => app.picture().is_some_and(|view|view.checked(command)),
            };
            entry
        }),
    );
    let order = app.toolbar_commands();
    table.commands.sort_by_key(|entry| {
        order
            .iter()
            .position(|command| *command == entry.action)
            .unwrap_or(usize::MAX)
    });
    table
}

/// The text's zoom on the keys every window zooms with. A picture has its own.
fn zoom_commands() -> impl Iterator<Item = Entry<Command>> {
    use seeddesk_app_widgets::zoom_pan;
    seeddesk_app_documents::commands::zoom_commands(false)
        .commands
        .into_iter()
        .filter_map(|shared| {
            let command = match shared.action {
                zoom_pan::Command::ZoomIn => Command::ZoomIn,
                zoom_pan::Command::ZoomOut => Command::ZoomOut,
                zoom_pan::Command::ActualSize => Command::ResetZoom,
                _ => return None,
            };
            let mut entry = Entry::new(command, command.label(), shared.icon);
            entry.shortcuts = shared.shortcuts;
            Some(entry)
        })
}
