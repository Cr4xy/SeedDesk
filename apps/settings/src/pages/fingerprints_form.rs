//! Fingerprints are owned exclusively by fprintd for the current account.
//! Polls every 100ms only during enrolment (never while idle); actions carry the snapshot serial so
//! stale presses do nothing.

use std::time::Duration;

use seeddesk_control_ui::{Action, Model, Row, View};

use super::fingerprints::controller::Controller;
use super::fingerprints::model::{
    EnrollStatus, Failure, Finger, Phase, Progress, ScanType, Snapshot,
};

use crate::service_locale::{format, text};

pub struct Fingerprints {
    controller: Controller,
    /// Whether the reader has been read since the page was shown first.
    started: bool,
    /// The finger the person chose, whatever the reader says of it.
    chosen: Option<Finger>,
    /// The reader and the fingers the page last showed, and the number that
    /// names them in the actions of its buttons.
    shown: Option<Snapshot>,
    serial: u64,
}

impl Fingerprints {
    pub fn new() -> Self {
        Self::with(Controller::new())
    }

    pub(super) fn with(controller: Controller) -> Self {
        Self {
            controller,
            started: false,
            chosen: None,
            shown: None,
            serial: 0,
        }
    }

    /// Notes a reader or a list of fingers the page has not shown before, so
    /// a press made on the old one no longer acts.
    fn observe(&mut self) {
        let snapshot = &self.controller.view().snapshot;
        if *snapshot != self.shown {
            self.shown = snapshot.clone();
            self.serial = self.serial.wrapping_add(1);
        }
    }

    fn ready(&self) -> Option<&Snapshot> {
        let view = self.controller.view();
        (view.phase == Phase::Ready && self.controller.is_idle())
            .then_some(view.snapshot.as_ref())
            .flatten()
    }

    /// Acts on the chosen finger of the list the press was made on, and on
    /// nothing at all if that list is no longer the one shown.
    fn act_on_chosen(&mut self, serial: &str, enroll: bool) {
        if serial.parse::<u64>().ok() != Some(self.serial) {
            return;
        }
        let (Some(finger), Some(target)) = (
            self.chosen,
            self.ready().map(|snapshot| snapshot.target.clone()),
        ) else {
            return;
        };
        if enroll {
            self.controller.enroll(&target, finger);
        } else {
            self.controller.delete(&target, finger);
        }
    }
}

impl Default for Fingerprints {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for Fingerprints {
    /// Closing the page stops whatever the reader is doing for it; the
    /// controller's own end waits for its worker.
    fn drop(&mut self) {
        self.controller.close();
    }
}

fn finger_name(finger: Finger) -> &'static str {
    match finger {
        Finger::LeftThumb => text("Left thumb"),
        Finger::LeftIndex => text("Left index finger"),
        Finger::LeftMiddle => text("Left middle finger"),
        Finger::LeftRing => text("Left ring finger"),
        Finger::LeftLittle => text("Left little finger"),
        Finger::RightThumb => text("Right thumb"),
        Finger::RightIndex => text("Right index finger"),
        Finger::RightMiddle => text("Right middle finger"),
        Finger::RightRing => text("Right ring finger"),
        Finger::RightLittle => text("Right little finger"),
    }
}

fn reader_line(phase: Phase, snapshot: Option<&Snapshot>) -> String {
    match snapshot {
        _ if phase == Phase::Reading => text("Looking for a fingerprint reader…").to_owned(),
        Some(snapshot) => {
            let reader = snapshot.reader.name.as_str();
            match snapshot.reader.scan_type {
                ScanType::Press => format("{reader}: press a finger on it", &[("reader", reader)]),
                ScanType::Swipe => {
                    format("{reader}: swipe a finger across it", &[("reader", reader)])
                }
            }
        }
        // Nothing is being read: before the first look, and after that one was cancelled.
        None if phase == Phase::Dormant => {
            text("Press Check again to look for the fingerprint reader.").to_owned()
        }
        None => text("No fingerprint reader is available.").to_owned(),
    }
}

