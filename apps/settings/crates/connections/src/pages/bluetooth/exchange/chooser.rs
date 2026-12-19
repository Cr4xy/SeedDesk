//! The chooser supplies owned Files. No window code opens or reopens a pathname.
use super::{locale::text as tr, Action, Availability, Intent};
use seeddesk_app_services::{
    file_question::{Answer, AskedSelection, Purpose, Question, SelectedFiles, SelectionReceipt},
    obex_protocol as p,
};
use seeddesk_app_storage::{homes, owned_work::retire};
use std::path::{Path, PathBuf};

struct Pending {
    action: Action,
    name: Option<String>,
    asked: AskedSelection,
}
#[derive(Default)]
pub(in crate::pages::bluetooth) struct Chooser {
    pending: Option<Pending>,
    pub notice: Option<String>,
    pub folders: std::collections::BTreeMap<p::RequestId, String>,
}
impl Chooser {
    pub fn forget_finished_labels(&mut self, view: &crate::obex::View) {
        self.folders.retain(|request, _| {
            view.pending_receive.iter().any(|p| p.request == *request)
                || view.pending_recovery.iter().any(|p| p.request == *request)
                || view
                    .snapshot
                    .receive
                    .iter()
                    .chain(view.snapshot.retiring_receive.iter())
                    .any(|c| c.id == *request)
                || view
                    .snapshot
                    .transfers
                    .iter()
                    .any(|t| matches!(&t.file,p::File::Receive{offer,..}if offer.consent==*request))
                || view
                    .snapshot
                    .recovered
                    .operations
                    .iter()
                    .any(|op| op.id == *request)
        });
    }
    pub fn waiting(&self) -> bool {
        self.pending.is_some()
    }
    pub fn cancel(&mut self) {
        self.pending = None;
    }
    pub fn wait(&self) -> Option<std::time::Duration> {
        self.waiting().then_some(AskedSelection::POLL)
    }
    pub fn act(
        &mut self,
        intent: Intent,
        controller: &mut crate::obex::Controller,
        availability: Availability,
    ) -> Result<(), String> {
        if intent.action.new_admission() && !availability.permits_new() {
            return Err(tr("New file operations are unavailable in this window.").into());
        }
        self.notice = None;
        match intent.action {
            Action::CheckFileAccess if controller.busy() => {
                Err(tr("Finish the current file work before checking access.").into())
            }
            action @ (Action::CheckFileAccess
            | Action::Send { .. }
            | Action::Receive { .. }
            | Action::SaveRecovered(_)) => {
                self.begin(action, intent.name, availability, Question::ask_selected)
            }
            Action::Scan => controller.discover_recovered().map(|_| ()),
            Action::DiscardRecovered(entry) => controller.discard_recovered(entry).map(|_| ()),
            Action::Approve { offer, directory } => {
                let name = approved_name(intent.name)?;
                controller.request(p::Request::Approve {
                    offer,
                    destination: p::Destination { directory, name },
                })
            }
            Action::Save {
                transfer,
                stage,
                directory,
            } => {
                let name = approved_name(intent.name)?;
                controller.request(p::Request::SaveReceivedData {
                    transfer,
                    stage,
                    destination: p::Destination { directory, name },
                })
            }
            Action::Request(request) => controller.request(request),
            Action::CancelChooser => {
                self.cancel();
                Ok(())
            }
            Action::Back => Ok(()),
        }
    }
    pub(super) fn begin(
        &mut self,
        action: Action,
        name: Option<String>,
        availability: Availability,
        ask: impl FnOnce(Question) -> AskedSelection,
    ) -> Result<(), String> {
        if action.new_admission() && !availability.permits_new() {
            return Err(tr("New file operations are unavailable in this window.").into());
        }
        if self.waiting() {
            return Err(tr("Finish or cancel the open file question first.").into());
        }
        let question = match &action {
            Action::CheckFileAccess => Question::new(Purpose::Open).called(
                tr("Choose a file to check access"),
                tr("Check access without sending"),
            ),
            Action::Send { .. } => Question::new(Purpose::Open)
                .several()
                .called(tr("Choose files to send"), tr("Send selected files")),
            Action::Receive { .. } => Question::new(Purpose::Folder)
                .called(tr("Choose a receive folder"), tr("Use this folder"))
                .starting_in(session_received_folder()),
            Action::SaveRecovered(_) => {
                approved_name(name.clone())?;
                Question::new(Purpose::Folder)
                    .called(tr("Choose a fresh save folder"), tr("Save received data"))
                    .starting_in(session_received_folder())
            }
            _ => return Err(tr("This file question is no longer available.").into()),
        };
        self.pending = Some(Pending {
            action,
            name,
            asked: ask(question),
        });
        Ok(())
    }
    pub fn poll(
        &mut self,
        controller: &mut crate::obex::Controller,
        availability: Availability,
        still_available: impl FnOnce(&Action) -> bool,
    ) -> bool {
        let Some(answer) = self.pending.as_mut().and_then(|p| p.asked.poll()) else {
            return false;
        };
        let pending = self
            .pending
            .take()
            .expect("completed chooser is still held");
        match answer {
            Ok(selected) => {
                if (pending.action.new_admission() && !availability.permits_new())
                    || !still_available(&pending.action)
                {
                    retire(selected);
                    self.notice=Some(tr("The selected operation changed or was stopped. Choose again deliberately.").into());
                    return true;
                }
                let result = deliver(
                    pending.action,
                    pending.name,
                    selected,
                    |action, receipt, file, name| match action {
                        Action::CheckFileAccess => {
                            controller.inspect_selected(receipt, file).map(|_| ())
                        }
                        Action::Send { device, binding } => controller
                            .send_selected(device, binding, receipt, file, name)
                            .map(|_| ()),
                        Action::Receive { bluez, binding } => {
                            if let Some(owner) = crate::obex::next_owner() {
                                let label = receipt.path().display().to_string();
                                controller
                                    .receive_selected(bluez, binding, receipt, file, owner)
                                    .map(|request| {
                                        self.folders.insert(request, label);
                                    })
                            } else {
                                retire(file);
                                Err(tr("No new transfer identities are available.").into())
                            }
                        }
                        Action::SaveRecovered(entry) => {
                            let label = receipt.path().display().to_string();
                            controller
                                .save_recovered_selected(entry, receipt, file, name)
                                .map(|request| {
                                    self.folders.insert(request, label);
                                })
                        }
                        _ => {
                            retire(file);
                            Err(tr("This file question is no longer available.").into())
                        }
                    },
                );
                if let Err(error) = result {
                    self.notice = Some(error);
                }
            }
            Err(Answer::Cancelled) => {}
            Err(Answer::Unavailable(error)) => self.notice = Some(error),
            Err(Answer::Files { .. } | Answer::Item { .. }) => {
                self.notice =
                    Some(tr("The file question did not return owned files. Choose again.").into())
            }
        }
        true
    }
}

