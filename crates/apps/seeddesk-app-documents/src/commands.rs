//! Document and print command integration.
pub use seeddesk_app_widgets::commands::*;
/// Only the standing document panel or question may run while it is modal.
pub fn document<T: Clone>(mut table: Table<u32>, flow: &crate::document::Flow<T>) -> Table<u32> {
    if flow.standing() {
        for entry in &mut table.commands {
            entry.enabled = false;
        }
        let mut current = flow.commands().commands;
        current.append(&mut table.commands);
        table.commands = current;
    }
    table
}

#[cfg(feature = "printing")]
pub fn printing(mut table: Table<u32>, flow: &crate::printing::Flow) -> Table<u32> {
    if !table
        .commands
        .iter()
        .any(|c| c.window == Some(WindowAction::Print))
    {
        table.commands.push(Command::print(PRINT_COMMAND));
    }
    if flow.active() {
        for entry in &mut table.commands {
            entry.enabled = false;
        }
        let mut current = flow.commands().commands;
        current.append(&mut table.commands);
        table.commands = current;
    }
    table
}

#[cfg(test)]
#[path = "commands_tests.rs"]
mod tests;
