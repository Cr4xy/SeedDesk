//! Worker-side disposal of one saved local note, fenced across prepare/confirm by live document
//! version and freezing only that note while running.
//! Requires intact stored content with settled recovery, which the caller waits for before preparing
//! an open note; this worker never writes the visible draft or a captured claim, leaving view/claim
//! updates to the caller.

use super::*;
use std::os::unix::fs::MetadataExt;

/// Disposal capability/receipt invariants: no Store, &mut, Clone, or Deref escapes, and captured
/// mine must never be published via write_claim or release.
/// A committed deletion never leaves an editable view, even when retaining a cleanup marker after
/// storage failure.
#[derive(Debug, Default)]
pub struct DisposalReceipt {
    pub cleanup_pending: Option<crate::messages::Notice>,
}

pub struct DisposalAccess {
    store: Store,
}

/// Opaque, intentionally non-Clone confirmation token holding the inspected record and content
/// fingerprint (no document text).
/// Consumed once and only through DisposalAccess belonging to the same window.
#[derive(Debug)]
pub struct DisposalToken {
    record: Record,
    content: ContentFingerprint,
    owner: std::sync::Arc<HeldLock>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ContentFingerprint {
    len: usize,
    hash: u64,
}

impl ContentFingerprint {
    fn of(text: &str) -> Self {
        Self {
            len: text.len(),
            hash: hash_bytes(text.as_bytes()),
        }
    }
}

impl DisposalToken {
    pub fn record(&self) -> &Record {
        &self.record
    }
}

impl Store {
    /// Captures metadata-only DisposalAccess (no I/O) for a worker thread.
    /// Keeps the claim lock alive so another window cannot adopt this window's open notes while
    /// disposal finishes, even if the window closes.
    #[cfg(test)]
    pub fn disposal_access(&self) -> DisposalAccess {
        self.disposal_access_for(self.mine.clone())
    }

    /// The same capability for a window whose store lives on its own worker:
    /// `mine` is the tabs the window shows.
    pub fn disposal_access_for(&self, mine: Vec<String>) -> DisposalAccess {
        let mut store = Self::with_parts(
            self.root.clone(),
            self.memory.clone(),
            self.claim.clone(),
            self.claim_path.clone(),
        );
        store.mine = mine;
        DisposalAccess { store }
    }
}

impl DisposalAccess {
    /// Off-window-thread preflight for deleting a local note: stored bytes must stay unchanged
    /// through confirm while the caller fences the live draft version.
    /// Requires ownership in both captured and live claims, refusing if comparison or ordinary
    /// recovery has not caught up.
    pub fn prepare(&self, id: &str) -> Result<DisposalToken> {
        if self.store.is_unkept() {
            return Err(crate::messages::Notice::from(
                "This window keeps notes only until it closes.",
            ));
        }
        let _guard = self.store.lock()?;
        let state = self.store.read_state()?;
        let (record, content, _) = self.inspect(&state, id)?;
        Ok(DisposalToken {
            record: record.clone(),
            content,
            owner: self.store.claim.as_ref().unwrap().clone(),
        })
    }

    /// Off-window-thread disposal after freezing the target and verifying version; re-checks state,
    /// content, and ownership under the record-list lock while preserving other records and the
    /// live claim.
    /// Deletes app-owned files (or retains a cleanup marker on failure); promises no physical
    /// secure erasure.
    pub fn dispose(&self, token: DisposalToken) -> Result<DisposalReceipt> {
        self.dispose_with_cleanup(token, |store, id| {
            store.remove_recovery(id)?;
            // Remove main content last so no subsequent error can misreport it as retained.
            remove_file_if_present(&store.content_path(id))
        })
    }

