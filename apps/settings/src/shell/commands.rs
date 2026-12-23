//! The settings window and current page publish one command table.
use super::history::Way;
use super::*;
use crate::localization::text as t;
use seeddesk_app_drawing::icon::Common;
use seeddesk_app_widgets::commands::{Command, KeyName, Shortcut, Table};
impl Shell {
    pub fn key_before_commands(
        &mut self,
        input: &mut Input,
        key: &seeddesk_app_window::shell::Key<'_>,
    ) -> bool {
        !self.leaving.asking()
            && self.keyboard
            && self.focus == Focus::Page
            && self
                .current()
                .is_some_and(|page| page.key_before_commands(input, key))
    }
    pub fn command_table(&self) -> Table<u32> {
        let _appearance = self.decision_appearance();
        if let Some(q) = self.leaving.question() {
            return q.commands().map(|i| i as u32);
        }
        let mut table = Table::new([
            Command::new(1, t("Find a setting"), Common::Search)
                .shortcut(Shortcut::letter('f').ctrl()),
            Command::new(5, t("Back"), Common::ChevronLeft)
                .shortcut(Shortcut::named(keys::Key::Left).alt())
                .enabled(self.history.reaches(Way::Back)),
            Command::new(6, t("Forward"), Common::ChevronRight)
                .shortcut(Shortcut::named(keys::Key::Right).alt())
                .enabled(self.history.reaches(Way::Forward)),
            Command::new(2, t("Previous page"), Common::ChevronUp)
                .shortcut(Shortcut::named(keys::Key::PageUp).ctrl()),
            Command::new(3, t("Next page"), Common::ChevronDown)
                .shortcut(Shortcut::named(keys::Key::PageDown).ctrl()),
            Command::new(4, t("Adjust split panes"), Common::Grip)
                .shortcut(Shortcut::function(8).any_modifiers()),
        ]);
        table.commands.extend(PageId::ALL.map(|id| {
            let entry = entry(id);
            Command::new(100 + id as u32, entry.display_title(), Common::Open)
                .group(entry.group.label())
                .detail(entry.display_summary())
        }));
        if let Some(page) = self.current_ref() {
            let mut page_commands = page.commands();
            // A page number the offset cannot carry is left out, never wrapped
            // onto another command.
            page_commands
                .commands
                .retain(|command| command.action.checked_add(1000).is_some());
            let mut commands = page_commands.map(|action| 1000 + action).commands;
            if self.focus == Focus::Search {
                for command in &mut commands {
                    command.shortcuts = command
                        .shortcuts
                        .iter()
                        .flat_map(|shortcut| {
                            // Split wildcard modifiers so keys unused by search still
                            // reach the page, while the field keeps its editing keys.
                            (0..16).filter_map(move |bits| {
                                let exact = Shortcut {
                                    control: bits & 1 != 0,
                                    shift: bits & 2 != 0,
                                    alt: bits & 4 != 0,
                                    logo: bits & 8 != 0,
                                    any_modifiers: false,
                                    ..*shortcut
                                };
                                let symbol = match exact.key {
                                    KeyName::Letter(c) => {
                                        smithay_client_toolkit::seat::keyboard::Keysym::from_char(c)
                                            .raw()
                                    }
                                    KeyName::Named(key) => key.keysym(None),
                                    KeyName::Function(n) => 0xffbd + u32::from(n),
                                };
                                let modifiers = seeddesk_ui::TextFieldModifiers {
                                    control: exact.control,
                                    shift: exact.shift,
                                    alt: exact.alt,
                                    logo: exact.logo,
                                };
                                let text = match exact.key {
                                    KeyName::Letter(c) => Some(c.to_string()),
                                    KeyName::Named(keys::Key::Space) => Some(" ".into()),
                                    KeyName::Named(keys::Key::Plus) => Some("+".into()),
                                    KeyName::Named(keys::Key::Minus) => Some("-".into()),
                                    _ => None,
                                };
                                let press =
                                    keys::KeyPress::read(symbol, text.as_deref(), modifiers);
                                (shortcut.matches(&press, symbol) && !search_uses(&press, symbol))
                                    .then_some(exact)
                            })
                        })
                        .collect();
                }
            }
            table.commands.extend(commands);
        }
        table
    }
    pub fn run_table_command(&mut self, input: &mut Input, open: Opener<'_>, action: u32) -> bool {
        if self.leaving.asking() {
            let _appearance = self.decision_appearance();
            return self.close_command(input, action);
        }
        if !self.command_table().get(action).is_some_and(|c| c.enabled) {
            return false;
        }
        match action {
            1 => {
                self.focus_on(Focus::Search, input);
                self.search.select_all();
                true
            }
            2 => self.step_page(-1, input, open),
            3 => self.step_page(1, input, open),
            4 => self.hand_divider_keys(input),
            5 => self.travel(Way::Back, input, open),
            6 => self.travel(Way::Forward, input, open),
            100..1000 => match PageId::ALL.get((action - 100) as usize) {
                Some(id) => self.select(*id, input, open),
                None => false,
            },
            1000.. => {
                let _appearance = self.decision_appearance();
                self.current()
                    .is_some_and(|p| p.command(input, action - 1000))
            }
            _ => false,
        }
    }
}

/// Search owns typing, editing and result navigation only while it has keys.
pub(super) fn search_uses(press: &keys::KeyPress, symbol: u32) -> bool {
    use keys::Key;
    let m = press.modifiers;
    matches!(
        press.named,
        Some(Key::Up | Key::Down | Key::PageUp | Key::PageDown | Key::Enter | Key::Escape)
    ) || (press.named == Some(Key::Tab) && !m.control && !m.alt && !m.logo)
        || (!m.alt && !m.logo && seeddesk_app_widgets::field_input::key(symbol, m).is_some())
        || (!m.control
            && !m.alt
            && !m.logo
            && press
                .text
                .as_deref()
                .is_some_and(|text| text.chars().any(|c| !c.is_control())))
}
