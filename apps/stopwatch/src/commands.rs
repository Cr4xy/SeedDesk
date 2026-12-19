//! The clock's actions, with the same labels and availability as its controls.
use super::*;
use seeddesk_app_drawing::icon::{CommandIcon, Common};
use seeddesk_app_widgets::commands::{Command, Shortcut, Table};
/// A countdown's name as a command says it. The clock keeps every name
/// whole; a command list shows how it starts.
fn command_name(name: &str) -> String {
    seeddesk_app_documents::markup::shortened(model::label_of(name), 48)
}
impl App {
    pub fn command_dividers_available(&self) -> bool {
        !self.clock_ringing() && self.laps_divider().is_some()
    }
    pub fn command_table(&self) -> Table<u32> {
        let mut commands: Vec<_> = self
            .controls()
            .into_iter()
            .enumerate()
            .map(|(i, c)| {
                let icon = match c.action {
                    Action::StartStop | Action::Countdown if matches!(c.label, STOP | HOLD) => {
                        Common::Command(CommandIcon::Pause)
                    }
                    Action::StartStop | Action::Countdown => Common::Command(CommandIcon::Play),
                    Action::Lap => Common::Command(CommandIcon::Flag),
                    Action::Reset | Action::Clear => Common::Command(CommandIcon::Stop),
                    Action::Extend | Action::Add => Common::Plus,
                };
                let mut entry = Command::new(i as u32, crate::locale::text(c.label), icon)
                    .enabled(c.enabled)
                    .toolbar();
                if c.primary {
                    entry = entry
                        .shortcut(Shortcut::named(Key::Enter).any_modifiers())
                        .shortcut(Shortcut::letter(' ').any_modifiers());
                }
                if self.tab == Tab::Stopwatch {
                    match c.action {
                        Action::Lap => {
                            entry = entry.shortcut(Shortcut::letter('l').any_modifiers())
                        }
                        Action::Reset => {
                            entry = entry.shortcut(Shortcut::letter('r').any_modifiers())
                        }
                        _ => {}
                    }
                }
                entry
            })
            .collect();
        commands.push(
            Command::new(100, self.tab.other().label(), Common::ChevronRight)
                .shortcut(Shortcut::named(Key::Tab).any_modifiers()),
        );
        commands.extend(crate::desktop::commands(&self.session).commands);
        commands
            .iter_mut()
            .find(|entry| entry.action == 304)
            .unwrap()
            .enabled = self.clock_ringing();
        if self.tab == Tab::Countdown {
            let mut picker = Command::new(
                307,
                crate::locale::text("Choose countdown length"),
                Common::Command(CommandIcon::Clock),
            );
            if self.focus == Some(Focus::Length) {
                picker = picker.shortcut(Shortcut::named(Key::Down).alt().any_modifiers());
            }
            commands.push(picker);
            for (i, (name, _)) in PRESETS.iter().enumerate() {
                commands.push(Command::new(
                    200 + i as u32,
                    crate::locale::message(
                        "Set countdown: {name}",
                        &[("name", crate::locale::text(name))],
                    ),
                    Common::Command(CommandIcon::Clock),
                ));
            }
            for (i, timer) in self.session.countdowns.iter().enumerate() {
                commands.extend([
                    Command::new(
                        1000 + i as u32 * 2,
                        crate::locale::message(
                            "Select countdown: {name}",
                            &[("name", &command_name(&timer.name))],
                        ),
                        Common::Command(CommandIcon::Clock),
                    )
                    .checked(self.picked == i),
                    Command::new(
                        1001 + i as u32 * 2,
                        crate::locale::message(
                            "Remove countdown: {name}",
                            &[("name", &command_name(&timer.name))],
                        ),
                        Common::Delete,
                    ),
                ]);
            }
            // A draft kept after its countdown went away stays reachable
            // here by its own number, however the countdowns move.
            let kept = self.kept_draft_commands();
            if !kept.is_empty() {
                let shown = self.kept_draft_shown();
                for (index, (action, _, name)) in kept.iter().enumerate() {
                    commands.push(
                        Command::new(
                            *action,
                            crate::locale::message(
                                "Show kept draft: {name}",
                                &[("name", &command_name(name))],
                            ),
                            Common::Command(CommandIcon::Clock),
                        )
                        .checked(shown && index == 0),
                    );
                }
                commands.push(
                    Command::new(
                        309,
                        crate::locale::text("Apply kept draft to the selected countdown"),
                        Common::Command(CommandIcon::Check),
                    )
                    .enabled(shown && self.fields_target_live()),
                );
                commands.push(
                    Command::new(
                        310,
                        crate::locale::text("Discard kept draft"),
                        Common::Delete,
                    )
                    .enabled(shown),
                );
            }
        }
        let mut context = Vec::new();
        match self.focus {
            Some(Focus::Length) => {
                context.push(
                    Command::new(
                        306,
                        crate::locale::text("Finish length and switch tab"),
                        Common::ChevronRight,
                    )
                    .shortcut(Shortcut::named(Key::Tab).any_modifiers()),
                );
                context.push(
                    Command::new(
                        300,
                        crate::locale::text("Start countdown with this length"),
                        Common::Command(seeddesk_app_drawing::icon::CommandIcon::Play),
                    )
                    .shortcut(Shortcut::named(Key::Enter).any_modifiers()),
                );
                context.push(
                    Command::new(
                        302,
                        crate::locale::text("Restore countdown length"),
                        Common::Close,
                    )
                    .shortcut(Shortcut::named(Key::Escape).any_modifiers()),
                );
            }
            Some(Focus::Name) => {
                context.push(
                    Command::new(
                        305,
                        crate::locale::text("Edit countdown length"),
                        Common::Command(seeddesk_app_drawing::icon::CommandIcon::Clock),
                    )
                    .shortcut(Shortcut::named(Key::Tab).any_modifiers()),
                );
                context.push(
                    Command::new(
                        301,
                        crate::locale::text("Finish renaming countdown"),
                        Common::Command(seeddesk_app_drawing::icon::CommandIcon::Check),
                    )
                    .shortcut(Shortcut::named(Key::Enter).any_modifiers())
                    .shortcut(Shortcut::named(Key::Escape).any_modifiers()),
                );
            }
            None => {
                context.push(
                    Command::new(
                        303,
                        crate::locale::text("Clear status message"),
                        Common::Close,
                    )
                    .shortcut(Shortcut::named(Key::Escape).any_modifiers()),
                );
            }
        }
        if self.focus.is_some() {
            for c in &mut commands {
                c.enabled = c.action == 307;
            }
        }
        context.extend(commands);
        if self.clock_ringing() {
            for c in &mut context {
                c.enabled = c.action == 101;
            }
            context
                .iter_mut()
                .find(|entry| entry.action == 304)
                .unwrap()
                .enabled = true;
        }
        if self.picker_layout().is_some() {
            for entry in &mut context {
                entry.enabled = false;
                entry.shortcuts.clear();
            }
        }
        if !self.clock_controls_ready() {
            for entry in &mut context {
                if matches!(entry.action, 100..=111)
                    || (200..300).contains(&entry.action)
                    || ((1001..super::view::KEPT_DRAFT_COMMANDS).contains(&entry.action)
                        && entry.action % 2 == 1)
                {
                    entry.enabled = false;
                }
            }
            for entry in &mut context {
                if entry.action == 300 {
                    entry.enabled = false;
                }
            }
        }
        context.push(
            Command::new(
                308,
                crate::locale::text("Retry clock save"),
                Common::Command(CommandIcon::Refresh),
            )
            .enabled(self.retry_available()),
        );
        Table::new(context)
    }
    pub fn run_table_command(&mut self, action: u32) -> bool {
        if !self.command_table().get(action).is_some_and(|c| c.enabled) {
            return false;
        }
        match action {
            308 => self.retry_clock(),
            307 => self.open_picker(),
            300 => {
                self.focus = None;
                self.start_countdown()
            }
            301 => {
                self.blur();
                true
            }
            302 => {
                self.focus = None;
                self.field
                    .set(format::editable_duration(self.picked_timer().length()));
                true
            }
            303 => self.said.clear(),
            304 => self.hushed(),
            305 => {
                self.blur();
                self.focus = Some(Focus::Length);
                self.field.select_all();
                true
            }
            306 => {
                self.focus = None;
                self.show(self.tab.other());
                true
            }
            100 => self.show(self.tab.other()),
            101 => self.toggle_chime(),
            200..=205 => self.run_countdown(PRESETS[(action - 200) as usize].1),
            309 => self.apply_kept_draft(),
            310 => self.discard_kept_draft(),
            id if id >= super::view::KEPT_DRAFT_COMMANDS => self
                .kept_draft_commands()
                .into_iter()
                .find(|(action, _, _)| *action == id)
                .is_some_and(|(_, key, _)| self.show_kept_draft(key)),
            id if id >= 1000 => {
                let index = ((id - 1000) / 2) as usize;
                if (id - 1000) % 2 == 0 {
                    self.pick(index)
                } else {
                    self.remove_countdown(index)
                }
            }
            _ => self
                .controls()
                .get(action as usize)
                .copied()
                .is_some_and(|c| self.act(c.action)),
        }
    }
}
