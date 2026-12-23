//! Exact saved-local-note deletion, separate from Recent suggestions.
use super::*;
use seeddesk_app_storage::saved::OperationTask;

#[derive(Clone)]
struct Origin {
    record: Record,
    version: Option<crate::document::Version>,
    generation: u64,
}
enum Answer {
    Prepared(crate::store::DisposalToken),
    Deleted(crate::store::DisposalReceipt),
}
struct Work {
    origin: Origin,
    deleting: bool,
    task: OperationTask<Answer, crate::messages::Notice>,
}
/// An open note whose newest text the store has yet to take. Its stored bytes are what a
/// confirmation is for, so they are inspected only once nothing is on its way to replace them.
struct Settling {
    id: String,
    version: crate::document::Version,
}
struct Confirmation {
    origin: Origin,
    token: crate::store::DisposalToken,
}
#[derive(Default)]
pub(super) struct Deletion {
    generation: u64,
    settling: Option<Settling>,
    work: Option<Work>,
    confirmation: Option<Confirmation>,
}

impl App {
    /// Whether this record is eligible for preparation without storage I/O.
    pub fn local_note_deletion_enabled(&self, selected: &Record) -> bool {
        if self.deletion.work.is_some()
            || self.deletion.settling.is_some()
            || !matches!(selected.backing, Backing::Local { saved: true, .. })
        {
            return false;
        }
        self.tab_index(&selected.id).is_none_or(|index| {
            let tab = &self.tabs[index];
            tab.content_state == ContentState::Ready
                && tab.comparison.is_none()
                && !self.saves.has_tab(&selected.id)
                && !self
                    .authoring
                    .pending_edits(&selected.id, tab.authoring_request)
        })
    }

    fn start_deletion_work(
        &mut self,
        origin: Origin,
        deleting: bool,
        run: impl FnOnce(crate::store::DisposalAccess) -> crate::store::Result<Answer> + Send + 'static,
    ) -> bool {
        let access: crate::store::DisposalAccess = self.store.disposal_access(self.tab_ids());
        #[cfg(not(test))]
        let task = OperationTask::start_typed(move || run(access), self.wake.ringer());
        #[cfg(test)]
        let task: crate::store::Result<_> = Ok(OperationTask::ready_typed(run(access)));
        match task {
            Ok(task) => {
                self.deletion.work = Some(Work {
                    origin,
                    deleting,
                    task,
                });
                self.redraw = true;
                true
            }
            Err(error) => {
                self.report_trouble(error);
                false
            }
        }
    }

    fn report_stale_deletion_preparation(&mut self) {
        self.report_trouble(crate::messages::notice(
            "The note changed after deletion was prepared. Review it again before deleting it.",
            &[],
        ));
    }

    /// Prepares a saved local note for destructive confirmation on finite workers. An open note's
    /// unsaved edits reach the store first; confirmation then fences the exact stored Version so
    /// any byte change invalidates the token.
    pub fn request_local_note_deletion(&mut self, selected: &Record) -> bool {
        if !self.local_note_deletion_enabled(selected) {
            return false;
        }
        self.cancel_local_note_deletion();
        let Some(index) = self.tab_index(&selected.id) else {
            return self.prepare_deletion(Origin {
                record: selected.clone(),
                version: None,
                generation: self.deletion.generation,
            });
        };
        let tab = &self.tabs[index];
        if !matches!(tab.record.backing, Backing::Local { saved: true, .. }) {
            return false;
        }
        self.deletion.settling = Some(Settling {
            id: selected.id.clone(),
            version: tab.document.version(),
        });
        if self.tab_safety(index) != Safety::Safe {
            self.protect(index, false);
        }
        self.prepare_settled_deletion();
        self.deletion.settling.is_some() || self.deletion.work.is_some()
    }

    fn prepare_deletion(&mut self, origin: Origin) -> bool {
        let target = origin.record.id.clone();
        self.start_deletion_work(origin, false, move |access| {
            access.prepare(&target).map(Answer::Prepared)
        })
    }

    /// Inspect the note waiting to be deleted once the store has answered for its text. A store
    /// that refused the text still holds what would be deleted.
    fn prepare_settled_deletion(&mut self) {
        let Some(Settling { id, version }) = &self.deletion.settling else {
            return;
        };
        let version = *version;
        let index = self.tab_index(id);
        if index.is_some_and(|index| self.tab_safety(index) == Safety::Pending) {
            return;
        }
        self.deletion.settling = None;
        self.redraw = true;
        let origin = index.map(|index| Origin {
            record: self.tabs[index].record.clone(),
            version: Some(version),
            generation: self.deletion.generation,
        });
        match origin {
            Some(origin) if self.deletion_origin_current(&origin) => {
                self.prepare_deletion(origin);
            }
            Some(_) => self.report_stale_deletion_preparation(),
            None => {}
        }
    }

