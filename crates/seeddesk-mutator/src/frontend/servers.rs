//! Servers Settings page: reads records and gate-runner state on a background thread and saves
//! edits via the filesystem worker so neither ever blocks the window thread.

use super::*;
use crate::gate_runners::{self, ListedServer, Locations, ServerList, ServerRow, ServersReading};
use crate::ServerControl;

/// How often the open page reads everything again: the service publishes a
/// server's progress every few seconds while it copies or checks.
const SERVERS_REFRESH_INTERVAL: Duration = Duration::from_secs(2);

impl Mutator {
    fn gate_runner_locations(&self) -> Option<Locations> {
        Locations::of_this_user(&self.chat_store.shared_state_directory)
    }

    pub(super) fn servers_settings_poll_needed(&self, now: Instant) -> bool {
        if let Some(receiver) = &self.servers_read {
            return receiver.is_ready();
        }
        if !self.settings_open || self.settings.page != SettingsPage::Servers {
            return false;
        }
        if self.settings.servers.waiting.is_some() && !self.pointer_on_servers() {
            return true;
        }
        let panel = &self.settings.servers;
        panel.edits_started == panel.edits_finished && now >= self.next_servers_read
    }

    /// Take any arrived reading and start the next while open, one at a time because unresponsive
    /// service calls block up to a couple of seconds.
    /// Never start a reading while a user edit is saving so an older list never overwrites what the
    /// window already shows.
    pub(crate) fn poll_servers_settings(&mut self) {
        if let Some(receiver) = &self.servers_read {
            match receiver.try_recv() {
                Ok((epoch, reading)) => {
                    self.servers_read = None;
                    self.adopt_servers_reading(reading, epoch);
                }
                Err(mpsc::TryRecvError::Empty) => return,
                Err(mpsc::TryRecvError::Disconnected) => self.servers_read = None,
            }
        }
        if !self.settings_open || self.settings.page != SettingsPage::Servers {
            return;
        }
        // A change to the rows the pointer held off applies once it has left.
        if self.settings.servers.waiting.is_some() && !self.pointer_on_servers() {
            if let Some((reading, epoch)) = self.settings.servers.waiting.take() {
                self.adopt_servers_reading(reading, epoch);
            }
        }
        let panel = &self.settings.servers;
        if panel.edits_started != panel.edits_finished {
            return;
        }
        let epoch = panel.edits_started;
        let now = seeddesk_core::clock::behaviour();
        if now < self.next_servers_read {
            return;
        }
        self.next_servers_read = now + SERVERS_REFRESH_INTERVAL;
        let Some(locations) = self.gate_runner_locations() else {
            self.adopt_servers_reading(
                ServersReading {
                    rows: Vec::new(),
                    list_error: Some(
                        "SeedDesk cannot tell where your settings are kept: HOME is not set."
                            .to_owned(),
                    ),
                },
                epoch,
            );
            return;
        };
        let (sender, receiver) = mpsc::sync_channel(1);
        let spawned = thread::Builder::new()
            .name("mutator-gate-runner-servers".to_owned())
            .spawn(move || {
                let _ = sender.send((epoch, gate_runners::read_servers(&locations)));
            });
        if spawned.is_ok() {
            self.servers_read = Some(receiver);
        }
    }

    #[cfg(test)]
    pub(crate) fn finish_servers_read(&mut self) {
        if let Some(receiver) = self.servers_read.take() {
            if let Ok((epoch, reading)) = receiver.recv() {
                self.adopt_servers_reading(reading, epoch);
            }
        }
    }

    pub(super) fn refresh_servers_settings(&mut self) {
        self.next_servers_read = seeddesk_core::clock::behaviour();
    }

    fn pointer_on_servers(&self) -> bool {
        let Some((x, y)) = self.pointer_position else {
            return false;
        };
        let width = i32::try_from(self.width).unwrap_or(i32::MAX);
        let height = i32::try_from(self.content_page_height()).unwrap_or(i32::MAX);
        crate::servers_layout(
            self.sidebar_width,
            width,
            height,
            self.settings_page_top().max(self.content_top()),
            &self.settings.servers,
        )
        .viewport
        .contains(x, y)
    }