    // Cleanup must fail before removing main content or remove it as the final fallible step.
    fn dispose_with_cleanup(
        &self,
        token: DisposalToken,
        cleanup: impl FnOnce(&Store, &str) -> Result<()>,
    ) -> Result<DisposalReceipt> {
        if !self
            .store
            .claim
            .as_ref()
            .is_some_and(|claim| std::sync::Arc::ptr_eq(claim, &token.owner))
        {
            return Err(crate::messages::notice(
                "This deletion belongs to a different Notepad window.",
                &[],
            ));
        }
        if self.store.is_unkept() {
            return Err(crate::messages::Notice::from(
                "This window keeps notes only until it closes.",
            ));
        }
        let _guard = self.store.lock()?;
        let mut state = self.store.read_state()?;
        let (record, content, recovery) = self.inspect(&state, &token.record.id)?;
        if record != &token.record || content != token.content {
            return Err(crate::messages::notice(
                "This note changed after deletion was prepared. Review it again.",
                &[],
            ));
        }

        let before = state.clone();
        state
            .documents
            .retain(|record| record.id != token.record.id);
        state.deleted.insert(token.record.id.clone());
        if let Err(error) = self.store.write_state(&state) {
            // Atomic write can fail after publishing; inspect and roll back even though content is
            // untouched.
            return self.abort_or_report_pending(&before, None, error);
        }
        if let Err(error) = cleanup(&self.store, &token.record.id) {
            return self.abort_or_report_pending(&before, recovery.as_ref(), error);
        }
        // Keep durable tombstone until directory cleanup persists; startup resumes housekeeping on
        // failure.
        let cleanup_pending = self
            .store
            .finish_deletions(&mut state)
            .and_then(|()| self.store.write_state(&state))
            .err()
            .map(Self::pending_notice);
        Ok(DisposalReceipt { cleanup_pending })
    }

    fn pending_notice(error: crate::messages::Notice) -> crate::messages::Notice {
        crate::messages::context(
            "The note is deleted, but removing its retained files is still pending: {error}. Notepad will finish cleanup when it next starts.",
            &[], "error", error,
            "The note is deleted, but removing its retained files is still pending. Notepad will finish cleanup when it next starts.",
        )
    }

    fn abort_or_report_pending(
        &self,
        before: &State,
        recovery: Option<&Recovery>,
        error: crate::messages::Notice,
    ) -> Result<DisposalReceipt> {
        let (notice, restored) = self.restore_after_failure(before, recovery, error);
        if restored {
            Err(notice)
        } else {
            // Deletion is durable and cannot be rolled back; return Ok so the view closes instead
            // of editing a tombstoned ID.
            Ok(DisposalReceipt {
                cleanup_pending: Some(notice),
            })
        }
    }

    fn inspect<'a>(
        &self,
        state: &'a State,
        id: &str,
    ) -> Result<(&'a Record, ContentFingerprint, Option<Recovery>)> {
        if !is_safe_id(id) {
            return Err(crate::messages::notice(
                "This note has an invalid stored name. Its files are kept.",
                &[],
            ));
        }
        let mut matching = state.documents.iter().filter(|record| record.id == id);
        let record = matching
            .next()
            .ok_or_else(|| crate::messages::notice("This note is no longer in the store.", &[]))?;
        if matching.next().is_some() {
            return Err(crate::messages::notice(
                "This note has conflicting stored records. Its files are kept.",
                &[],
            ));
        }
        if !matches!(record.backing, Backing::Local { saved: true, .. }) {
            return Err(crate::messages::notice(
                "Only a saved local Notepad note can be deleted here.",
                &[],
            ));
        }
        if self.store.claimed_elsewhere()?.contains(id) {
            return Err(crate::messages::notice(
                "This note is open in another Notepad window. Its files are kept.",
                &[],
            ));
        }
        if record.open
            && (!self.store.mine.iter().any(|mine| mine == id)
                || !self
                    .current_claim()?
                    .documents
                    .iter()
                    .any(|mine| mine == id))
        {
            return Err(crate::messages::notice(
                "This window no longer owns the open note. Its files are kept.",
                &[],
            ));
        }

        let content = self.store.read_content(id)?.ok_or_else(|| {
            crate::messages::notice(
                "This note's stored text is missing. Deletion was refused.",
                &[],
            )
        })?;
        if content.damaged {
            return Err(crate::messages::notice(
                "This note has damaged text. Its original bytes are kept.",
                &[],
            ));
        }
        let recovery = self.store.read_recovery(id)?;
        if let Some(saved) = &recovery {
            match &saved.view {
                RecoveryState::Comparing { .. } => {
                    return Err(crate::messages::notice(
                        "Finish this note's comparison before deleting it.",
                        &[],
                    ));
                }
                RecoveryState::Ordinary { document } => {
                    if saved.record != *record
                        || document.text != content.text
                        || document.ending != record.line_ending
                        || document.encoding != record.encoding
                        || document.modified != record.modified
                    {
                        return Err(
                            crate::messages::notice("This note has recovery changes that have not been stored yet. Its files are kept.", &[]),
                        );
                    }
                }
            }
        }
        Ok((record, ContentFingerprint::of(&content.text), recovery))
    }

