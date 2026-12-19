//! The explicit question before a move that must copy between filesystems.

use super::{App, Dialog, DialogKind, Request};
use crate::explorer_locale as ui;
use seeddesk_app_ui::inventory::WorkState;
use std::fmt::Write;
use std::path::{Path, PathBuf};

impl App {
    /// The file worker's read-only preflight belongs to the admitted move.
    /// A late or unowned question cannot open a dialog over current work.
    pub(crate) fn cross_volume_question(
        &mut self,
        identity: u64,
        from: Vec<PathBuf>,
        into: PathBuf,
    ) -> bool {
        if self.pending_file_identity() != Some(identity) {
            return false;
        }
        self.drop_needs_input(identity);
        self.pending_work = None;
        self.foreground_work = Some((identity, WorkState::NeedsInput));
        self.stop_waiting();
        if from.is_empty() {
            self.complete_drop(identity, false);
            self.say_trouble_key("No files were selected for this move.");
            self.foreground_work = Some((identity, WorkState::Failed));
            return true;
        }
        let list = from
            .iter()
            .take(8)
            .map(|path| path_words(path))
            .collect::<Vec<_>>()
            .join("\n");
        let destination = path_words(&into);
        let mut message = ui::combine(
            ui::format_presented(
                "cross_volume.question",
                &[("destination", &destination)],
                "cross_volume.question.detail",
                destination.clone(),
            ),
            list.into(),
        );
        if from.len() > 8 {
            message = ui::combine(
                message,
                ui::counted("cross_volume.question.more", from.len() - 8, &[]).into(),
            );
        }
        self.cancel_press();
        self.raise_question(
            Dialog::new(
                DialogKind::ConfirmCrossVolume {
                    paths: from,
                    into: into.clone(),
                },
                ui::key("Move by copying first?"),
                message,
            )
            .confirming(ui::key("Copy and move to Trash")),
        );
        true
    }

    /// Confirmation starts a new finite mutation; the previous question's
    /// identity can no longer retire it or change its progress.
    pub(crate) fn confirm_cross_volume(&mut self, from: Vec<PathBuf>, into: PathBuf) {
        let previous = self
            .foreground_work
            .filter(|(_, state)| *state == WorkState::NeedsInput)
            .map(|(identity, _)| identity);
        if self.pending_work.is_some() || !self.worker_available {
            if let Some(identity) = previous {
                self.complete_drop(identity, false);
            }
            self.say_trouble_key(
                "This move cannot start. Close and reopen File Explorer if its worker is unavailable.",
            );
            return;
        }
        self.set_busy_owned(ui::counted("cross_volume.busy", from.len(), &[]));
        self.busy_progress = None;
        self.ask(Request::CrossVolumeMove { from, into });
        if let Some(identity) = previous {
            self.continue_drop(identity, self.pending_file_identity());
        }
    }

    pub(crate) fn cross_volume_cancelled(&mut self) {
        if let Some((identity, WorkState::NeedsInput)) = self.foreground_work {
            self.complete_drop(identity, false);
            self.foreground_work = Some((identity, WorkState::Succeeded));
        }
        self.say_quiet_key("Move cancelled. The originals were kept.");
    }
}

/// Keep distinct raw locations distinct in a text-only question.
pub(crate) fn path_words(path: &Path) -> String {
    fn valid(out: &mut String, value: &str) {
        for character in value.chars() {
            match character {
                '\\' => out.push_str("\\\\"),
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                '\t' => out.push_str("\\t"),
                c if c.is_control() || crate::hidden_characters::is_hidden(c) => {
                    write!(out, "{}", c.escape_unicode()).unwrap();
                }
                c => out.push(c),
            }
        }
    }
    let mut out = String::new();
    let mut bytes = path.as_os_str().as_encoded_bytes();
    while !bytes.is_empty() {
        match std::str::from_utf8(bytes) {
            Ok(value) => {
                valid(&mut out, value);
                break;
            }
            Err(error) => {
                let (prefix, rest) = bytes.split_at(error.valid_up_to());
                valid(&mut out, std::str::from_utf8(prefix).unwrap());
                let count = error.error_len().unwrap_or(rest.len());
                for byte in &rest[..count] {
                    write!(out, "\\x{byte:02x}").unwrap();
                }
                bytes = &rest[count..];
            }
        }
    }
    out
}

#[cfg(test)]
mod tests;