    /// Adopt a reading only if its edit epoch still matches (otherwise re-read).
    /// Server records update immediately, while control-changing additions, removals, or
    /// command-box changes wait if the pointer is over the rows so nothing shifts under it.
    fn adopt_servers_reading(&mut self, reading: ServersReading, epoch: u64) {
        if epoch != self.settings.servers.edits_started {
            self.refresh_servers_settings();
            return;
        }
        let targets = |reading: &ServersReading| {
            (
                reading.list_error.is_some(),
                reading
                    .rows
                    .iter()
                    .map(|row| (row.listed.clone(), crate::root_command(row).is_some()))
                    .collect::<Vec<_>>(),
            )
        };
        let panel = &self.settings.servers;
        let unchanged = panel.reading.as_ref() == Some(&reading);
        let moves = panel
            .reading
            .as_ref()
            .is_some_and(|current| targets(current) != targets(&reading));
        if moves && self.pointer_on_servers() {
            // The controls stay; what is known of each server still updates
            // where that brings no command box and takes none away.
            let panel = &mut self.settings.servers;
            if let Some(current) = &mut panel.reading {
                for row in &mut current.rows {
                    let Some(fresh) = reading.rows.iter().find(|fresh| fresh.listed == row.listed)
                    else {
                        continue;
                    };
                    row.readiness = fresh.readiness.clone();
                    if crate::root_command(fresh).is_some() == crate::root_command(row).is_some() {
                        row.details = fresh.details.clone();
                    }
                }
            }
            panel.waiting = Some((reading, epoch));
            self.frames.invalidate();
            return;
        }
        let panel = &mut self.settings.servers;
        panel.waiting = None;
        if !unchanged {
            panel.reading = Some(reading);
            let still = panel.selected_command.as_deref().is_some_and(|alias| {
                panel
                    .rows()
                    .iter()
                    .any(|row| row.listed.alias == alias && crate::root_command(row).is_some())
            });
            if !still {
                panel.selected_command = None;
            }
            self.clamp_servers_scroll();
            self.frames.invalidate();
        }
    }

    /// Queue a user edit through the ordered filesystem worker; the UI keeps optimistic choices
    /// until the newest edit finishes saving.
    fn change_servers(
        &mut self,
        change: impl FnOnce(&Locations) -> Result<ServerList> + Send + 'static,
        clear_field: bool,
    ) {
        let Some(locations) = self.gate_runner_locations() else {
            self.settings.error = Some(crate::ui::view::panels_localization::notice(
                "field.error.011",
                &[],
                None,
            ));
            self.frames.invalidate();
            return;
        };
        let original = self.settings.servers.alias_editor.text().to_owned();
        let panel = &mut self.settings.servers;
        panel.edits_started += 1;
        // A reading held for the pointer began before this edit.
        panel.waiting = None;
        let edit = panel.edits_started;
        let queued = self.filesystem(
            "gate-runner-servers".to_owned(),
            crate::frontend::filesystem::ProgressLabel::navigation(
                "progress.Saving the server list…",
            ),
            move || -> Result<ServerList> {
                let saved = change(&locations)?;
                let _ = seeddesk_workflow::sdscheduler_ipc::reload(
                    &locations.socket,
                    gate_runners::SERVICE_WAIT,
                );
                Ok(saved)
            },
            move |window, result| {
                window.settings.servers.edits_finished += 1;
                window.refresh_servers_settings();
                window.frames.invalidate();
                match result {
                    Ok(_) if edit != window.settings.servers.edits_started => {}
                    Ok(listed) => window.show_saved_servers(listed, clear_field, &original),
                    Err(error) => window.settings.error = Some((format!("{error:#}")).into()),
                }
            },
        );
        if !matches!(queued, Ok(true)) {
            // Nothing was queued, so nothing will finish, and what the press
            // already showed is put right by the next reading.
            self.settings.servers.edits_finished += 1;
            self.refresh_servers_settings();
        }
        self.disk_error(queued);
    }

    fn show_saved_servers(&mut self, listed: ServerList, clear_field: bool, original: &str) {
        let panel = &mut self.settings.servers;
        let previous: Vec<ServerRow> = panel.rows().to_vec();
        let rows = listed
            .servers
            .into_iter()
            .map(
                |listed| match previous.iter().find(|row| row.listed.alias == listed.alias) {
                    Some(row) => ServerRow {
                        listed,
                        ..row.clone()
                    },
                    None => ServerRow {
                        listed,
                        readiness: None,
                        details: gate_runners::DetailsAnswer::NotYet,
                    },
                },
            )
            .collect();
        panel.reading = Some(ServersReading {
            rows,
            list_error: None,
        });
        panel.waiting = None;
        if clear_field && panel.alias_editor.text() == original {
            panel.alias_editor = Editor::default();
        }
        self.settings.error = None;
        self.clamp_servers_scroll();
    }

    /// Change one listed server on screen at once, for a press whose save is
    /// still to come: the next press starts from what this one chose.
    fn choose_for_server(
        &mut self,
        index: usize,
        choose: impl FnOnce(&mut ListedServer),
    ) -> Option<ListedServer> {
        let row = self
            .settings
            .servers
            .reading
            .as_mut()?
            .rows
            .get_mut(index)?;
        choose(&mut row.listed);
        self.frames.invalidate();
        Some(row.listed.clone())
    }