    // Read through a new open file description. Seeking a clone of the
    // HeldLock's descriptor would also move the GUI writer's shared offset.
    // The inode check proves the current path still names our held claim.
    fn current_claim(&self) -> Result<Claim> {
        let file = seeddesk_app_storage::saved::open_regular(&self.store.claim_path)
            .map_err(|error| crate::messages::Notice::from(error.to_string()))?
            .ok_or_else(|| {
                crate::messages::notice("This window's note reservation is missing.", &[])
            })?;
        let current = file.metadata()?;
        let held = self.store.claim.as_ref().unwrap().file().metadata()?;
        if current.dev() != held.dev() || current.ino() != held.ino() {
            return Err(crate::messages::notice(
                "This window's note reservation changed. Its files are kept.",
                &[],
            ));
        }
        let bytes = seeddesk_app_storage::saved::read_regular_file(file)
            .map_err(|error| crate::messages::Notice::from(error.to_string()))?;
        Claim::decode(&bytes)
    }

    fn restore_after_failure(
        &self,
        before: &State,
        recovery: Option<&Recovery>,
        error: crate::messages::Notice,
    ) -> (crate::messages::Notice, bool) {
        self.restore_after_failure_with(before, recovery, error, |state| {
            self.store.write_state(state)
        })
    }

