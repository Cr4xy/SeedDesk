//! Status-bar offer and dialog for inspecting busy-volume holders via App::volume_holders.
//! Requires explicit user press, never kills/force-unmounts/focus-steals, and closing cancels any
//! active search and discards results.
use super::*;
use crate::explorer_locale as ui;
use crate::removable_devices_protocol::{Attachment, HolderReference, HolderVisibility};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HolderPresentation {
    pub message: String,
    pub note: Option<String>,
    pub complaint: Option<String>,
}

fn reference(kind: HolderReference) -> &'static str {
    ui::text(match kind {
        HolderReference::WorkingDirectory => "holders.use.cwd",
        HolderReference::RootDirectory => "holders.use.root",
        HolderReference::OpenFile => "holders.use.open",
        HolderReference::Executable => "holders.use.executable",
    })
}

impl App {
    pub const HOLDERS_ACTION: crate::widget::WidgetSource = crate::widget_source!(Action);

    /// The busy volume the status bar offers to look into: the first the
    /// device service reported busy that this window lists. The command menu
    /// offers every volume separately. Only device managers offer either.
    pub fn holder_offer(&self) -> Option<&Attachment> {
        self.holder_controls().next().map(|(_, volume)| volume)
    }

    /// The status bar's control for that exact attachment. IDs survive only
    /// while their subject is offered, and are never reused by this window.
    pub fn holder_offer_target(&self) -> Option<Target> {
        self.holder_controls()
            .next()
            .map(|(identity, _)| Target::InspectHolders(u64::from(identity)))
    }

    /// Whether the offer can be taken now, after the shared guard for a
    /// control that has just appeared.
    pub fn holder_offer_enabled(&self) -> bool {
        self.holder_offer_target().is_some_and(|target| {
            self.holder_offer_ready() && self.status_controls.enabled(&target, self.control_now())
        })
    }

    fn holder_offer_ready(&self) -> bool {
        self.dialog.is_none()
            && self
                .holder_offer()
                .is_some_and(|volume| self.can_inspect_volume_holders(volume))
    }

    pub(super) fn holder_target_ready(&self, identity: u64) -> bool {
        self.dialog.is_none()
            && self
                .holder_control_volume(identity)
                .is_some_and(|volume| self.can_inspect_volume_holders(volume))
    }

    pub(super) fn holder_command_label(&self, volume: &Attachment) -> String {
        let name = self.volume_title(volume, || volume.hardware.clone());
        let location = self
            .removable
            .as_ref()
            .and_then(|snapshot| snapshot.volume(volume))
            .and_then(|row| row.mount_point.as_ref())
            .map_or_else(
                || volume.hardware.clone(),
                |path| path.display().to_string(),
            );
        format!("{} — {} ({})", ui::text("holders.command"), name, location)
    }

    pub(super) fn begin_volume_holders(&mut self, identity: u64) {
        let Some(volume) = self.holder_control_volume(identity).cloned() else {
            return;
        };
        if !self.holder_target_ready(identity) || !self.inspect_volume_holders(&volume) {
            return;
        }
        let mut dialog = Dialog::new(
            DialogKind::VolumeHolders,
            ui::key("holders.title"),
            String::new(),
        )
        // No separate Cancel button; Close is the only exit.
        .cancelling(String::new())
        .with_alternative(ui::key("stop.other"))
        .confirming(ui::key("Close"));
        dialog.settings_focused = dialog.confirm_index();
        self.dialog = Some(dialog);
        self.name_controls = None;
    }

    pub(super) fn holders_dialog_open(&self) -> bool {
        self.dialog
            .as_ref()
            .is_some_and(|dialog| dialog.kind == DialogKind::VolumeHolders)
    }

    /// Stop is there only for a search still running; Close always is.
    pub(super) fn holder_control_enabled(&self, target: Target) -> bool {
        let Some(dialog) = &self.dialog else {
            return false;
        };
        match target {
            Target::DialogButton(index) if Some(index) == dialog.alternative_index() => self
                .volume_holders()
                .is_some_and(|view| view.phase == HolderPhase::Inspecting),
            _ => true,
        }
    }

    pub(super) fn stop_holders_search(&mut self) {
        self.cancel_volume_holders();
    }

    /// Close, from its button or from the keys: a search still running is
    /// stopped, and what it finds afterwards is never shown.
    pub(super) fn close_holders_dialog(&mut self) {
        self.close_volume_holders();
        self.dialog = None;
        self.name_controls = None;
    }