    pub(super) fn submit_servers_field(&mut self) {
        if self.settings.servers.directory_edit.is_some() {
            self.save_server_directory();
        } else {
            self.add_gate_runner_server();
        }
    }

    fn edit_server_directory(&mut self, listed: ListedServer) {
        let panel = &mut self.settings.servers;
        if panel.directory_edit.as_deref() == Some(listed.alias.as_str()) {
            return;
        }
        self.settings.paste_session = uuid::Uuid::new_v4();
        panel.selected_command = None;
        panel.alias_editor.collapse_selection();
        panel.directory_editor = Editor::with_text(listed.directory.unwrap_or_default());
        panel.directory_edit = Some(listed.alias);
        self.settings.selection = None;
        self.settings.general_path_focused = true;
        self.settings.error = None;
        self.restart_caret();
        self.frames.invalidate();
    }

    pub(super) fn cancel_server_directory_edit(&mut self) -> bool {
        if self.settings.servers.directory_edit.take().is_none() {
            return false;
        }
        self.settings.servers.directory_editor = Editor::default();
        self.settings.paste_session = uuid::Uuid::new_v4();
        self.frames.invalidate();
        true
    }

    /// Save the folder the field holds for the server being changed, an
    /// empty field returning it to the default. A folder the list would
    /// refuse keeps the field open with the reason.
    fn save_server_directory(&mut self) {
        let Some(alias) = self.settings.servers.directory_edit.clone() else {
            return;
        };
        let typed = self
            .settings
            .servers
            .directory_editor
            .text()
            .trim()
            .to_owned();
        let directory = (!typed.is_empty()).then_some(typed);
        if let Err(error) = gate_runners::valid_directory(directory.as_deref()) {
            self.settings.error = Some(format!("{error:#}").into());
            self.frames.invalidate();
            return;
        }
        let Some(index) = self
            .settings
            .servers
            .rows()
            .iter()
            .position(|row| row.listed.alias == alias)
        else {
            self.cancel_server_directory_edit();
            return;
        };
        if self.settings.servers.rows()[index].listed.directory == directory {
            self.cancel_server_directory_edit();
            return;
        }
        let chosen = directory.clone();
        if self
            .choose_for_server(index, |listed| listed.directory = chosen)
            .is_none()
        {
            return;
        }
        self.cancel_server_directory_edit();
        self.change_servers(
            move |locations| gate_runners::set_directory(locations, &alias, directory.as_deref()),
            false,
        );
    }

    pub(super) fn add_gate_runner_server(&mut self) {
        let typed = self.settings.servers.alias_editor.text().trim().to_owned();
        if typed.is_empty() {
            self.settings.error = Some(crate::ui::view::panels_localization::notice(
                "field.error.012",
                &[],
                None,
            ));
            self.frames.invalidate();
            return;
        }
        self.change_servers(
            move |locations| {
                let listed = gate_runners::add_server(locations, &typed)?;
                let _ = diagnostic_line(format!(
                    "mutator_gate_runner_server_added servers={}\n",
                    listed.servers.len()
                ));
                Ok(listed)
            },
            true,
        );
    }

