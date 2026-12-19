//! Window host integration of shared command tables.
pub use seeddesk_app_widgets::commands::*;
pub(crate) fn for_window<A: crate::shell::Application>(
    app: &A,
    window: crate::shell::WindowId,
) -> Table<u32> {
    let mut table = app.commands(window);
    if !table.commands.is_empty() || app.about().is_some() {
        table.commands.extend(window_entries().commands);
    }
    if app.about().is_some() {
        for entry in [
            Command::help(WINDOW_COMMAND_START + 2),
            Command::about(WINDOW_COMMAND_START + 3),
        ] {
            if !table.commands.iter().any(|c| c.window == entry.window) {
                table.commands.push(entry);
            }
        }
    }
    table
}

#[cfg(test)]
mod window_tests;

pub(crate) mod inventory;
