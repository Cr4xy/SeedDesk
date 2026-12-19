use super::super::*;
use crate::{diagnostic_line, hard_link_open_file, sync_directory, ChatAgent};
use anyhow::{bail, ensure, Context, Result};
use seeddesk_core::lock_diagnostics::{
    publish_lock_holder_at, CrossProcessLockPurpose, HeldFlock, LockAcquisitionContext,
    LockAttempt, LockMode, LockProvenance,
};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Seek},
    mem,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};

impl ChatStore {
    /// Create the durable log for a new chat and write its identity line.
    /// The chat's UUID makes the name globally unique, so an existing file is
    /// a hard error, never something to adopt or overwrite.
    pub fn create_recorder(&self, header: &TranscriptRecord) -> Result<TranscriptRecorder> {
        let TranscriptRecord::Created { uuid, .. } = header else {
            bail!("a chat log must be created from its identity record");
        };
        let recorder = self.create_staged_recorder(header)?;
        self.publish_staged_recorder(uuid, recorder)
    }

    /// Writes a new transcript under an unscanned staging name until all initial records are
    /// durable.
    /// Used by duplication so a crash mid-copy never exposes a truncated chat whose Created header
    /// promises full history.
    pub fn create_staged_recorder(&self, header: &TranscriptRecord) -> Result<TranscriptRecorder> {
        let TranscriptRecord::Created { uuid, .. } = header else {
            bail!("a staged chat log must be created from its identity record");
        };
        ensure!(
            is_chat_identity(uuid),
            "a staged chat log names invalid chat identity {uuid:?}"
        );
        let staging_directory = self.stage_directory()?;
        // Shared janitor lock closes the create-then-flock race against janitor cleanup while
        // keeping creations concurrent; released once the stage inode lock is held.
        let mut creation_lock = self.open_stage_janitor_lock(&staging_directory)?;
        let creation_lock = loop {
            match HeldFlock::acquire(
                creation_lock,
                LockMode::Shared,
                false,
                CrossProcessLockPurpose::TranscriptStageCreation,
            )
            .context("coordinate staged transcript creation with janitor")?
            {
                Ok(lock) => break lock,
                Err((returned, LockAttempt::Interrupted)) => creation_lock = returned,
                Err(_) => unreachable!("blocking flock reported contention"),
            }
        };
        let creation_holder = publish_lock_holder_at(
            &staging_directory.join(CHAT_STAGE_JANITOR_LOCK_NAME),
            CrossProcessLockPurpose::TranscriptStageCreation,
            LockMode::Shared,
        )
        .context("publish transcript-stage creation holder")?;
        let path = staging_directory.join(format!(
            "{CHAT_STAGE_FILE_PREFIX}{uuid}-{}{CHAT_STAGE_FILE_SUFFIX}",
            uuid::Uuid::new_v4().simple()
        ));
        let file = OpenOptions::new()
            .create_new(true)
            .read(true)
            .append(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(&path)
            .with_context(|| format!("create staged chat log {}", path.display()))?;
        // The lock is taken through a second descriptor of the recorder's own
        // open file description, which the recorder keeps as its stage lock.
        let stage_lock = match file.try_clone().and_then(|description| {
            HeldFlock::acquire(
                description,
                LockMode::Exclusive,
                true,
                CrossProcessLockPurpose::TranscriptStageWriter,
            )
        }) {
            Ok(Ok(lock)) => lock,
            Ok(Err(_)) => {
                let _ = fs::remove_file(&path);
                bail!(
                    "new staged chat log {} was unexpectedly contended",
                    path.display()
                );
            }
            Err(error) => {
                let _ = fs::remove_file(&path);
                return Err(error)
                    .with_context(|| format!("lock new staged chat log {}", path.display()));
            }
        };
        let context_result = (|| -> Result<()> {
            let context = LockAcquisitionContext::capture(
                CrossProcessLockPurpose::TranscriptStageWriter,
                LockMode::Exclusive,
                LockProvenance::ExclusiveAcquisition,
            )
            .context("capture staged transcript writer acquisition")?;
            diagnostic_line(format!(
                "mutator_lock_acquired context={}\n",
                serde_json::to_string(&context).context("encode staged transcript lock context")?
            ))
        })();
        if let Err(error) = context_result {
            let _ = fs::remove_file(&path);
            return Err(error);
        }
        drop(creation_holder);
        drop(creation_lock);
        let mut recorder = TranscriptRecorder {
            path,
            file,
            _stage_lock: Some(stage_lock),
            publication: TranscriptPublication::Staged,
            failure_reported: false,
            poisoned: None,
            logical_commit_pending: false,
            unsynced_bytes: 0,
            last_sync: seeddesk_core::clock::behaviour(),
            #[cfg(any(test, feature = "test-support"))]
            fault: None,
        };
        if let Err(error) = recorder.record(header) {
            let _ = fs::remove_file(&recorder.path);
            let _ = sync_directory(&staging_directory, "Mutator transcript staging store");
            return Err(error);
        }
        if let Err(error) = sync_directory(&staging_directory, "Mutator transcript staging store") {
            let _ = fs::remove_file(&recorder.path);
            let _ = sync_directory(&staging_directory, "Mutator transcript staging store");
            return Err(error).context("make staged transcript recoverable");
        }
        Ok(recorder)
    }

    /// A new deferred workspace publishes placement intent while its caller
    /// still holds the placement claim. Generic transcript storage remains
    /// independent of workspace materialization, import and fixture paths.
    pub fn create_reserved_chat_recorder(
        &self,
        header: &TranscriptRecord,
    ) -> Result<TranscriptRecorder> {
        let recorder = self.create_staged_recorder(header)?;
        if let TranscriptRecord::Created {
            uuid,
            worktree,
            workspace_deferred: true,
            worktrees_on_demand: true,
            ..
        } = header
        {
            let common = self
                .shared_state_directory
                .parent()
                .context("chat store has no repository")?;
            seeddesk_workflow::worktree_storage::placement::reserve(
                common,
                uuid,
                worktree,
                recorder.path.file_name().and_then(|name| name.to_str()),
            )?;
        }
        Ok(recorder)
    }

    pub fn publish_staged_recorder(
        &self,
        identity: &str,
        recorder: TranscriptRecorder,
    ) -> Result<TranscriptRecorder> {
        self.publish_staged_recorder_observed(identity, recorder, |_| {})
    }

    pub fn publish_staged_recorder_observed(
        &self,
        identity: &str,
        recorder: TranscriptRecorder,
        after_commit: impl FnOnce(&Path),
    ) -> Result<TranscriptRecorder> {
        self.publish_staged_recorder_observed_and_sync(
            identity,
            recorder,
            after_commit,
            |file, _, destination| {
                hard_link_open_file(file, destination, "published chat-history identity")
            },
            |directory| sync_directory(directory, "published chat-history identity"),
        )
    }

    pub fn publish_staged_recorder_observed_and_sync(
        &self,
        identity: &str,
        mut recorder: TranscriptRecorder,
        after_commit: impl FnOnce(&Path),
        link_destination: impl FnOnce(&File, &Path, &Path) -> Result<()>,
        sync_published_directory: impl FnOnce(&Path) -> Result<()>,
    ) -> Result<TranscriptRecorder> {
        ensure!(
            is_chat_identity(identity),
            "cannot publish invalid chat identity {identity:?}"
        );
        let _references = seeddesk_core::lock_diagnostics::diagnostic_reference_publication(
            self.directory
                .parent()
                .context("chat store has no shared directory")?,
        )?;
        let destination = self.log_path(identity);
        let staging_directory = recorder
            .path
            .parent()
            .context("a staged chat log has a parent directory")?
            .to_path_buf();
        let expected_staging_directory = self.stage_directory()?;
        let staged_identity = recorder
            .path
            .file_name()
            .and_then(staged_chat_identity)
            .context("a staged chat log has a valid v2 staging name")?;
        ensure!(
            staging_directory == expected_staging_directory && staged_identity == identity,
            "staged transcript does not belong to chat {identity}"
        );
        let opened = recorder
            .file
            .metadata()
            .with_context(|| format!("inspect open staged chat log {}", recorder.path.display()))?;
        let named = fs::symlink_metadata(&recorder.path)
            .with_context(|| format!("inspect staged chat log {}", recorder.path.display()))?;
        ensure!(
            opened.is_file()
                && opened.uid() == unsafe { libc::geteuid() }
                && opened.nlink() == 1
                && named.is_file()
                && !named.file_type().is_symlink()
                && named.uid() == unsafe { libc::geteuid() }
                && named.dev() == opened.dev()
                && named.ino() == opened.ino(),
            "staged transcript {} was replaced or has an unexpected link topology",
            recorder.path.display()
        );
        if let Err(error) = recorder.file.sync_all() {
            let path = recorder.path.clone();
            // If another allocator holds placement, leave the incomplete
            // stage for the janitor, which retires both names under that claim.
            if let Ok(Some(_placement)) = self.try_lock_worktree_placement() {
                let _ = fs::remove_file(&path);
                if let Some(common) = self.shared_state_directory.parent() {
                    let _ = seeddesk_workflow::worktree_storage::placement::cancel_stage(
                        common,
                        identity,
                        path.file_name()
                            .and_then(|name| name.to_str())
                            .unwrap_or(""),
                    );
                }
            }
            let _ = sync_directory(&staging_directory, "Mutator transcript staging store");
            return Err(error).with_context(|| format!("sync staged chat log {}", path.display()));
        }
        // Pre-checks destination so ordinary UUID collisions are cancelled and cleaned while still
        // .incomplete, before .ready records irrevocable publication intent; the hard link below
        // remains the race authority.
        if fs::symlink_metadata(&destination).is_ok() {
            let path = recorder.path.clone();
            fs::remove_file(&path)
                .with_context(|| format!("cancel staged chat log {}", path.display()))?;
            sync_directory(&staging_directory, "cancelled transcript staging")?;
            bail!(
                "refusing to replace existing chat log {}",
                destination.display()
            );
        }
        // Renames the synced .incomplete file to .ready as a durable publication intent; any crash
        // from here on must finish publication rather than deleting the inode.
        let incomplete_path = recorder.path.clone();
        let ready_name = incomplete_path
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.strip_suffix(CHAT_STAGE_FILE_SUFFIX))
            .map(|name| format!("{name}{CHAT_STAGE_READY_FILE_SUFFIX}"))
            .context("a staged chat log has an incomplete staging name")?;
        let ready_path = staging_directory.join(ready_name);
        fs::rename(&incomplete_path, &ready_path).with_context(|| {
            format!(
                "commit staged chat publication intent {}",
                ready_path.display()
            )
        })?;
        recorder.path = ready_path;
        recorder.publication = TranscriptPublication::Pending;
        #[cfg(any(test, feature = "test-support"))]
        let ready_sync =
            if recorder.fault == Some(TranscriptRecorderFault::ReadyDirectorySyncFailure) {
                recorder.fault = None;
                Err(anyhow::anyhow!("injected ready directory sync failure"))
            } else {
                sync_directory(&staging_directory, "ready transcript publication")
            };
        #[cfg(not(any(test, feature = "test-support")))]
        let ready_sync = sync_directory(&staging_directory, "ready transcript publication");
        if let Err(error) = ready_sync {
            // Rename is already visible; do not roll back or fail here, or the janitor could
            // publish .ready after the caller discards the worktree.
            let _ = diagnostic_line(format!(
                "mutator_chat_ready_sync_deferred chat={identity} reason={}\n",
                serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
            ));
            self.pending_chat_publications
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(identity.to_owned(), recorder.path.clone());
        }
        // Uses a same-filesystem hard link as atomic no-replace publication so a racing/hostile
        // destination cannot be overwritten (unlike check-then-rename); the open descriptor stays
        // bound to the same inode after unlinking the stage path.
        if let Err(error) = link_destination(&recorder.file, &recorder.path, &destination) {
            // Do not delete .ready on link failure (an unsynced unlink could resurrect the chat);
            // keep it for janitor/barrier recovery.
            let _ = diagnostic_line(format!(
                "mutator_chat_publication_link_deferred chat={identity} path={} reason={}\n",
                recorder.path.display(),
                serde_json::to_string(&error.to_string()).unwrap_or_default()
            ));
            self.pending_chat_publications
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(identity.to_owned(), recorder.path.clone());
            // Returning Err here would make the caller abandon state the janitor must still
            // publish; return the recorder and let the barrier retry.
            return Ok(recorder);
        }
        after_commit(&recorder.path);
        // Irreversible commit point: another window can open destination immediately, so subsequent
        // housekeeping failures must not return an error that would tear down the referenced
        // worktree.
        let staging_path = mem::replace(&mut recorder.path, destination);
        if let Err(error) = sync_published_directory(&self.directory) {
            // Do not unlink staging_path until the published directory entry is synced, or power
            // loss could lose both names.
            let _ = diagnostic_line(format!(
                "mutator_chat_publication_sync_failed chat={identity} reason={}\n",
                serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
            ));
            self.pending_chat_publications
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(identity.to_owned(), staging_path);
            return Ok(recorder);
        }
        recorder.publication = TranscriptPublication::Published;
        self.pending_chat_publications
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(identity);
        if let Err(error) = fs::remove_file(&staging_path) {
            // The final complete chat is already visible and must not be
            // rolled back. A hidden stage-name leak is harmless to discovery
            // and preferable to returning a false failure after commit.
            let _ = diagnostic_line(format!(
                "mutator_chat_stage_cleanup_failed chat={identity} path={} reason={}\n",
                staging_path.display(),
                serde_json::to_string(&error.to_string()).unwrap_or_default()
            ));
        }
        if let Err(error) = sync_directory(&staging_directory, "Mutator transcript staging store") {
            // The final link was synced before the hidden name was removed,
            // so the chat remains durable even if this cleanup sync fails.
            let _ = diagnostic_line(format!(
                "mutator_chat_stage_cleanup_sync_failed chat={identity} reason={}\n",
                serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
            ));
        }
        Ok(recorder)
    }