/// Where the folder questions open: the person's Downloads folder as `document`,
/// this machine's `user-dirs.dirs`, names it, or their home without one.
pub(super) fn received_folder(home: &Path, document: &str) -> PathBuf {
    let downloads = homes::user_directory_in(home, document, "XDG_DOWNLOAD_DIR", "Downloads");
    if downloads.is_dir() {
        downloads
    } else {
        home.to_owned()
    }
}

fn session_received_folder() -> PathBuf {
    let home = homes::home();
    received_folder(&home, &homes::user_dirs_document(&home))
}

fn approved_name(name: Option<String>) -> Result<String, String> {
    name.filter(|n| p::valid_received_name(n))
        .ok_or_else(|| tr("Use one filename that does not start with a dot, without path separators or invisible control characters.").into())
}

fn deliver(
    action: Action,
    name: Option<String>,
    selected: SelectedFiles,
    mut accept: impl FnMut(Action, SelectionReceipt, std::fs::File, String) -> Result<(), String>,
) -> Result<(), String> {
    let files = selected.into_opened();
    if !matches!(action, Action::Send { .. }) && files.len() != 1 {
        retire(files);
        return Err(tr(if action == Action::CheckFileAccess {
            "Choose exactly one file."
        } else {
            "Choose exactly one folder."
        })
        .into());
    }
    let mut errors = Vec::new();
    for (receipt, file) in files {
        let approved = if matches!(action, Action::Send { .. }) {
            receipt
                .path()
                .file_name()
                .and_then(|n| n.to_str())
                .filter(|n| p::valid_file_name(n))
                .map(str::to_owned)
                .ok_or_else(|| {
                    tr("This selected filename cannot be sent without changing it.").to_owned()
                })
        } else if matches!(action, Action::SaveRecovered(_)) {
            approved_name(name.clone())
        } else {
            Ok(String::new())
        };
        match approved {
            Ok(name) => {
                if let Err(error) = accept(action.clone(), receipt, file, name) {
                    errors.push(error);
                }
            }
            Err(error) => {
                retire(file);
                errors.push(error);
            }
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("\n"))
    }
}

#[cfg(test)]
pub(super) fn deliver_for_test(
    action: Action,
    name: Option<String>,
    selected: SelectedFiles,
    accept: impl FnMut(Action, SelectionReceipt, std::fs::File, String) -> Result<(), String>,
) -> Result<(), String> {
    deliver(action, name, selected, accept)
}