    pub(super) fn press_server_control(
        &mut self,
        control: ServerControl,
        position: (f64, f64),
        double: bool,
    ) {
        let row = |window: &Self, index: usize| {
            window
                .settings
                .servers
                .rows()
                .get(index)
                .map(|row| row.listed.clone())
        };
        match control {
            ServerControl::Page => self.select_settings_page(SettingsPage::Servers),
            ServerControl::AliasField => self.click_settings_path_field(position.0, double),
            ServerControl::Add => self.submit_servers_field(),
            ServerControl::Folder(index) => {
                let Some(listed) = row(self, index) else {
                    return;
                };
                self.edit_server_directory(listed);
            }
            ServerControl::Lower(index) | ServerControl::Raise(index) => {
                let Some(listed) = row(self, index) else {
                    return;
                };
                let steps = if matches!(control, ServerControl::Raise(_)) {
                    1
                } else {
                    -1
                };
                let percent = gate_runners::stepped_cpu_target(listed.cpu_target_percent, steps);
                if percent == listed.cpu_target_percent {
                    return;
                }
                let Some(chosen) =
                    self.choose_for_server(index, |listed| listed.cpu_target_percent = percent)
                else {
                    return;
                };
                self.change_servers(
                    move |locations| {
                        gate_runners::set_cpu_target(locations, &chosen.alias, percent)
                    },
                    false,
                );
            }
            ServerControl::Toggle(index) => {
                let Some(chosen) =
                    self.choose_for_server(index, |listed| listed.enabled = !listed.enabled)
                else {
                    return;
                };
                self.change_servers(
                    move |locations| {
                        let saved =
                            gate_runners::set_enabled(locations, &chosen.alias, chosen.enabled)?;
                        // Reload SDScheduler BEFORE resume_runner so the daemon
                        // knows the runner is enabled before resuming admission.
                        let _ = seeddesk_workflow::sdscheduler_ipc::reload(
                            &locations.socket,
                            gate_runners::SERVICE_WAIT,
                        );
                        if chosen.enabled {
                            let _ = seeddesk_workflow::sdscheduler_ipc::resume_runner(
                                &locations.socket,
                                &chosen.alias,
                                gate_runners::SERVICE_WAIT,
                            );
                        } else {
                            let _ = seeddesk_workflow::sdscheduler_ipc::drain_runner(
                                &locations.socket,
                                &chosen.alias,
                                gate_runners::SERVICE_WAIT,
                            );
                        }
                        Ok(saved)
                    },
                    false,
                );
            }
            ServerControl::Remove(index) => {
                let Some(listed) = row(self, index) else {
                    return;
                };
                self.change_servers(
                    move |locations| gate_runners::remove_server(locations, &listed.alias),
                    false,
                );
            }
            ServerControl::Command(index) | ServerControl::Copy(index) => {
                let Some(command) = self.settings.servers.root_command(index).map(str::to_owned)
                else {
                    return;
                };
                let Some(listed) = row(self, index) else {
                    return;
                };
                // The command is selected whole, as the one thing a person
                // does with it is copy it; Ctrl+C then copies it too.
                self.settings.selection = None;
                self.settings.servers.alias_editor.collapse_selection();
                self.settings.servers.selected_command = Some(listed.alias);
                if matches!(control, ServerControl::Copy(_)) {
                    let _ = diagnostic_line(format!(
                        "mutator_clipboard_copy bytes={}\n",
                        command.len()
                    ));
                    self.set_clipboard(command);
                }
                self.frames.invalidate();
            }
        }
    }

    pub(super) fn selected_root_command(&self) -> Option<String> {
        let panel = &self.settings.servers;
        let alias = panel.selected_command.as_deref()?;
        let index = panel
            .rows()
            .iter()
            .position(|row| row.listed.alias == alias)?;
        panel.root_command(index).map(str::to_owned)
    }

    pub(super) fn servers_layout_now(&self) -> crate::ServersLayout {
        crate::servers_layout(
            self.sidebar_width,
            i32::try_from(self.width).unwrap_or(i32::MAX),
            i32::try_from(self.content_page_height()).unwrap_or(i32::MAX),
            self.settings_page_top().max(self.content_top()),
            &self.settings.servers,
        )
    }

    pub(super) fn scroll_servers(&mut self, steps: i32) {
        self.scroll_servers_by(i64::from(steps) * i64::from(crate::servers_scroll_step()));
    }

    pub(super) fn page_servers(&mut self, direction: i32) {
        let page =
            (self.servers_layout_now().viewport.height - crate::servers_scroll_step()).max(1);
        self.scroll_servers_by(i64::from(direction) * i64::from(page));
    }

    pub(super) fn scroll_servers_by(&mut self, pixels: i64) {
        let layout = self.servers_layout_now();
        let next = (i64::from(layout.scroll).saturating_add(pixels))
            .clamp(0, i64::from(layout.max_scroll())) as usize;
        if next != self.settings.servers.scroll {
            self.settings.servers.scroll = next;
            self.frames.invalidate();
        }
    }

    pub(super) fn clamp_servers_scroll(&mut self) {
        let maximum = usize::try_from(self.servers_layout_now().max_scroll()).unwrap_or(0);
        if self.settings.servers.scroll > maximum {
            self.settings.servers.scroll = maximum;
            self.frames.invalidate();
        }
    }

    pub(super) fn reveal_server_field(&mut self) {
        let layout = self.servers_layout_now();
        let field = layout.path_field;
        let viewport = layout.viewport;
        let scroll = self.settings.servers.scroll as i64;
        let next = if field.y < viewport.y {
            scroll - i64::from(viewport.y - field.y)
        } else if field.y + field.height > viewport.y + viewport.height {
            scroll + i64::from(field.y + field.height - (viewport.y + viewport.height))
        } else {
            scroll
        };
        let next = next.clamp(0, i64::from(layout.max_scroll())) as usize;
        if next != self.settings.servers.scroll {
            self.settings.servers.scroll = next;
            self.frames.invalidate();
        }
    }
}