    /// The complete exact record to name in the confirmation. No note is
    /// removed until confirm_local_note_deletion is deliberately called.
    pub fn local_note_deletion_confirmation(&self) -> Option<&Record> {
        self.deletion
            .confirmation
            .as_ref()
            .map(|confirmation| confirmation.token.record())
    }
    pub fn local_note_deletion_confirmation_ticket(&self) -> Option<u64> {
        self.deletion
            .confirmation
            .as_ref()
            .map(|confirmation| confirmation.origin.generation)
    }
    pub fn local_note_deletion_is_deleting(&self) -> bool {
        self.deletion
            .work
            .as_ref()
            .is_some_and(|work| work.deleting)
    }
    pub fn local_note_deletion_pending(&self) -> bool {
        self.deletion.settling.is_some()
            || self.deletion.work.as_ref().is_some_and(|work| {
                work.deleting || work.origin.generation == self.deletion.generation
            })
    }
    /// Only this confirmed target is frozen while actual deletion is pending.
    pub fn local_note_deletion_blocks(&self, id: &str) -> bool {
        self.deletion
            .work
            .as_ref()
            .is_some_and(|work| work.deleting && work.origin.record.id == id)
    }
    fn deletion_origin_current(&self, origin: &Origin) -> bool {
        match (origin.version, self.tab_index(&origin.record.id)) {
            (Some(version), Some(index)) => {
                self.tabs[index].document.version() == version
                    && self.tabs[index].record == origin.record
                    && self.tabs[index].content_state == ContentState::Ready
                    && self.tabs[index].comparison.is_none()
                    && !self.saves.has_tab(&origin.record.id)
            }
            (None, None) => true,
            _ => false,
        }
    }
    /// Cancel inspection/confirmation. A confirmed deletion already running
    /// retains its lease and final accounting and cannot be cancelled halfway.
    pub fn cancel_local_note_deletion(&mut self) -> bool {
        if self
            .deletion
            .work
            .as_ref()
            .is_some_and(|work| work.deleting)
        {
            return false;
        }
        self.deletion.generation = self.deletion.generation.wrapping_add(1);
        self.deletion.settling = None;
        self.deletion.confirmation = None;
        self.redraw = true;
        true
    }
    pub fn confirm_local_note_deletion(&mut self) -> bool {
        let Some(confirmation) = self.deletion.confirmation.take() else {
            return false;
        };
        if !self.deletion_origin_current(&confirmation.origin)
            || confirmation.token.record() != &confirmation.origin.record
        {
            self.report_stale_deletion_preparation();
            return false;
        }
        self.start_deletion_work(confirmation.origin, true, move |access| {
            access.dispose(confirmation.token).map(Answer::Deleted)
        })
    }
    pub(super) fn poll_local_note_deletion(&mut self) {
        self.prepare_settled_deletion();
        let Some(answer) = self
            .deletion
            .work
            .as_ref()
            .and_then(|work| work.task.poll())
        else {
            return;
        };
        let work = self
            .deletion
            .work
            .take()
            .expect("completed local-note operation");
        // Cancelled inspections have no authority even to show an error.
        // Confirmed deletion always retains its actual final receipt.
        if !work.deleting && work.origin.generation != self.deletion.generation {
            return;
        }
        match answer {
            Ok(Answer::Prepared(token)) => {
                if self.deletion_origin_current(&work.origin)
                    && token.record() == &work.origin.record
                {
                    self.deletion.confirmation = Some(Confirmation {
                        origin: work.origin,
                        token,
                    });
                } else {
                    self.report_stale_deletion_preparation();
                }
            }
            Ok(Answer::Deleted(receipt)) => {
                self.forget_disposed_claim(work.origin.record.id.clone());
                self.closed_tabs.forget_note(&work.origin.record.id);
                if let Some(index) = self.tab_index(&work.origin.record.id) {
                    self.close_tab_view(index, true);
                }
                if let Some(notice) = receipt.cleanup_pending {
                    self.report_trouble(notice);
                }
            }
            Err(error) => {
                if work.deleting {
                    self.closing_tabs.remove(&work.origin.record.id);
                    self.withdraw_close();
                }
                self.report_trouble(error);
            }
        }
        self.redraw = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_committed_deletion_with_pending_cleanup_removes_its_editable_view() {
        let (mut app, _scratch) = App::scratch("deleted-pending-cleanup-view");
        let record = app.tabs[0].record.clone();
        let id = record.id.clone();
        let origin = Origin {
            record,
            version: Some(app.tabs[0].document.version()),
            generation: app.deletion.generation,
        };
        app.deletion.work = Some(Work {
            origin,
            deleting: true,
            task: OperationTask::ready_typed(Ok(Answer::Deleted(crate::store::DisposalReceipt {
                cleanup_pending: Some(
                    "The deletion is committed, but cleanup is still pending.".into(),
                ),
            }))),
        });
        app.poll_local_note_deletion();
        assert!(
            app.tab_index(&id).is_none(),
            "no authoring survives for the deleted ID"
        );
        assert!(app.status_words().is_trouble());
        assert!(app.status_words().text.contains("cleanup is still pending"));
    }
}
