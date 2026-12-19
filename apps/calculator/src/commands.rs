//! One declaration for command keys and the command sheet.
use crate::app::{App, Key};
use seeddesk_app_drawing::icon::{CommandIcon, Common};
use seeddesk_app_widgets::commands::{Command, Shortcut, Table};
pub fn definitions() -> Table<Key> {
    let mut table = Table::new([
        Command::new(
            Key::Enter,
            crate::locale::text("Record calculation"),
            Common::Save,
        )
        .shortcut(Shortcut::named(seeddesk_app_widgets::keys::Key::Enter)),
        Command::new(
            Key::Escape,
            crate::locale::text("Clear expression"),
            Common::Close,
        )
        .shortcut(Shortcut::named(seeddesk_app_widgets::keys::Key::Escape)),
    ]);
    table.commands.extend(
        seeddesk_app_widgets::commands::zoom_commands(false)
            .map(Key::View)
            .commands,
    );
    use seeddesk_app_widgets::keys::Key as HistoryKey;
    for (key, label, icon) in [
        (
            HistoryKey::Tab,
            crate::locale::text("Focus history"),
            Common::ChevronDown,
        ),
        (
            HistoryKey::Up,
            crate::locale::text("Previous history entry"),
            Common::ChevronUp,
        ),
        (
            HistoryKey::Down,
            crate::locale::text("Next history entry"),
            Common::ChevronDown,
        ),
        (
            HistoryKey::Home,
            crate::locale::text("Newest history entry"),
            Common::TriangleUp,
        ),
        (
            HistoryKey::End,
            crate::locale::text("Oldest history entry"),
            Common::TriangleDown,
        ),
        (
            HistoryKey::PageUp,
            crate::locale::text("Previous history page"),
            Common::TriangleUp,
        ),
        (
            HistoryKey::PageDown,
            crate::locale::text("Next history page"),
            Common::TriangleDown,
        ),
        (
            HistoryKey::Enter,
            crate::locale::text("Recall history entry"),
            Common::ChevronDown,
        ),
        (
            HistoryKey::Escape,
            crate::locale::text("Return to expression"),
            Common::Close,
        ),
    ] {
        table
            .commands
            .push(Command::new(Key::History(key), label, icon).shortcut(Shortcut::named(key)));
    }
    table
}

pub fn id(key: Key) -> u32 {
    match key {
        Key::Enter => 0,
        Key::Escape => 1,
        Key::History(key) => {
            6 + match key {
                seeddesk_app_widgets::keys::Key::Tab => 0,
                seeddesk_app_widgets::keys::Key::Up => 1,
                seeddesk_app_widgets::keys::Key::Down => 2,
                seeddesk_app_widgets::keys::Key::Home => 3,
                seeddesk_app_widgets::keys::Key::End => 4,
                seeddesk_app_widgets::keys::Key::PageUp => 5,
                seeddesk_app_widgets::keys::Key::PageDown => 6,
                seeddesk_app_widgets::keys::Key::Enter => 7,
                _ => 8,
            }
        }
        Key::View(view) => {
            2 + match view {
                seeddesk_app_widgets::zoom_pan::Command::Fit => 0,
                seeddesk_app_widgets::zoom_pan::Command::ActualSize => 1,
                seeddesk_app_widgets::zoom_pan::Command::ZoomIn => 2,
                seeddesk_app_widgets::zoom_pan::Command::ZoomOut => 3,
            }
        }
    }
}

/// Copy the answer the keyboard's line of the list keeps. The window carries
/// it out, because it reaches the clipboard; its number, like the two below,
/// stands clear of every number [`id`] gives a key.
pub const COPY_HISTORY_ANSWER: u32 = 32;
/// Put a worked conversion into the line, its quantity chosen to type over.
pub const CONVERT_EXAMPLE: u32 = 33;
/// Put a worked count of days into the line, its first date chosen to type
/// over.
pub const DAYS_EXAMPLE: u32 = 34;

/// All window commands (app keys, history copy, and example queries); the palette and shortcut
/// sheet are how users discover that the line supports convert and days queries.
pub fn table(app: &App) -> Table<u32> {
    let mut table = app.command_table();
    table.commands.extend([
        // Ctrl+C is the line's own copy until the list has the keys; there it
        // is this, and the window's key routing answers it before the line.
        Command::new(
            COPY_HISTORY_ANSWER,
            crate::locale::text("Copy answer of history entry"),
            Common::Copy,
        )
        .shortcut(Shortcut::letter('c').ctrl())
        .enabled(
            app.history_focus
                && app
                    .history_cursor
                    .is_some_and(|id| id.0 < app.history.len()),
        ),
        Command::new(
            CONVERT_EXAMPLE,
            crate::locale::text("Convert units"),
            Common::ChevronRight,
        )
        .detail(crate::locale::text(
            "convert: 12 in to cm — mm cm m km in ft yd mi, g kg oz lb, s min h",
        )),
        Command::new(
            DAYS_EXAMPLE,
            crate::locale::text("Count days between dates"),
            Common::Command(CommandIcon::Clock),
        )
        .detail(crate::locale::text(
            "days: 2028-02-28 to 2028-03-02 — dates as YYYY-MM-DD, end minus start",
        )),
    ]);
    table
}

/// The worked example a command puts into the line, and the part of it that
/// is selected so that typing replaces it. The words are the line's own
/// grammar, which no language changes.
pub fn example(action: u32) -> Option<(&'static str, std::ops::Range<usize>)> {
    match action {
        CONVERT_EXAMPLE => Some(("convert: 12 in to cm", 9..11)),
        DAYS_EXAMPLE => Some(("days: 2028-02-28 to 2028-03-02", 6..16)),
        _ => None,
    }
}
