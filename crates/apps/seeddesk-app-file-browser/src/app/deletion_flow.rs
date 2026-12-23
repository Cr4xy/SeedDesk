//! The existing delete confirmation owns its prepared parent capabilities.
use super::{App, Dialog, DialogKind, Request};
use crate::explorer_locale as ui;
use crate::files;
use std::path::PathBuf;

impl App {
    /// Handoff from selected-path gathering. All filesystem acquisition is
    /// deferred to the worker; this method only creates cancellable progress.
    pub(crate) fn prepare_permanent_paths(&mut self, paths: Vec<PathBuf>) {
        self.prepare_permanent_paths_owned(paths.into());
    }

    pub(crate) fn prepare_permanent_paths_retained(
        &mut self,
        paths: Vec<PathBuf>,
        cleanup: seeddesk_app_ui::clipboard::SharedContentRetirement,
    ) {
        self.prepare_permanent_paths_owned(crate::deletion::Paths::retained(paths, cleanup));
    }

    fn prepare_permanent_paths_owned(&mut self, paths: crate::deletion::Paths) {
        if paths.as_slice().is_empty() {
            self.say_quiet_key("There are no items to delete.");
            return;
        }
        let mut dialog = Dialog::new(
            DialogKind::Notice,
            ui::key("Delete Permanently"),
            ui::key("delete.preparing"),
        );
        dialog.confirm.clear();
        dialog.localized[2] = None;
        dialog.waiting = true;
        let (owner, command) = crate::deletion::Preparation::with_paths(dialog.identity, paths);
        dialog.deletion_preparation = Some(owner);
        self.dialog = Some(dialog);
        self.ask(Request::PreparePermanentDelete(command));
    }

    pub(crate) fn permanent_delete_prepared(
        &mut self,
        request: u64,
        paths: Vec<PathBuf>,
        result: Result<crate::deletion::PreparedDeletion, ui::Presented>,
    ) -> bool {
        self.permanent_delete_prepared_retained(request, paths.into(), result)
    }

    pub(crate) fn permanent_delete_prepared_retained(
        &mut self,
        request: u64,
        paths: crate::deletion::Paths,
        result: Result<crate::deletion::PreparedDeletion, ui::Presented>,
    ) -> bool {
        if !self
            .dialog
            .as_ref()
            .and_then(|dialog| dialog.deletion_preparation.as_ref())
            .is_some_and(|pending| pending.request() == request)
        {
            return false;
        }
        self.cancel_press();
        self.window_paste = None;
        self.dialog = None;
        match result {
            Ok(prepared) => {
                // The capability, not the display list, is the deletion input.
                // Keep only the count and four names in the question; release
                // the returned allocation without a content-sized UI clone.
                let (count, names) = preview_paths(paths.as_slice());
                self.show_permanent_confirmation_named(
                    false,
                    DialogKind::ConfirmPermanent {
                        paths: Vec::new(),
                        items: Vec::new(),
                    },
                    Some(prepared),
                    0,
                    count,
                    names,
                );
            }
            Err(reason) => self.say_trouble(reason),
        }
        true
    }

    pub(crate) fn deletion_worker_stopped(&mut self) -> bool {
        if !self.release_deletion_dialog() {
            return false;
        }
        self.say_trouble_key("delete.worker_stopped");
        true
    }

    pub(crate) fn release_deletion_dialog(&mut self) -> bool {
        if !self.dialog.as_ref().is_some_and(|dialog| {
            dialog.deletion_preparation.is_some() || dialog.prepared_deletion.is_some()
        }) {
            return false;
        }
        self.dialog = None;
        true
    }

    /// Say how many files and folders a running permanent deletion has removed.
    pub(super) fn deletion_progressed(&mut self, entries: u64) {
        if self.busy.is_some() && !self.transfer_cancel_requested {
            self.set_busy_owned(ui::counted(
                "delete.progress",
                usize::try_from(entries).unwrap_or(usize::MAX),
                &[],
            ));
        }
    }

    pub(super) fn show_permanent_confirmation(
        &mut self,
        empty: bool,
        paths: Vec<PathBuf>,
        items: Vec<crate::trash::Item>,
        prepared: Option<crate::deletion::PreparedDeletion>,
        unreadable: usize,
    ) {
        let (count, names) = if items.is_empty() {
            preview_paths(&paths)
        } else {
            (
                items.len(),
                items.iter().take(4).map(|i| i.entry.name.clone()).collect(),
            )
        };
        self.show_permanent_confirmation_named(
            empty,
            DialogKind::ConfirmPermanent { paths, items },
            prepared,
            unreadable,
            count,
            names,
        );
    }

    fn show_permanent_confirmation_named(
        &mut self,
        empty: bool,
        kind: DialogKind,
        prepared: Option<crate::deletion::PreparedDeletion>,
        unreadable: usize,
        count: usize,
        names: Vec<String>,
    ) {
        if count == 0 {
            self.say_quiet_key("There are no items to delete.");
            return;
        }
        let title = if empty {
            ui::key("Empty Trash?")
        } else {
            ui::counted("delete.title.count", count, &[])
        };
        let mut body = ui::Presented::with_detail(
            ui::counted(
                if empty {
                    "delete.body.empty"
                } else {
                    "delete.body"
                },
                count,
                &[],
            ),
            names.join(", "),
        );
        if unreadable > 0 {
            body = ui::combine(
                body,
                ui::counted("trash.empty.unreadable.left", unreadable, &[]).into(),
            );
        }
        let mut dialog = Dialog::new(kind, title, body).confirming(ui::key(if empty {
            "Empty Trash"
        } else {
            "Delete Permanently"
        }));
        dialog.danger = true;
        dialog.prepared_deletion = prepared;
        self.dialog = Some(dialog);
    }
}

fn preview_paths(paths: &[PathBuf]) -> (usize, Vec<String>) {
    (
        paths.len(),
        paths
            .iter()
            .take(4)
            .map(|p| files::display_name(p))
            .collect(),
    )
}
