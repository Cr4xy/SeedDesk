//! Firmware form over firmware::controller: reads on first show and hits the network only on
//! explicit Check for updates or Update presses.
//! Update actions carry the snapshot serial so stale presses on a changed list do nothing.

use std::time::Duration;

use seeddesk_control_ui::{Action, Model, Row, View};

use super::firmware::controller::Controller;
use super::firmware::model::{Device, Failure, LastResult, Operation, Snapshot, Step};

use crate::service_locale::{format, text};

pub struct Firmware {
    controller: Controller,
    started: bool,
    /// The devices the page last showed, and the number that names them in
    /// the actions of its buttons.
    shown: Option<Snapshot>,
    serial: u64,
}

impl Firmware {
    pub fn new() -> Self {
        Self::with_controller(Controller::new())
    }

    pub(super) fn with_controller(controller: Controller) -> Self {
        Self {
            controller,
            started: false,
            shown: None,
            serial: 0,
        }
    }

    fn observe(&mut self) {
        let snapshot = &self.controller.view().snapshot;
        if *snapshot != self.shown {
            self.shown = snapshot.clone();
            self.serial = self.serial.wrapping_add(1);
        }
    }

    /// Update the device at `index` of the list the press was made on, and
    /// nothing at all if that list is no longer the one shown.
    fn update(&mut self, index: &str, serial: &str) {
        if serial.parse::<u64>().ok() != Some(self.serial) || !self.controller.is_idle() {
            return;
        }
        let Some(device) = index
            .parse::<usize>()
            .ok()
            .and_then(|index| self.shown.as_ref()?.devices.get(index))
        else {
            return;
        };
        let Some(release) = &device.update else {
            return;
        };
        self.controller.start(Operation::Update {
            device: device.id.clone(),
            version: release.version.clone(),
        });
    }
}

impl Default for Firmware {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for Firmware {
    fn drop(&mut self) {
        self.controller.close();
    }
}

fn step_line(step: Step) -> Option<&'static str> {
    Some(match step {
        Step::Status(2) => text("Preparing the update…"),
        Step::Status(3) => text("Unpacking the update…"),
        Step::Status(4) => text("Restarting the device…"),
        Step::Status(5) => text("Writing the firmware…"),
        Step::Status(6) => text("Checking what was written…"),
        Step::Status(7) => text("Scheduling the update for the next restart…"),
        Step::Status(8) => text("Downloading…"),
        Step::Status(9) => text("Reading the device…"),
        Step::Status(10) => text("Erasing the device…"),
        Step::Status(11) => text("Waiting for your password…"),
        Step::Status(12) => text("Waiting for the device…"),
        Step::Status(14) => text("Waiting for you…"),
        Step::Status(_) => return None,
    })
}

fn size(bytes: u64) -> String {
    seeddesk_app_services::regional::size(bytes)
}

fn failure_notice(failure: &Failure) -> String {
    match failure {
        Failure::ServiceUnavailable => text("The firmware updater fwupd is not installed or does not answer. Hardware Inspector's Drivers and firmware page shows how to install it.").to_owned(),
        Failure::PermissionDenied => text("The update was not authorized.").to_owned(),
        Failure::Refused(words) => format("fwupd refused: {words}", &[("words", words)]),
        Failure::InvalidReply => text("fwupd answered in a way SeedDesk does not understand.").to_owned(),
        Failure::Transport => text("SeedDesk lost the connection to fwupd. Check for updates to try again.").to_owned(),
        Failure::Changed => text("The offered updates changed before the press. Look at the list again.").to_owned(),
    }
}

fn last_line(last: &LastResult) -> String {
    match last {
        LastResult::Succeeded => text("Last update: succeeded").to_owned(),
        LastResult::Failed(Some(error)) => {
            format("Last update failed: {error}", &[("error", error)])
        }
        LastResult::Failed(None) => text("Last update failed").to_owned(),
        LastResult::NeedsRestart => {
            text("Last update: restart the computer to finish it").to_owned()
        }
    }
}