fn enrol_step(status: EnrollStatus, scan: Option<ScanType>) -> &'static str {
    let swipe = scan == Some(ScanType::Swipe);
    match status {
        EnrollStatus::Started if swipe => text("Swipe the finger across the reader."),
        EnrollStatus::Started => text("Press the finger on the reader."),
        EnrollStatus::StagePassed if swipe => text("That worked. Swipe the finger again."),
        EnrollStatus::StagePassed => text("That worked. Lift the finger and press it again."),
        EnrollStatus::RetryScan => text("That scan did not work. Try again."),
        EnrollStatus::SwipeTooShort => text("The swipe was too short. Swipe again."),
        EnrollStatus::NotCentered => text("Place the finger in the middle of the reader."),
        EnrollStatus::RemoveAndRetry => text("Lift the finger off the reader and try again."),
        EnrollStatus::Completed => {
            text("The finger is enrolled. It can now unlock the lock screen.")
        }
    }
}

fn enrol_count(finger: Finger, progress: &Progress) -> String {
    let passed = progress.stages_passed.to_string();
    match progress.stages_total {
        Some(total) => format(
            "{finger}: {passed} of {total} scans",
            &[
                ("finger", finger_name(finger)),
                ("passed", &passed),
                ("total", &total.to_string()),
            ],
        ),
        None => format(
            "{finger}: scans so far: {passed}",
            &[("finger", finger_name(finger)), ("passed", &passed)],
        ),
    }
}

/// What went wrong, in words the person can act on. A cancellation the
/// person asked for is no failure: a line below the controls says it.
fn failure_notice(failure: &Failure) -> Option<String> {
    let line = match failure {
        Failure::Cancelled => return None,
        Failure::ServiceUnavailable => {
            text("The fingerprint service is not installed or does not answer.")
        }
        Failure::NoReader => text("No fingerprint reader is connected."),
        Failure::Unsupported => text("This fingerprint reader cannot be managed here."),
        Failure::PermissionDenied => {
            text("The fingerprint service does not let this account manage fingerprints.")
        }
        Failure::Busy => {
            text("Another program is using the fingerprint reader. Check again once it is done.")
        }
        Failure::Locked => text("The screen was locked. Check again once it is unlocked."),
        Failure::SessionUnavailable => {
            text("The fingerprint reader can be used only from the session you are signed in to.")
        }
        Failure::OwnerLost => text("Another program took the fingerprint reader. Check again."),
        Failure::ReaderChanged => text("The fingerprint reader changed. Check again."),
        Failure::SeveralReaders => text("More than one fingerprint reader is connected. Unplug the readers you do not want to use, then check again."),
        Failure::AccountChanged => text("The account changed. Check again."),
        Failure::StaleSelection => {
            text("The fingers changed before the press. Choose the finger again.")
        }
        Failure::InvalidReply => {
            text("The fingerprint service answered in a way SeedDesk does not understand.")
        }
        Failure::Transport => text("SeedDesk could not reach the fingerprint service."),
        Failure::EnrollFailed => text("The fingerprint could not be enrolled. Try again."),
        Failure::StorageFull => text("The fingerprint reader has no room for another fingerprint."),
        Failure::Duplicate => text("This fingerprint is already enrolled."),
        Failure::Disconnected => text("The fingerprint reader was disconnected."),
        Failure::Provider(error) => {
            return Some(format(
                "The fingerprint service refused: {error}",
                &[("error", error)],
            ))
        }
    };
    Some(line.to_owned())
}

