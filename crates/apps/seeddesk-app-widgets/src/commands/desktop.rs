//! Desktop menus use the same declarations as the app window.
use super::Table;
use seeddesk_app_ui::menu::MenuEntry;

impl<A: Copy + PartialEq> Table<A> {
    /// Retain the desktop's event IDs while reading all visible state from commands.
    pub fn tray_menu(&self, actions: impl IntoIterator<Item = (i32, A)>) -> Vec<MenuEntry> {
        actions
            .into_iter()
            .filter_map(|(id, action)| {
                self.get(action).map(|command| MenuEntry {
                    id,
                    label: command.name.clone(),
                    enabled: command.enabled,
                    checked: command.check_box.then_some(command.checked),
                    children: Vec::new(),
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{commands::Command, icon::Common};

    #[test]
    fn desktop_menus_follow_live_names_availability_and_both_toggle_states() {
        let mut toggle = Command::new('c', "Chime on", Common::Grip);
        toggle.check_box = true;
        let mut table = Table::new([
            Command::new('r', "Refresh", Common::Redo).enabled(false),
            toggle,
        ]);
        let menu = table.tray_menu([(71, 'r'), (9, 'c'), (3, 'x')]);
        assert_eq!(menu.len(), 2);
        assert_eq!(
            (
                menu[0].id,
                menu[0].label.as_str(),
                menu[0].enabled,
                menu[0].checked
            ),
            (71, "Refresh", false, None)
        );
        assert_eq!(menu[1].checked, Some(false));
        table.commands[0].name = "Refresh again".into();
        table.commands[0].enabled = true;
        table.commands[1].checked = true;
        let menu = table.tray_menu([(71, 'r'), (9, 'c')]);
        assert_eq!(menu[0].label, "Refresh again");
        assert!(menu[0].enabled);
        assert_eq!(menu[1].checked, Some(true));
    }
}