    /// Handles Tab/Left/Right navigation and Enter/Space activation; returns None so ordinary
    /// dialog handles Escape and paging.
    pub(super) fn holder_key(&mut self, key: Key, modifiers: TextFieldModifiers) -> Option<bool> {
        if modifiers.control || modifiers.alt || modifiers.logo {
            return None;
        }
        let dialog = self.dialog.as_ref()?;
        let answers: Vec<usize> = (0..dialog.buttons().len())
            .filter(|index| self.holder_control_enabled(Target::DialogButton(*index)))
            .collect();
        let focused = dialog
            .settings_focused
            .filter(|index| answers.contains(index))
            .or(dialog.confirm_index());
        match key {
            Key::Tab | Key::Left | Key::Right => {
                let at = answers
                    .iter()
                    .position(|index| Some(*index) == focused)
                    .unwrap_or(0);
                let back = key == Key::Left || (key == Key::Tab && modifiers.shift);
                let next = if answers.is_empty() {
                    None
                } else if back {
                    Some(answers[(at + answers.len() - 1) % answers.len()])
                } else {
                    Some(answers[(at + 1) % answers.len()])
                };
                if let Some(dialog) = &mut self.dialog {
                    dialog.settings_focused = next;
                }
                Some(true)
            }
            Key::Enter | Key::Space => {
                if let Some(index) = focused {
                    self.dialog_button_by_keys(index);
                }
                Some(true)
            }
            _ => None,
        }
    }

    /// Press one answer from the keys, which no pointer guard holds back.
    fn dialog_button_by_keys(&mut self, index: usize) {
        let Some(dialog) = &self.dialog else { return };
        if dialog.alternative_index() == Some(index) {
            if self.holder_control_enabled(Target::DialogButton(index)) {
                self.stop_holders_search();
            }
        } else {
            self.close_holders_dialog();
        }
    }

    pub fn holder_presentation(&self) -> HolderPresentation {
        let Some(view) = self.volume_holders() else {
            return HolderPresentation {
                message: ui::text("holders.gone").to_owned(),
                note: None,
                complaint: None,
            };
        };
        let name = self.volume_title(&view.volume, || view.volume.hardware.clone());
        let mut lines = vec![ui::format("holders.volume", &[("name", &name)])];
        let note = match view.phase {
            HolderPhase::Inspecting => {
                lines.push(ui::text("holders.inspecting").to_owned());
                "holders.note.inspecting"
            }
            HolderPhase::Stopping => "holders.note.stopping",
            HolderPhase::Cancelled => "holders.note.cancelled",
            HolderPhase::Discarded => "holders.note.discarded",
            HolderPhase::Failed => "holders.note.failed",
            HolderPhase::Finished => {
                if let Some(result) = &view.result {
                    if result.holders.is_empty() {
                        lines.push(ui::text("holders.none").to_owned());
                    }
                    for holder in &result.holders {
                        let uses: Vec<&str> =
                            holder.references.iter().copied().map(reference).collect();
                        lines.push(ui::format(
                            "holders.row",
                            &[
                                ("name", &holder.name),
                                ("pid", &holder.pid.to_string()),
                                ("uses", &uses.join(", ")),
                            ],
                        ));
                        if let Some(executable) = &holder.executable {
                            lines.push(ui::format(
                                "holders.row.executable",
                                &[("path", &executable.display().to_string())],
                            ));
                        }
                    }
                    lines.push(ui::format(
                        "holders.counts",
                        &[
                            (
                                "processes",
                                &crate::regional::integer(result.inspected_processes),
                            ),
                            (
                                "descriptors",
                                &crate::regional::integer(result.inspected_descriptors),
                            ),
                        ],
                    ));
                    // What could not be seen is said every time, rows or none:
                    // an empty list is never proof that nothing holds it.
                    if let HolderVisibility::Partial { reason } = &result.visibility {
                        lines.push(ui::format("holders.partial", &[("reason", reason)]));
                    }
                }
                if view
                    .result
                    .as_ref()
                    .is_some_and(|result| result.holders.is_empty())
                {
                    "holders.note.none"
                } else {
                    "holders.note.finished"
                }
            }
        };
        HolderPresentation {
            message: lines.join("\n"),
            note: Some(ui::text(note).to_owned()),
            complaint: view.error.clone(),
        }
    }

    /// The status bar's offer as the pointer finds it, for the guard: one
    /// that cannot be taken counts as not there.
    pub(super) fn holder_offer_controls(&self) -> Option<(Target, Rect)> {
        let target = self.holder_offer_target()?;
        let area = layout::compute(self).status.holders;
        Some((
            target,
            if self.holder_offer_ready() {
                area
            } else {
                Rect::EMPTY
            },
        ))
    }

    /// Guard the status bar's offer when an answer made it appear, moved it
    /// or made it usable, in the same guard that holds Retry and Stop.
    pub(super) fn guard_holder_offer(&mut self, before: Option<(Target, Rect)>) -> bool {
        let after = self.holder_offer_controls();
        if before == after {
            return false;
        }
        let others = self.status_bar_controls();
        let failure = self.network.hidden_failure().is_some();
        let now = self.control_now();
        let controls = |offer: Option<(Target, Rect)>| {
            others
                .into_iter()
                .chain(offer)
                .filter(|(_, rect)| !rect.is_empty())
                .collect::<Vec<_>>()
        };
        // Flip failure for this observation so the offer's arrival is marked automatic.
        self.status_controls.observe(failure, controls(before), now);
        self.status_controls.observe(!failure, controls(after), now);
        true
    }
}