fn device_rows(rows: &mut Vec<Row>, index: usize, device: &Device, idle: bool, serial: &str) {
    let key = |part: &str| format!("device:{index}:{part}");
    rows.push(Row::heading(&key("name"), device.name.as_str()));
    let version = device.version.as_deref().unwrap_or("—");
    let line = match &device.vendor {
        Some(vendor) => format(
            "{vendor} · firmware {version}",
            &[("vendor", vendor), ("version", version)],
        ),
        None => format("Firmware {version}", &[("version", version)]),
    };
    rows.push(Row::text(&key("version"), line));
    match &device.update {
        Some(release) => {
            let offered = match release.size {
                Some(bytes) => format(
                    "Update available: {version} ({size})",
                    &[("version", &release.version), ("size", &size(bytes))],
                ),
                None => format(
                    "Update available: {version}",
                    &[("version", &release.version)],
                ),
            };
            rows.push(Row::text(&key("offered"), offered));
            if let Some(notes) = &release.notes {
                rows.push(Row::text(&key("notes"), notes.as_str()));
            }
            if device.requires_power() {
                rows.push(Row::text(
                    &key("power"),
                    text("Keep the computer plugged in while this device updates."),
                ));
            }
            rows.push(
                Row::button(
                    key("update"),
                    format("Update to {version}", &[("version", &release.version)]),
                    idle,
                )
                .with_action(format!("update:{index}:{serial}")),
            );
        }
        None => rows.push(Row::text(&key("offered"), text("No update offered"))),
    }
    if let Some(last) = &device.last {
        rows.push(Row::text(&key("last"), last_line(last)));
    }
    if device.needs_shutdown() {
        rows.push(Row::text(
            &key("finish"),
            text("Shut the computer down and start it again to finish updating this device."),
        ));
    } else if device.needs_restart() && device.last != Some(LastResult::NeedsRestart) {
        rows.push(Row::text(
            &key("finish"),
            text("Restart the computer to finish updating this device."),
        ));
    }
}

impl Model for Firmware {
    fn view(&self) -> View {
        let state = self.controller.view();
        let idle = self.controller.is_idle();
        let serial = self.serial.to_string();
        let mut rows = vec![
            Row::text(
                "about",
                text("fwupd, this computer's firmware updater, lists the devices it can update. Device makers publish their updates through the Linux Vendor Firmware Service. fwupd downloads only when you press Check for updates or Update, and asks for your password before it writes anything."),
            ),
            Row::button("check", text("Check for updates"), idle),
            Row::group_heading("devices", text("Devices")),
        ];
        match &self.shown {
            Some(snapshot) if snapshot.devices.is_empty() => rows.push(Row::text(
                "devices:none",
                text("fwupd knows no device on this computer whose firmware it can update."),
            )),
            Some(snapshot) => {
                for (index, device) in snapshot.devices.iter().enumerate() {
                    device_rows(&mut rows, index, device, idle, &serial);
                }
            }
            None if state.running == Some(Operation::Read) => {
                rows.push(Row::text("devices:none", text("Looking for devices…")));
            }
            None => {}
        }
        // What is under way, below every control, so a line that comes or
        // goes moves none of them.
        if let Some(running) = &state.running {
            let what = match running {
                Operation::Read => None,
                Operation::Check => Some(text("Checking for updates…").to_owned()),
                Operation::Update { device, .. } => {
                    let name = self
                        .shown
                        .as_ref()
                        .and_then(|snapshot| {
                            snapshot.devices.iter().find(|shown| &shown.id == device)
                        })
                        .map_or("—", |shown| shown.name.as_str());
                    Some(format("Updating {device}…", &[("device", name)]))
                }
            };
            if let Some(what) = what {
                rows.push(Row::text("progress:what", what));
            }
            let step = state.progress.step.and_then(step_line);
            let line = match (step, state.progress.percentage) {
                (Some(step), Some(percentage)) => Some(format(
                    "{step} {percentage}%",
                    &[("step", step), ("percentage", &percentage.to_string())],
                )),
                (Some(step), None) => Some(step.to_owned()),
                _ => None,
            };
            if let Some(line) = line {
                rows.push(Row::text("progress:step", line));
            }
            if let Some(request) = &state.progress.request {
                rows.push(Row::text("progress:request", request.as_str()));
            }
        }
        View {
            title: crate::localization::text("Firmware").into(),
            rows,
            notice: state.failure.as_ref().map(failure_notice),
        }
    }

    fn action(&mut self, action: Action) {
        let Action::Activate { id, .. } = action else {
            return;
        };
        if id == "check" {
            self.controller.start(Operation::Check);
        } else if let Some(rest) = id.strip_prefix("update:") {
            if let Some((index, serial)) = rest.split_once(':') {
                self.update(index, serial);
            }
        }
        self.controller.poll();
        self.observe();
    }

    fn refresh(&mut self) {
        if !self.started {
            self.started = true;
            self.controller.start(Operation::Read);
        }
        self.controller.poll();
        self.observe();
    }

    fn refresh_within(&self) -> Option<Duration> {
        self.controller.wait()
    }
}