    /// Finish a publication whose initial hard link was transiently refused.
    /// A `.ready` stage is a logical commit, so provider work cannot begin
    /// until its final discoverable name and that directory entry are durable.
    pub fn ensure_chat_publications_durable(&self) -> Result<()> {
        let _references = seeddesk_core::lock_diagnostics::diagnostic_reference_publication(
            self.directory
                .parent()
                .context("chat store has no shared directory")?,
        )?;
        let mut pending = self
            .pending_chat_publications
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // Sync unconditionally: a dead process may have left a visible final link whose dir-sync
        // failed without being in this process's pending map.
        sync_directory(
            &self.directory,
            "published chat histories left by another process",
        )?;
        let publications = pending.clone();
        for (identity, ready) in publications {
            let destination = self.log_path(&identity);
            let file = match OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
                .open(&ready)
            {
                Ok(file) => file,
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    // On NotFound, another window's janitor (or our own before pending recorded the
                    // stage) already linked the .ready inode to destination and synced it.
                    // Confirm destination holds this identity's complete history and ensure
                    // durability rather than failing.
                    self.confirm_published_by_janitor(&identity, &destination, &ready)?;
                    pending.remove(&identity);
                    continue;
                }
                Err(error) => {
                    return Err(error).with_context(|| {
                        format!("open pending chat publication {}", ready.display())
                    })
                }
            };
            let mut file = file;
            let metadata = file.metadata()?;
            let named = fs::symlink_metadata(&ready)
                .with_context(|| format!("reinspect pending publication {}", ready.display()))?;
            ensure!(
                metadata.is_file()
                    && metadata.uid() == unsafe { libc::geteuid() }
                    && named.is_file()
                    && !named.file_type().is_symlink()
                    && named.dev() == metadata.dev()
                    && named.ino() == metadata.ino()
                    && ready.file_name().and_then(staged_chat_entry).is_some_and(
                        |(staged, kind)| { staged == identity && kind == ChatStageKind::Ready }
                    ),
                "pending chat publication {} is not its owned ready stage",
                ready.display()
            );
            validate_complete_chat_log_file(&mut file, &ready, &identity, metadata.len())
                .context("validate pending chat publication before linking it")?;
            match hard_link_open_file(&file, &destination, "pending chat publication") {
                Ok(()) => {}
                Err(error)
                    if error
                        .downcast_ref::<io::Error>()
                        .is_some_and(|error| error.kind() == io::ErrorKind::AlreadyExists) =>
                {
                    let named = fs::symlink_metadata(&destination)?;
                    ensure!(
                        named.is_file()
                            && !named.file_type().is_symlink()
                            && named.dev() == metadata.dev()
                            && named.ino() == metadata.ino(),
                        "pending chat publication conflicts with {}",
                        destination.display()
                    );
                }
                Err(error) => {
                    return Err(error).with_context(|| {
                        format!("retry pending chat publication {}", destination.display())
                    })
                }
            }
            sync_directory(&self.directory, "pending published chat-history identity")?;
            pending.remove(&identity);
        }
        Ok(())
    }

    /// The final chat log a stage janitor published from a `.ready` stage
    /// that is no longer there: an owned plain file holding this identity's
    /// complete history, synced into the store before anything reads it.
    fn confirm_published_by_janitor(
        &self,
        identity: &str,
        destination: &Path,
        ready: &Path,
    ) -> Result<()> {
        let mut published = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(destination)
            .with_context(|| {
                format!(
                    "open pending chat publication {}, whose final name {} is missing too",
                    ready.display(),
                    destination.display()
                )
            })?;
        let metadata = published.metadata()?;
        ensure!(
            metadata.is_file() && metadata.uid() == unsafe { libc::geteuid() },
            "the chat history {} published from {} is not this user's plain file",
            destination.display(),
            ready.display()
        );
        validate_complete_chat_log_file(&mut published, destination, identity, metadata.len())
            .context("validate a chat history a stage janitor published")?;
        sync_directory(&self.directory, "pending published chat-history identity")
    }

    /// Opens an existing chat log for appending on resume; a missing log is a hard error and must
    /// never create a new one.
    pub fn open_recorder(&self, identity: &str) -> Result<TranscriptRecorder> {
        self.open_recorder_observed(identity, || {})
    }

    pub fn open_recorder_observed(
        &self,
        identity: &str,
        after_validation: impl FnOnce(),
    ) -> Result<TranscriptRecorder> {
        self.open_recorder_observed_and_sync(identity, after_validation, File::sync_data)
    }

    pub fn open_recorder_observed_and_sync(
        &self,
        identity: &str,
        after_validation: impl FnOnce(),
        sync_validated: impl FnOnce(&File) -> io::Result<()>,
    ) -> Result<TranscriptRecorder> {
        let path = self.log_path(identity);
        let mut file = OpenOptions::new()
            .read(true)
            .append(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(&path)
            .with_context(|| {
                format!(
                    "open chat log {} for recovery and appending",
                    path.display()
                )
            })?;
        let opened = file
            .metadata()
            .with_context(|| format!("inspect chat log {}", path.display()))?;
        if !opened.is_file() || opened.uid() != unsafe { libc::geteuid() } {
            bail!(
                "chat log {} must be a regular file owned by this user",
                path.display()
            );
        }
        recover_incomplete_chat_tail(&mut file, &path)?;
        let validated_length = file
            .metadata()
            .with_context(|| format!("inspect recovered chat log {}", path.display()))?
            .len();
        validate_complete_chat_log_file(&mut file, &path, identity, validated_length)?;
        after_validation();

        // Runs symlink_metadata after all fd-based validation so replacement-by-rename and
        // symlink-swap races between validation and append are closed.
        let named = fs::symlink_metadata(&path)
            .with_context(|| format!("reinspect chat log {} after validation", path.display()))?;
        ensure!(
            named.is_file()
                && !named.file_type().is_symlink()
                && named.uid() == unsafe { libc::geteuid() }
                && named.dev() == opened.dev()
                && named.ino() == opened.ino(),
            "chat log {} was replaced while it was opened for appending",
            path.display()
        );
        let final_metadata = file
            .metadata()
            .with_context(|| format!("reinspect open chat log {}", path.display()))?;
        ensure!(
            final_metadata.len() == validated_length,
            "chat log {} changed while it was validated",
            path.display()
        );
        file.seek(io::SeekFrom::End(0))
            .with_context(|| format!("seek to end of chat log {}", path.display()))?;
        // Flush validated bytes left by a prior dead/poisoned writer before acknowledging new
        // progress.
        sync_validated(&file)
            .with_context(|| format!("sync validated chat log {} before append", path.display()))?;
        Ok(TranscriptRecorder {
            path,
            file,
            _stage_lock: None,
            publication: TranscriptPublication::Published,
            failure_reported: false,
            poisoned: None,
            logical_commit_pending: false,
            unsynced_bytes: 0,
            last_sync: seeddesk_core::clock::behaviour(),
            #[cfg(any(test, feature = "test-support"))]
            fault: None,
        })
    }
    /// Completes visible .ready publication intents before concluding a duplicate receipt is
    /// absent, preventing a retry from creating a second duplicate alongside a crashed
    /// predecessor's .ready stage.
    pub fn recover_chat_publication_intents(&self) -> Result<()> {
        self.recover_chat_publication_intents_with(
            || self.cleanup_abandoned_chat_stages(),
            || self.await_deferred_chat_stages(),
        )
    }

    /// Observe the wait at its actual boundary, including debt carried from
    /// an earlier pass. Tests release a real held stage here, on this thread.
    #[cfg(any(test, feature = "test-support"))]
    pub fn recover_chat_publication_intents_observing_wait(
        &self,
        mut before_wait: impl FnMut(),
    ) -> Result<()> {
        self.recover_chat_publication_intents_with(
            || self.cleanup_abandoned_chat_stages(),
            || {
                before_wait();
                self.await_deferred_chat_stages()
            },
        )
    }

    fn recover_chat_publication_intents_with(
        &self,
        mut pass: impl FnMut() -> Result<ChatStageCleanup>,
        mut await_deferred: impl FnMut() -> Result<bool>,
    ) -> Result<()> {
        for _ in 0..MAX_CHAT_STAGE_JANITOR_BACKGROUND_PASSES {
            let cleanup = pass()?;
            if cleanup.janitor_busy {
                // Wait for the active janitor pass instead of spinning on cheap lock refusals and
                // burning the pass budget while the holder is descheduled.
                self.await_chat_stage_janitor()?;
                continue;
            }
            if !cleanup.more_possible && cleanup.publication_debt > 0 {
                bail!("transcript publication recovery could not publish {} committed transcripts; retry the exact duplicate operation", cleanup.publication_debt);
            }
            if !cleanup.more_possible && cleanup.deferred_publications == 0 {
                return self.ensure_chat_publications_durable();
            }
            // A traversal with deferred_publications > 0 cannot rule out a committed duplicate yet;
            // wait for the creator holding the stage lock, and fail closed if it stays locked past
            // the bound so the exact UUID can retry.
            if cleanup.deferred_publications > 0 && !await_deferred()? {
                break;
            }
        }
        bail!(
            "transcript publication recovery still has work after {} bounded passes; retry the exact duplicate operation",
            MAX_CHAT_STAGE_JANITOR_BACKGROUND_PASSES
        )
    }

    /// Resolves a Duplicate whose response may have been lost using the Created header as
    /// transaction receipt, which shares the synced inode and becomes discoverable atomically at
    /// publication.
    pub fn completed_hosted_duplicate(
        &self,
        request_id: &str,
        source_identity: &str,
        agent: ChatAgent,
        chat_id: u64,
    ) -> Result<Option<String>> {
        let entries = fs::read_dir(&self.directory).with_context(|| {
            format!(
                "list shared Mutator chat-history store {} for a completed duplicate",
                self.directory.display()
            )
        })?;
        let mut completed = None;
        for entry in entries {
            let entry = entry.with_context(|| {
                format!(
                    "list shared Mutator chat-history store {} for a completed duplicate",
                    self.directory.display()
                )
            })?;
            let name = entry.file_name();
            let Some(identity) = name
                .to_str()
                .and_then(|name| name.strip_suffix(CHAT_LOG_SUFFIX))
                .filter(|identity| is_chat_identity(identity))
            else {
                continue;
            };
            // Skips unrelated damaged chat logs so they do not block duplicating healthy chats; a
            // matching receipt was synced as one valid first line after publication recovery
            // completed above.
            let Some(header) = open_chat_log_header(&entry.path()).ok().flatten() else {
                continue;
            };
            if header.duplicate_request_id.as_deref() != Some(request_id) {
                continue;
            }
            ensure!(
                header.uuid == identity,
                "duplicate request {request_id} was published under a mismatched transcript filename"
            );
            ensure!(
                header.duplicated_from.as_deref() == Some(source_identity)
                    && header.agent == agent
                    && header.chat == chat_id,
                "duplicate request {request_id} already names a different durable operation"
            );
            ensure!(
                completed.as_deref().is_none_or(|found| found == identity),
                "duplicate request {request_id} names more than one durable chat"
            );
            completed = Some(identity.to_owned());
        }
        Ok(completed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests_prelude::*;
    use seeddesk_core::lock_diagnostics::contention;

    #[test]
    fn a_committed_duplicate_link_failure_is_recovery_debt_until_the_same_inode_publishes() {
        let (_temporary, store) = test_chat_store();
        let identity = "83838383838383838383838383838383";
        let request = "550e8400-e29b-41d4-a716-446655440008";
        let mut header = test_created_record(identity, 83);
        if let TranscriptRecord::Created {
            duplicate_request_id,
            duplicated_from,
            duplicated_messages,
            ..
        } = &mut header
        {
            *duplicate_request_id = Some(request.to_owned());
            *duplicated_from = Some("84848484848484848484848484848484".to_owned());
            *duplicated_messages = Some(0);
        }
        let recorder = store.create_staged_recorder(&header).unwrap();
        recorder.file.sync_all().unwrap();
        let ready = recorder.path.with_file_name(format!(
            "{CHAT_STAGE_FILE_PREFIX}{identity}-{}{CHAT_STAGE_READY_FILE_SUFFIX}",
            "a".repeat(32)
        ));
        fs::rename(&recorder.path, &ready).unwrap();
        let inode = fs::metadata(&ready).unwrap().ino();
        drop(recorder);
        let replacement = independently_reopened_chat_store(&store);
        let failed = replacement.recover_chat_publication_intents_with(
            || {
                replacement.cleanup_abandoned_chat_stages_with_link(|_, _| {
                    Err(io::Error::from_raw_os_error(libc::ENOSPC).into())
                })
            },
            || replacement.await_deferred_chat_stages(),
        );
        assert!(format!("{:#}", failed.unwrap_err()).contains("could not publish"));
        assert!(ready.exists());
        assert!(!store.log_path(identity).exists());
        replacement.recover_chat_publication_intents().unwrap();
        assert_eq!(fs::metadata(store.log_path(identity)).unwrap().ino(), inode);
        assert!(!ready.exists());
    }

    #[test]
    fn publication_debt_survives_the_end_of_a_later_bounded_pass() {
        seeddesk_test_seal::seal_test!();
        let (temporary, store) = test_chat_store();
        let clock = seeddesk_core::clock::harness::HarnessClock::install(temporary.path());
        let identity = "87878787878787878787878787878787";
        let recorder = store
            .create_staged_recorder(&test_created_record(identity, 1))
            .unwrap();
        let recorder = store
            .publish_staged_recorder_observed_and_sync(
                identity,
                recorder,
                |_| {},
                |_, _, _| Err(io::Error::from_raw_os_error(libc::ENOSPC).into()),
                |_| Ok(()),
            )
            .unwrap();
        drop(recorder);
        let replacement = independently_reopened_chat_store(&store);
        let first = loop {
            let pass = replacement
                .cleanup_abandoned_chat_stages_with_link(|_, _| {
                    clock.advance(super::super::MAX_CHAT_STAGE_JANITOR_TIME);
                    Err(io::Error::from_raw_os_error(libc::ENOSPC).into())
                })
                .unwrap();
            if !pass.janitor_busy {
                break pass;
            }
            assert!(replacement.await_chat_stage_janitor().unwrap());
        };
        assert!(first.more_possible);
        assert_eq!(first.publication_debt, 1);
        let last = loop {
            let pass = replacement
                .cleanup_abandoned_chat_stages_with_link(|_, _| {
                    unreachable!("the ready entry was already traversed")
                })
                .unwrap();
            if !pass.janitor_busy {
                break pass;
            }
            assert!(replacement.await_chat_stage_janitor().unwrap());
        };
        assert!(!last.more_possible);
        assert_eq!(last.publication_debt, 1);
        replacement.inject_ready_link_error(Some(libc::ENOSPC));
        assert!(!replacement.finish_chat_stage_traversal(false).unwrap());
        replacement.inject_ready_link_error(None);
        replacement.recover_chat_publication_intents().unwrap();
        assert!(store.log_path(identity).exists());
    }

    #[test]
    fn a_barrier_accepts_a_ready_stage_another_janitor_already_published() {
        // Verifies under seeded lock contention that a janitor pass encountering an injected holder
        // on a .ready stage waits it out instead of treating the skipped stage as resolved.
        let met = (0..16)
            .map(|seed| {
                contention::with_seed(Some(seed), || {
                    let before = contention::injected_holders();
                    a_ready_stage_another_janitor_published_reaches_the_barrier();
                    contention::injected_holders() - before
                })
            })
            .sum::<u64>();
        assert!(met > 0, "no schedule held a lock this publication meets");
    }

    fn a_ready_stage_another_janitor_published_reaches_the_barrier() {
        let (_temporary, store) = contention::with_seed(None, test_chat_store);
        let identity = "84848484848484848484848484848484";
        let recorder = store
            .create_staged_recorder(&test_created_record(identity, 84))
            .unwrap();
        let recorder = store
            .publish_staged_recorder_observed_and_sync(
                identity,
                recorder,
                |_| {},
                |_, _, _| Err(io::Error::from_raw_os_error(libc::ENOSPC).into()),
                |_| Ok(()),
            )
            .unwrap();
        drop(recorder);
        // Reproduces another window's janitor publishing and removing a .ready stage while this
        // store still has it in pending (same as our own janitor winning before the refused first
        // link records it).
        let other_window = independently_reopened_chat_store(&store);
        assert!(other_window.finish_chat_stage_traversal(false).unwrap());
        assert!(store.log_path(identity).exists());
        store.ensure_chat_publications_durable().unwrap();
        // Nothing is left pending: the next barrier has nothing to finish.
        store.ensure_chat_publications_durable().unwrap();
    }

    #[test]
    fn a_barrier_still_refuses_a_vanished_ready_stage_with_no_published_history() {
        let (_temporary, store) = test_chat_store();
        let identity = "83838383838383838383838383838383";
        let recorder = store
            .create_staged_recorder(&test_created_record(identity, 83))
            .unwrap();
        let recorder = store
            .publish_staged_recorder_observed_and_sync(
                identity,
                recorder,
                |_| {},
                |_, _, _| Err(io::Error::from_raw_os_error(libc::ENOSPC).into()),
                |_| Ok(()),
            )
            .unwrap();
        let ready = recorder.path.clone();
        drop(recorder);
        fs::remove_file(&ready).unwrap();
        let refusal = store.ensure_chat_publications_durable().unwrap_err();
        assert!(
            format!("{refusal:#}").contains("is missing too"),
            "{refusal:#}"
        );
    }

    #[test]
    fn a_conflicting_ready_destination_is_not_publication_debt() {
        let (_temporary, store) = test_chat_store();
        let identity = "85858585858585858585858585858585";
        let recorder = store
            .create_staged_recorder(&test_created_record(identity, 85))
            .unwrap();
        recorder.file.sync_all().unwrap();
        let ready = recorder.path.with_file_name(format!(
            "{CHAT_STAGE_FILE_PREFIX}{identity}-{}{CHAT_STAGE_READY_FILE_SUFFIX}",
            "a".repeat(32)
        ));
        fs::rename(&recorder.path, &ready).unwrap();
        drop(recorder);
        seeddesk_atomic_file::write(store.log_path(identity), b"outside actor\n").unwrap();
        let replacement = independently_reopened_chat_store(&store);
        replacement.recover_chat_publication_intents().unwrap();
        assert!(ready.exists());
        assert_eq!(
            fs::read(store.log_path(identity)).unwrap(),
            b"outside actor\n"
        );
    }

    #[test]
    fn recovery_waits_out_another_janitor_pass_instead_of_giving_up() {
        let (_temporary, store) = test_chat_store();
        let directory = store.stage_directory().unwrap();
        // Acquires the janitor lock directly rather than via an offer so any injected contention
        // holder is waited out instead of causing a spurious test-setup failure.
        let other_pass = HeldFlock::acquire(
            store.open_stage_janitor_lock(&directory).unwrap(),
            LockMode::Exclusive,
            false,
            CrossProcessLockPurpose::TranscriptStageJanitor,
        )
        .unwrap()
        .expect("a blocking acquisition waits for the janitor");
        assert!(store.cleanup_abandoned_chat_stages().unwrap().janitor_busy);

        // Synchronizes on CHAT_STAGE_JANITOR_AWAITED before dropping the lock to prove recovery
        // blocks on the held janitor instead of burning bounded passes on immediate retries.
        let awaited = crate::CHAT_STAGE_JANITOR_AWAITED.subscribe().unwrap();
        let recovering = {
            let store = store.clone();
            thread::spawn(move || store.recover_chat_publication_intents())
        };
        let deadline = test_deadline(Duration::from_secs(10));
        let waited = seeddesk_wait::ready(&*awaited, seeddesk_wait::Interest::Readable, &|| {
            seeddesk_test_seal::hang_guard::remaining(deadline)
        })
        .unwrap();
        if !waited {
            let outcome = recovering.is_finished().then(|| recovering.join().unwrap());
            panic!("recovery never waited for the janitor another pass held: {outcome:?}");
        }
        drop(other_pass);
        recovering.join().unwrap().unwrap();
    }

    /// The earlier recovery, kept to prove that seeded lock
    /// contention finds what it got wrong: a pass that found the janitor busy
    /// spent one of its bounded passes, and the next looked again at once.
    fn recover_counting_busy_passes(store: &ChatStore) -> Result<()> {
        for _ in 0..MAX_CHAT_STAGE_JANITOR_BACKGROUND_PASSES {
            let cleanup = store.cleanup_abandoned_chat_stages()?;
            if !cleanup.more_possible && cleanup.deferred_publications == 0 {
                return store.ensure_chat_publications_durable();
            }
            if cleanup.deferred_publications > 0 && !store.await_deferred_chat_stages()? {
                break;
            }
        }
        bail!(
            "transcript publication recovery still has work after {} bounded passes",
            MAX_CHAT_STAGE_JANITOR_BACKGROUND_PASSES
        )
    }

    fn recover_under_seed(
        seed: u64,
        thread: &str,
        rounds: u64,
        recover: fn(&ChatStore) -> Result<()>,
    ) -> Vec<(Result<()>, u64, Duration)> {
        thread::Builder::new()
            .name(thread.to_owned())
            .spawn(move || {
                contention::with_seed(Some(seed), || {
                    (0..rounds)
                        .map(|_| {
                            let (_temporary, store) = contention::with_seed(None, test_chat_store);
                            let injected = contention::injected_holders();
                            let started = seeddesk_test_seal::hang_guard::now();
                            let outcome = recover(&store);
                            let took = seeddesk_test_seal::hang_guard::since(started);
                            (outcome, contention::injected_holders() - injected, took)
                        })
                        .collect()
                })
            })
            .unwrap()
            .join()
            .unwrap()
    }

    /// The first of the early rounds whose first pass, on a thread called
    /// `thread` under `seed`, meets an injected holder, and its hold: every
    /// round before it makes exactly one acquisition.
    fn first_round_holding(thread: &str, seed: u64) -> Option<(u64, Duration)> {
        (0..64).find_map(|attempt| {
            contention::scheduled_hold(seed, contention::rate(), thread, JANITOR, attempt)
                .map(|hold| (attempt, hold))
        })
    }

    const JANITOR: CrossProcessLockPurpose = CrossProcessLockPurpose::TranscriptStageJanitor;

    /// Proves under deterministic seeded lock contention that busy-counting recovery burns all
    /// passes inside a single injected hold, while waiting recovery passes every round.
    #[test]
    fn seeded_contention_fails_recovery_that_counts_busy_passes_and_not_one_that_waits() {
        seeddesk_test_seal::seal_test!();
        let clock_directory = tempfile::tempdir().unwrap();
        // Installs HarnessClock to freeze behaviour time so host descheduling cannot expire a 5ms
        // slice, add extra janitor offers, and shift seeded rounds; injected holders still release
        // via real-time waits.
        let _clock = seeddesk_core::clock::harness::HarnessClock::install(clock_directory.path());
        // Seeds whose holder holds for a good while, so recovery's passes,
        // microseconds each, all fall inside it.
        let seeds = (0..)
            .filter(|seed| {
                first_round_holding(&format!("counting {seed}"), *seed)
                    .is_some_and(|(_, hold)| hold >= Duration::from_millis(60))
            })
            .take(8);
        for seed in seeds {
            let counting = format!("counting {seed}");
            let (round, hold) = first_round_holding(&counting, seed).unwrap();
            let rounds =
                recover_under_seed(seed, &counting, round + 1, recover_counting_busy_passes);
            for (number, (outcome, injected, _)) in rounds.iter().enumerate().take(rounds.len() - 1)
            {
                assert_eq!(
                    *injected, 0,
                    "seed {seed} round {number} met a holder early"
                );
                assert!(outcome.is_ok(), "seed {seed} round {number}: {outcome:?}");
            }
            let (outcome, injected, took) = rounds.last().unwrap();
            assert_eq!(*injected, 1, "seed {seed} round {round} met no holder");
            // Its passes cost microseconds each, so it fails unless the host
            // stalled it for longer than the holder held, which proves
            // nothing either way.
            match outcome {
                Err(error) => assert!(
                    error.to_string().contains("bounded passes"),
                    "seed {seed}: {error:#}"
                ),
                Ok(()) => assert!(
                    *took >= hold,
                    "seed {seed}: recovery that counts busy passes outlasted a holder of {hold:?} \
                     in {took:?}"
                ),
            }

            let waiting = format!("waiting {seed}");
            let (round, _) = first_round_holding(&waiting, seed)
                .expect("the schedule gives about one round in eight a holder");
            let rounds = recover_under_seed(
                seed,
                &waiting,
                round + 2,
                ChatStore::recover_chat_publication_intents,
            );
            assert_eq!(rounds[usize::try_from(round).unwrap()].1, 1, "seed {seed}");
            for (number, (outcome, _, _)) in rounds.iter().enumerate() {
                assert!(outcome.is_ok(), "seed {seed} round {number}: {outcome:?}");
            }
        }
    }

    #[test]
    fn a_staged_duplicate_is_invisible_until_its_complete_log_is_durable() {
        let (_temporary, store) = test_chat_store();
        let identity = "11111111111111111111111111111111";
        let header = test_created_record(identity, 11);
        let mut recorder = store.create_staged_recorder(&header).unwrap();
        recorder
            .record(&TranscriptRecord::User {
                item: Some("duplicate-user".to_owned()),
                text: "the copied conversation is not complete yet".to_owned(),
                at_unix_ms: Some(12),
            })
            .unwrap();

        assert!(!store.log_path(identity).exists());
        assert!(store.scan_chat_logs().unwrap().is_empty());
        assert_ne!(recorder.path, store.log_path(identity));

        let recorder = store.publish_staged_recorder(identity, recorder).unwrap();
        assert_eq!(recorder.path, store.log_path(identity));
        assert_eq!(store.scan_chat_logs().unwrap().len(), 1);
        let loaded = open_chat_log(&store.log_path(identity)).unwrap().unwrap();
        assert_eq!(loaded.messages.len(), 1);
        assert_eq!(
            loaded.messages[0].text,
            "the copied conversation is not complete yet"
        );
    }

    #[test]
    fn committed_chat_publication_survives_staging_name_cleanup_failure() {
        let (_temporary, store) = test_chat_store();
        let identity = "12121212121212121212121212121212";
        let header = test_created_record(identity, 12);
        let staged = store.create_staged_recorder(&header).unwrap();
        let recorder = store
            .publish_staged_recorder_observed(identity, staged, |staging_path| {
                // Replaces the hidden staging path with a directory after the hard link exists so
                // remove_file fails deterministically without affecting the published inode.
                fs::remove_file(staging_path).unwrap();
                fs::create_dir(staging_path).unwrap();
            })
            .unwrap();

        assert_eq!(recorder.path, store.log_path(identity));
        assert!(open_chat_log(&recorder.path).unwrap().is_some());
        assert_eq!(store.scan_chat_logs().unwrap().len(), 1);
    }

    #[test]
    fn recorder_rejects_growth_during_its_validation_commit_boundary() {
        let (_temporary, store) = test_chat_store();
        let identity = "0000000000000000000000000000003b";
        drop(
            store
                .create_recorder(&test_created_record(identity, 1))
                .unwrap(),
        );
        let path = store.log_path(identity);
        let appended = format!(
            "{}\n",
            serde_json::to_string(&TranscriptRecord::System {
                text: "concurrent append".to_owned(),
                at_unix_ms: None,
            })
            .unwrap()
        );
        let error = store
            .open_recorder_observed(identity, || {
                OpenOptions::new()
                    .append(true)
                    .open(&path)
                    .unwrap()
                    .write_all(appended.as_bytes())
                    .unwrap();
            })
            .unwrap_err();
        assert!(format!("{error:#}").contains("changed while it was validated"));
    }
}