impl Model for Fingerprints {
    fn view(&self) -> View {
        let state = self.controller.view();
        let ready = self.ready();
        let enrolled = |finger| {
            state
                .snapshot
                .as_ref()
                .is_some_and(|snapshot| snapshot.enrolled.contains(&finger))
        };
        let serial = self.serial.to_string();
        let mut rows = vec![
            Row::text(
                "about",
                text("Enrolled fingers unlock the lock screen beside your password. The fingerprint service keeps them for your account on this computer."),
            ),
            Row::heading("reader", text("Reader")),
            Row::text("reader:name", reader_line(state.phase, state.snapshot.as_ref())),
            Row::button(
                "refresh",
                text("Check again"),
                self.controller.is_idle() && state.phase != Phase::Closed,
            ),
            Row::heading("fingers", text("Fingers")),
        ];
        // Every finger stands in the list whatever the reader says, so the
        // list keeps its shape; a finger the reader has is marked as such.
        for finger in Finger::ALL {
            let label = if enrolled(finger) {
                format("{finger}, enrolled", &[("finger", finger_name(finger))])
            } else {
                finger_name(finger).to_owned()
            };
            rows.push(Row::choice(
                format!("finger:{}", finger.as_str()),
                label,
                self.chosen == Some(finger),
                ready.is_some(),
            ));
        }
        let chosen_enrolled = self.chosen.map(enrolled);
        rows.push(
            Row::button(
                "enroll",
                text("Enroll chosen finger"),
                ready.is_some() && chosen_enrolled == Some(false),
            )
            .with_action(format!("enroll:{serial}")),
        );
        rows.push(
            Row::button(
                "delete",
                text("Delete chosen finger"),
                ready.is_some() && chosen_enrolled == Some(true),
            )
            .with_action(format!("delete:{serial}")),
        );
        rows.push(Row::button(
            "cancel",
            text("Cancel"),
            matches!(
                state.phase,
                Phase::Reading | Phase::Enrolling { .. } | Phase::Deleting { .. }
            ),
        ));
        // What is under way, below every control, so a line that comes or
        // goes moves none of them.
        let scan = state
            .snapshot
            .as_ref()
            .map(|snapshot| snapshot.reader.scan_type);
        match state.phase {
            Phase::Enrolling { finger } => {
                if let Some(progress) = &state.progress {
                    rows.push(Row::text("progress:count", enrol_count(finger, progress)));
                    rows.push(Row::text(
                        "progress:step",
                        enrol_step(progress.status, scan),
                    ));
                } else {
                    rows.push(Row::text(
                        "progress:count",
                        format("Enrolling {finger}…", &[("finger", finger_name(finger))]),
                    ));
                }
            }
            Phase::Deleting { finger } => rows.push(Row::text(
                "progress:count",
                format("Deleting {finger}…", &[("finger", finger_name(finger))]),
            )),
            Phase::Stopping => rows.push(Row::text("progress:count", text("Stopping…"))),
            Phase::Ready if state.failure == Some(Failure::Cancelled) => rows.push(Row::text(
                "progress:count",
                text("Cancelled. Choose a finger to try again."),
            )),
            _ => {}
        }
        View {
            title: crate::localization::text("Fingerprints").into(),
            rows,
            notice: state.failure.as_ref().and_then(failure_notice),
        }
    }

    fn action(&mut self, action: Action) {
        let Action::Activate { id, .. } = action else {
            return;
        };
        if let Some(name) = id.strip_prefix("finger:") {
            if self.ready().is_some() {
                self.chosen = Finger::ALL
                    .into_iter()
                    .find(|finger| finger.as_str() == name);
            }
        } else if let Some(serial) = id.strip_prefix("enroll:") {
            self.act_on_chosen(serial, true);
        } else if let Some(serial) = id.strip_prefix("delete:") {
            self.act_on_chosen(serial, false);
        } else if id == "refresh" {
            self.controller.refresh();
        } else if id == "cancel" {
            self.controller.cancel();
        }
        self.controller.poll();
        self.observe();
    }

    fn refresh(&mut self) {
        if !self.started {
            self.started = true;
            self.controller.refresh();
        }
        self.controller.poll();
        self.observe();
    }

    fn refresh_within(&self) -> Option<Duration> {
        self.controller.wait()
    }
}