    fn restore_after_failure_with(
        &self,
        before: &State,
        recovery: Option<&Recovery>,
        error: crate::messages::Notice,
        rollback: impl FnOnce(&State) -> Result<()>,
    ) -> (crate::messages::Notice, bool) {
        let unchanged = self
            .store
            .state()
            .load()
            .is_ok_and(|current| current.as_ref() == Some(before));
        let restored = if unchanged { Ok(()) } else { rollback(before) };
        // Rollback may fail after publishing; inspect the stored state to decide whether the note
        // was restored.
        let observed = if restored.is_err() {
            self.store.state().load().ok().flatten()
        } else {
            None
        };
        let restored_state = restored.is_ok() || observed.as_ref() == Some(before);
        let committed = observed
            .as_ref()
            .is_some_and(|state| state.deleted.difference(&before.deleted).next().is_some());
        let summary = crate::messages::text(if restored_state {
            "The note could not be deleted. Its stored text is still kept."
        } else if committed {
            "The deletion is committed, but cleanup is still pending. Notepad will finish removing this note when it next starts."
        } else {
            "The deletion outcome could not be verified. This note is no longer editable here. Its retained files will be checked when Notepad next starts."
        });
        let mut message = format!("{summary}\n{error}");
        if let Err(rollback) = restored {
            message.push_str(&format!(
                "\n{}\n{rollback}",
                crate::messages::text("The deletion record could not be rolled back.")
            ));
        }
        if let Some(saved) = recovery.filter(|_| restored_state) {
            let restored = match self.store.read_recovery(&saved.record.id) {
                Ok(None) => self.store.write_recovery(saved),
                Ok(Some(current)) if current == *saved => Ok(()),
                Ok(Some(_)) => Err(crate::messages::notice(
                    "The recovery copy changed and has been left intact.",
                    &[],
                )),
                Err(error) => Err(error),
            };
            if let Err(rollback) = restored {
                message.push_str(&format!(
                    "\n{}\n{rollback}",
                    crate::messages::text(
                        "Its recovery copy could not be restored. The main text is still kept."
                    )
                ));
            }
        }
        (message.into(), restored_state)
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::open_store;
    use super::*;

    fn saved_note(store: &mut Store, text: &str) -> Record {
        let mut record = store.create_local().unwrap();
        store.write_content(&record.id, text).unwrap();
        record.backing = Backing::Local {
            name: Some("Shopping".into()),
            saved: true,
        };
        store.update(&record).unwrap();
        record
    }

    fn ordinary(record: &Record, text: &str) -> Recovery {
        Recovery {
            record: record.clone(),
            view: RecoveryState::Ordinary {
                document: RecoveryText {
                    text: text.into(),
                    ending: record.line_ending,
                    encoding: record.encoding,
                    modified: record.modified,
                },
            },
        }
    }

    fn hold_state_writer(store: &Store) -> HeldLock {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(store.state().write_lock_path().unwrap())
            .unwrap();
        HeldLock::exclusive_for(file, LockPurpose::named("saved_document_write")).unwrap()
    }

    fn assert_record_kept(store: &Store, record: &Record, text: &str) {
        assert!(store.read_state().unwrap().documents.contains(record));
        assert_eq!(
            store.read_content(&record.id).unwrap().as_deref(),
            Some(text)
        );
    }

    #[test]
    fn saved_local_disposal_removes_only_the_exact_open_or_closed_note() {
        for open in [true, false] {
            let (mut store, scratch) = open_store(if open {
                "dispose-open"
            } else {
                "dispose-closed"
            });
            let mut record = saved_note(&mut store, "finished shopping");
            if !open {
                store.close(&record).unwrap();
                record = store.library().unwrap().remove(0);
            }
            store
                .write_recovery(&ordinary(&record, "finished shopping"))
                .unwrap();
            let access = store.disposal_access();
            let token = access.prepare(&record.id).unwrap();
            assert_eq!(token.record(), &record);
            // Changes to other tabs and preferences after capture survive.
            let other = saved_note(&mut store, "keep this other note");
            let mut another = Store::open(scratch.root.clone()).unwrap();
            another.adopt().unwrap();
            another.set_wrap(true).unwrap();
            let claim = fs::read(&store.claim_path).unwrap();
            let mine = store.mine.clone();
            access.dispose(token).unwrap();
            assert!(!store
                .read_state()
                .unwrap()
                .documents
                .iter()
                .any(|r| r.id == record.id));
            assert_eq!(store.read_content(&record.id).unwrap(), None);
            assert_eq!(store.read_recovery(&record.id).unwrap(), None);
            assert_record_kept(&store, &other, "keep this other note");
            assert!(store.wrap());
            assert_eq!(fs::read(&store.claim_path).unwrap(), claim);
            assert_eq!(
                store.mine, mine,
                "only the live App may update its current claim"
            );
        }
    }

    #[test]
    fn file_backed_and_unsaved_local_notes_are_refused_without_touching_them() {
        let (mut store, scratch) = open_store("dispose-wrong-backing");
        let unsaved = store.create_local().unwrap();
        store.write_content(&unsaved.id, "draft").unwrap();
        let external = scratch.root.join("external.txt");
        seeddesk_atomic_file::write(&external, b"external original").unwrap();
        let file = store
            .open_file(
                &external,
                DiskSignature::of(b"external original", None),
                LineEnding::Lf,
                Default::default(),
                "external original",
            )
            .unwrap()
            .0;
        let access = store.disposal_access();
        assert!(access.prepare(&unsaved.id).is_err());
        assert!(access.prepare(&file.id).is_err());
        assert_record_kept(&store, &unsaved, "draft");
        assert_record_kept(&store, &file, "external original");
        assert_eq!(fs::read(external).unwrap(), b"external original");
    }

    #[test]
    fn stale_content_or_any_changed_record_refuses_the_prepared_deletion() {
        for change in ["same-length", "length", "record", "file", "unsaved"] {
            let (mut store, scratch) = open_store(&format!("dispose-stale-{change}"));
            let mut record = saved_note(&mut store, "original");
            let access = store.disposal_access();
            let token = access.prepare(&record.id).unwrap();
            let text = match change {
                "same-length" => "changed!",
                "length" => "changed and longer",
                _ => "original",
            };
            store.write_content(&record.id, text).unwrap();
            match change {
                "record" => record.line_ending = StoredLineEnding::Crlf,
                "file" => {
                    record.backing = Backing::File {
                        path: scratch.root.join("saved.txt"),
                    }
                }
                "unsaved" => {
                    record.backing = Backing::Local {
                        name: None,
                        saved: false,
                    }
                }
                _ => {}
            }
            store.update(&record).unwrap();
            assert!(access.dispose(token).is_err());
            assert_record_kept(&store, &record, text);
        }
    }

    #[test]
    fn another_live_owner_refuses_even_when_record_and_content_are_unchanged() {
        let (mut store, scratch) = open_store("dispose-live-owner");
        let record = saved_note(&mut store, "original");
        let access = store.disposal_access();
        let token = access.prepare(&record.id).unwrap();
        let mut other = Store::open(scratch.root.clone()).unwrap();
        {
            let _guard = lock_state(&scratch.root).unwrap();
            other.mine.push(record.id.clone());
            other.write_claim().unwrap();
        }
        assert!(access.prepare(&record.id).is_err());
        assert!(access.dispose(token).is_err());
        assert_record_kept(&store, &record, "original");
    }

    #[test]
    fn reopening_a_closed_note_elsewhere_invalidates_the_token() {
        let (mut store, scratch) = open_store("dispose-reopened-elsewhere");
        let record = saved_note(&mut store, "original");
        store.close(&record).unwrap();
        let access = store.disposal_access();
        let token = access.prepare(&record.id).unwrap();
        let mut other = Store::open(scratch.root.clone()).unwrap();
        let reopened = other.reopen(&record.id).unwrap();
        assert!(access.dispose(token).is_err());
        assert_record_kept(&store, &reopened, "original");
    }

    #[test]
    fn captured_mine_never_overrides_the_current_claim_or_another_windows_token() {
        let (mut store, scratch) = open_store("dispose-current-claim");
        let record = saved_note(&mut store, "original");
        let access = store.disposal_access();
        let token = access.prepare(&record.id).unwrap();
        {
            let _guard = lock_state(&scratch.root).unwrap();
            store.mine.clear();
            store.write_claim().unwrap();
        }
        let claim = fs::read(&store.claim_path).unwrap();
        assert!(access.prepare(&record.id).is_err());
        assert!(access.dispose(token).is_err());
        assert_eq!(fs::read(&store.claim_path).unwrap(), claim);
        assert_record_kept(&store, &record, "original");

        let mut other = Store::open(scratch.root.clone()).unwrap();
        let other_record = saved_note(&mut other, "other");
        let other_access = other.disposal_access();
        let token = other_access.prepare(&other_record.id).unwrap();
        assert!(access.dispose(token).is_err());
        assert_record_kept(&other, &other_record, "other");
    }

    #[test]
    fn unreadable_missing_or_damaged_content_refuses_without_removing_the_record() {
        for mode in ["missing", "directory", "damaged"] {
            let (mut store, _scratch) = open_store(&format!("dispose-content-{mode}"));
            let record = saved_note(&mut store, "original");
            let access = store.disposal_access();
            let token = access.prepare(&record.id).unwrap();
            let path = store.content_path(&record.id);
            fs::remove_file(&path).unwrap();
            match mode {
                "directory" => fs::create_dir(&path).unwrap(),
                "damaged" => seeddesk_atomic_file::write(&path, b"damaged\xfftext").unwrap(),
                _ => {}
            }
            assert!(access.prepare(&record.id).is_err());
            assert!(access.dispose(token).is_err());
            assert!(store.read_state().unwrap().documents.contains(&record));
            match mode {
                "directory" => assert!(path.is_dir()),
                "damaged" => assert_eq!(fs::read(path).unwrap(), b"damaged\xfftext"),
                _ => assert!(!path.exists()),
            }
        }
    }

    #[test]
    fn comparison_and_unflushed_ordinary_recovery_refuse_preparation_and_disposal() {
        for comparing in [true, false] {
            let (mut store, _scratch) = open_store(if comparing {
                "dispose-comparison"
            } else {
                "dispose-unflushed"
            });
            let record = saved_note(&mut store, "original");
            let access = store.disposal_access();
            let token = access.prepare(&record.id).unwrap();
            let mut recovery = ordinary(&record, "unflushed draft");
            if comparing {
                let RecoveryState::Ordinary { document } = recovery.view else {
                    unreachable!()
                };
                recovery.view = RecoveryState::Comparing {
                    left: document.clone(),
                    right: document,
                    right_disk: DiskSignature::default(),
                };
            }
            store.write_recovery(&recovery).unwrap();
            assert!(access.prepare(&record.id).is_err());
            assert!(access.dispose(token).is_err());
            assert_record_kept(&store, &record, "original");
            assert_eq!(store.read_recovery(&record.id).unwrap(), Some(recovery));
        }
    }

    #[test]
    fn state_storage_failure_keeps_the_exact_record_recovery_and_main_text() {
        let (mut store, scratch) = open_store("dispose-state-failure");
        let record = saved_note(&mut store, "original");
        let recovery = ordinary(&record, "original");
        store.write_recovery(&recovery).unwrap();
        let access = store.disposal_access();
        let token = access.prepare(&record.id).unwrap();
        let before = fs::read(scratch.root.join("state.json")).unwrap();
        let _busy_writer = hold_state_writer(&store);
        let error = access.dispose(token).unwrap_err();
        assert!(error.contains("could not be deleted"));
        assert!(
            !error.contains("could not be restored"),
            "the state never changed"
        );
        assert_record_kept(&store, &record, "original");
        assert_eq!(store.read_recovery(&record.id).unwrap(), Some(recovery));
        assert_eq!(fs::read(scratch.root.join("state.json")).unwrap(), before);
    }

    #[test]
    fn failed_cleanup_restores_state_and_recovery_before_reporting_failure() {
        let (mut store, scratch) = open_store("dispose-cleanup-failure");
        let record = saved_note(&mut store, "original");
        let recovery = ordinary(&record, "original");
        store.write_recovery(&recovery).unwrap();
        let access = store.disposal_access();
        let token = access.prepare(&record.id).unwrap();
        let before = fs::read(scratch.root.join("state.json")).unwrap();
        let error = access
            .dispose_with_cleanup(token, |store, id| {
                assert!(!store.read_state()?.documents.iter().any(|r| r.id == id));
                store.remove_recovery(id)?;
                Err("injected main-content removal failure".into())
            })
            .unwrap_err();
        assert!(error.contains("injected main-content removal failure"));
        assert!(!error.contains("could not be restored"));
        assert_record_kept(&store, &record, "original");
        assert_eq!(store.read_recovery(&record.id).unwrap(), Some(recovery));
        assert_eq!(fs::read(scratch.root.join("state.json")).unwrap(), before);
    }

    #[test]
    fn failed_rollback_reports_committed_deletion_and_restart_finishes_cleanup() {
        let (mut store, scratch) = open_store("dispose-rollback-failure");
        let record = saved_note(&mut store, "original");
        let access = store.disposal_access();
        let token = access.prepare(&record.id).unwrap();
        let blocked_rollback = std::cell::RefCell::new(None);
        let receipt = access
            .dispose_with_cleanup(token, |store, _id| {
                *blocked_rollback.borrow_mut() = Some(hold_state_writer(store));
                Err("injected cleanup failure".into())
            })
            .unwrap();
        let pending = receipt
            .cleanup_pending
            .expect("the committed deletion is reported as pending cleanup");
        assert!(pending.contains("deletion is committed"));
        assert!(!pending.contains("text is still kept"));
        assert!(store.read_state().unwrap().deleted.contains(&record.id));
        assert_eq!(
            store.read_content(&record.id).unwrap().as_deref(),
            Some("original")
        );
        assert!(!store.read_state().unwrap().documents.contains(&record));
        drop(blocked_rollback);
        drop(access);
        store.release();
        drop(store);
        let mut reopened = Store::open(scratch.root.clone()).unwrap();
        reopened.adopt().unwrap();
        assert_eq!(reopened.recovered_notes(), 0);
        assert!(!reopened
            .library()
            .unwrap()
            .iter()
            .any(|r| r.id == record.id));
        assert_eq!(reopened.read_content(&record.id).unwrap(), None);
        assert!(reopened.read_state().unwrap().deleted.is_empty());
    }

    #[test]
    fn a_late_rollback_error_uses_the_restored_record_instead_of_claiming_deletion() {
        let (mut store, _scratch) = open_store("dispose-late-rollback-error");
        let record = saved_note(&mut store, "original");
        let access = store.disposal_access();
        let before = store.read_state().unwrap();
        let mut deleted = before.clone();
        deleted
            .documents
            .retain(|candidate| candidate.id != record.id);
        deleted.deleted.insert(record.id.clone());
        store.write_state(&deleted).unwrap();
        let (notice, retained) = access.restore_after_failure_with(
            &before,
            None,
            "injected cleanup failure".into(),
            |state| {
                store.write_state(state)?;
                Err("injected error after rollback publication".into())
            },
        );
        assert!(retained, "a published rollback retains the editable note");
        assert!(notice.contains("text is still kept"));
        assert!(!notice.contains("deletion is committed"));
        assert_record_kept(&store, &record, "original");
        assert!(store.read_state().unwrap().deleted.is_empty());
    }
}
