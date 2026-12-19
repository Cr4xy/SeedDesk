use super::super::*;
use crate::{
    create_or_verify_real_subdirectory, hard_link_open_file, require_owned_real_directory,
    restrict_directory_mode, sync_directory,
};
use anyhow::{ensure, Context, Result};
use seeddesk_core::lock_diagnostics::{
    clear_lock_provenance_at, publish_lock_context, CrossProcessLockPurpose, HeldFlock, LockMode,
    LockProvenance,
};
use std::{
    ffi::OsStr,
    fs::{self, File, OpenOptions},
    io,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::Duration,
};

/// Private namespace for crash-recoverable transcript publication stages.
/// Writers retain an inode lock until publication, and the dedicated
/// namespace contains no ordinary chat-store entries.
pub const CHAT_STAGE_DIRECTORY_NAME: &str = ".transcript-stages-v2";
pub const CHAT_STAGE_FILE_PREFIX: &str = ".stage-v2-";
pub const CHAT_STAGE_FILE_SUFFIX: &str = ".incomplete";
/// A fully synced transcript whose creator irrevocably requested
/// publication. Unlike an `.incomplete` writer remnant, a janitor must finish
/// publishing this inode rather than discard it.
pub const CHAT_STAGE_READY_FILE_SUFFIX: &str = ".ready";
pub const CHAT_STAGE_JANITOR_LOCK_NAME: &str = ".janitor.lock";
/// Bounds startup janitor work incrementally; because the staging dir holds no ordinary chats,
/// retiring one batch exposes the next on later opens without scanning thousands of chats.
pub const MAX_CHAT_STAGE_JANITOR_SCANS_PER_OPEN: usize = 64;
pub const MAX_CHAT_STAGE_JANITOR_REMOVALS_PER_OPEN: usize = 32;
pub const MAX_CHAT_STAGE_JANITOR_TIME: Duration = Duration::from_millis(5);
pub const MAX_CHAT_STAGE_JANITOR_BACKGROUND_PASSES: usize = 256;
/// Per-holder deferral wait bound in real time (never frozen behaviour time, which would hang tests
/// waiting on live holders).
pub const CHAT_STAGE_DEFERRAL_PATIENCE: Duration = Duration::from_millis(512);
/// How many stepped-over stages a traversal remembers to wait for. Waiting
/// for any one of them is progress; the rest are found again.
const MAX_REMEMBERED_DEFERRED_STAGES: usize = 64;
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ChatStageCleanup {
    pub scanned: usize,
    pub removed: usize,
    /// The bounded pass may have left more directory entries for a later
    /// store open. This is advisory only; cleanup is never a precondition for
    /// opening the durable chat store.
    pub more_possible: bool,
    /// An abandoned writer could not retire its placement reservation. The
    /// whole traversal owes another sweep, even when this pass ends early.
    pub deferred_retirement: bool,
    /// Committed `.ready` entries locked by another open file description; callers awaiting a
    /// durable operation receipt must retry rather than treat the publication as absent.
    pub deferred_publications: usize,
    /// Valid committed stages whose final link could not be published by I/O.
    /// This is not a lock deferral and must never be waited out as one.
    pub publication_debt: usize,
    /// Another pass held the janitor lock, so nothing was scanned; callers needing an answer wait
    /// via `ChatStore::await_chat_stage_janitor` instead of burning retries in microseconds.
    pub janitor_busy: bool,
}

#[derive(Debug, Default)]
pub struct ChatStageJanitorState {
    /// This store instance has fenced the stage-directory name in its parent.
    /// Observations run frequently; repeating that fsync on every poll would
    /// turn crash recovery into permanent background write pressure.
    directory_fenced: bool,
    /// Cursor kept across bounded passes so a prefix of live locked stages cannot starve later
    /// entries.
    entries: Option<fs::ReadDir>,
    /// Deferrals accumulated by earlier bounded passes of the active traversal; without carrying
    /// them, the final pass would falsely report a clean sweep and drop pending publication
    /// receipts.
    carried_deferred_publications: usize,
    carried_publication_debt: usize,
    carried_retirement: bool,
    #[cfg(any(test, feature = "test-support"))]
    ready_link_error: Option<i32>,
    #[cfg(any(test, feature = "test-support"))]
    yield_after_deferral: bool,
    /// The committed stages behind that debt, so a caller can wait for their
    /// creators to let go instead of looking again on a timer.
    deferred_stages: Vec<PathBuf>,
}

/// Notified whenever a caller begins waiting for a janitor pass another
/// description holds, so a test can let go at exactly that moment.
#[cfg(any(test, feature = "test-support"))]
pub static CHAT_STAGE_JANITOR_AWAITED: seeddesk_wait::Signal = seeddesk_wait::Signal::new();

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChatStageKind {
    Writing,
    Ready,
}

pub fn staged_chat_entry(name: &OsStr) -> Option<(&str, ChatStageKind)> {
    let name = name.to_str()?;
    let body = name.strip_prefix(CHAT_STAGE_FILE_PREFIX)?;
    let (body, kind) = if let Some(body) = body.strip_suffix(CHAT_STAGE_FILE_SUFFIX) {
        (body, ChatStageKind::Writing)
    } else {
        let body = body.strip_suffix(CHAT_STAGE_READY_FILE_SUFFIX)?;
        (body, ChatStageKind::Ready)
    };
    let (identity, nonce) = body.split_once('-')?;
    let lowercase_hex = |value: &str| {
        value.len() == 32
            && value
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    };
    (lowercase_hex(identity) && lowercase_hex(nonce)).then_some((identity, kind))
}

pub fn staged_chat_identity(name: &OsStr) -> Option<&str> {
    staged_chat_entry(name).map(|(identity, _)| identity)
}
impl ChatStore {
    /// Drive a fixture's known abandoned stage to removal. Publication
    /// recovery alone deliberately permits live incomplete writers to remain.
    #[cfg(test)]
    pub fn finish_chat_stage_removal(
        &self,
        stage: &Path,
        deadline: std::time::Instant,
    ) -> Result<usize> {
        let mut removed = 0;
        let bound = || seeddesk_test_seal::hang_guard::remaining(deadline);
        loop {
            let pass = self.cleanup_abandoned_chat_stages()?;
            removed += pass.removed;
            if !stage.try_exists()? {
                return Ok(removed);
            }
            ensure!(
                bound().is_some(),
                "the janitor did not remove its abandoned stage"
            );
            for path in [
                self.stage_directory()?.join(CHAT_STAGE_JANITOR_LOCK_NAME),
                stage.to_path_buf(),
                self.directory
                    .join(super::super::placement::CHAT_WORKTREE_PLACEMENT_LOCK_NAME),
            ] {
                ensure!(
                    seeddesk_wait::lock_free(&path, &bound)?,
                    "stage cleanup lock remained held"
                );
            }
        }
    }

    pub fn stage_directory(&self) -> Result<PathBuf> {
        let directory = create_or_verify_real_subdirectory(
            &self.directory,
            Path::new(CHAT_STAGE_DIRECTORY_NAME),
            "Mutator transcript staging store",
        )?;
        require_owned_real_directory(&directory, "Mutator transcript staging store")?;
        restrict_directory_mode(&directory, 0o700, "Mutator transcript staging store")?;
        Ok(directory)
    }

    /// Waits up to `CHAT_STAGE_DEFERRAL_PATIENCE` per deferred `.ready` stage for its creator to
    /// release its lock before re-scanning; returns whether all were released.
    pub fn await_deferred_chat_stages(&self) -> Result<bool> {
        let deferred = std::mem::take(
            &mut self
                .stage_janitor
                .lock()
                .map_err(|_| anyhow::anyhow!("transcript-stage janitor cursor is poisoned"))?
                .deferred_stages,
        );
        for stage in deferred {
            if !seeddesk_wait::lock_free(
                &stage,
                &seeddesk_wait::Once::after(CHAT_STAGE_DEFERRAL_PATIENCE),
            )
            .with_context(|| format!("wait for transcript stage {}", stage.display()))?
            {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Waits up to `CHAT_STAGE_DEFERRAL_PATIENCE` for another open file description's janitor pass
    /// to finish after `janitor_busy`; returns whether it was released.
    pub fn await_chat_stage_janitor(&self) -> Result<bool> {
        let lock = self
            .directory
            .join(CHAT_STAGE_DIRECTORY_NAME)
            .join(CHAT_STAGE_JANITOR_LOCK_NAME);
        #[cfg(any(test, feature = "test-support"))]
        CHAT_STAGE_JANITOR_AWAITED.notify();
        seeddesk_wait::lock_free(
            &lock,
            &seeddesk_wait::Once::after(CHAT_STAGE_DEFERRAL_PATIENCE),
        )
        .with_context(|| format!("wait for transcript-stage janitor {}", lock.display()))
    }

    /// Drives a stage traversal to completion within `MAX_CHAT_STAGE_JANITOR_BACKGROUND_PASSES`;
    /// waits on busy janitor passes rather than spinning on microsecond refusals while a holder is
    /// descheduled.
    pub fn finish_chat_stage_traversal(&self, mut deferred: bool) -> Result<bool> {
        for _ in 0..MAX_CHAT_STAGE_JANITOR_BACKGROUND_PASSES {
            // A stage stepped over is looked at again once its creator lets
            // go of it; an unfinished traversal simply goes on.
            if deferred && !self.await_deferred_chat_stages().unwrap_or(false) {
                return Ok(false);
            }
            let cleanup = self.cleanup_abandoned_chat_stages()?;
            if cleanup.janitor_busy {
                self.await_chat_stage_janitor()?;
                deferred = false;
                continue;
            }
            if !cleanup.more_possible {
                if cleanup.publication_debt > 0 {
                    return Ok(false);
                }
                if cleanup.deferred_publications == 0 {
                    return Ok(true);
                }
            }
            deferred = cleanup.deferred_publications > 0;
        }
        Ok(false)
    }

    pub fn open_stage_janitor_lock(&self, directory: &Path) -> Result<File> {
        let path = directory.join(CHAT_STAGE_JANITOR_LOCK_NAME);
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(&path)
            .with_context(|| format!("open transcript-stage janitor lock {}", path.display()))?;
        let metadata = file
            .metadata()
            .with_context(|| format!("inspect transcript-stage janitor lock {}", path.display()))?;
        ensure!(
            metadata.is_file() && metadata.uid() == unsafe { libc::geteuid() },
            "transcript-stage janitor lock {} must be a regular file owned by this user",
            path.display()
        );
        Ok(file)
    }

    /// Removes only v2 stages whose creating open file description released its exclusive lock;
    /// deliberately leaks on ambiguity (foreign/special inodes, unexpected link counts) rather than
    /// risk losing a recoverable transcript.
    pub fn cleanup_abandoned_chat_stages(&self) -> Result<ChatStageCleanup> {
        #[cfg(any(test, feature = "test-support"))]
        let ready_link_error = self.stage_janitor.lock().unwrap().ready_link_error;
        self.cleanup_abandoned_chat_stages_with_link(|file, destination| {
            #[cfg(any(test, feature = "test-support"))]
            if let Some(errno) = ready_link_error {
                return Err(io::Error::from_raw_os_error(errno).into());
            }
            hard_link_open_file(file, destination, "recovered chat-history identity")
        })
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn inject_ready_link_error(&self, errno: Option<i32>) {
        self.stage_janitor.lock().unwrap().ready_link_error = errno;
    }

    /// Force the bounded-pass boundary after a deferral without racing wall time.
    #[cfg(any(test, feature = "test-support"))]
    pub fn inject_deferred_stage_yield(&self) {
        self.stage_janitor.lock().unwrap().yield_after_deferral = true;
    }

    pub(super) fn cleanup_abandoned_chat_stages_with_link(
        &self,
        mut link: impl FnMut(&File, &Path) -> Result<()>,
    ) -> Result<ChatStageCleanup> {
        let directory = {
            let mut state = self
                .stage_janitor
                .lock()
                .map_err(|_| anyhow::anyhow!("transcript-stage janitor cursor is poisoned"))?;
            let directory = self.directory.join(CHAT_STAGE_DIRECTORY_NAME);
            if state.directory_fenced {
                require_owned_real_directory(&directory, "Mutator transcript staging store")?;
                directory
            } else {
                let directory = self.stage_directory()?;
                state.directory_fenced = true;
                directory
            }
        };
        let janitor_lock_path = directory.join(CHAT_STAGE_JANITOR_LOCK_NAME);
        let janitor_lock = self.open_stage_janitor_lock(&directory)?;
        let purpose = CrossProcessLockPurpose::TranscriptStageJanitor;
        let _janitor_lock =
            match HeldFlock::acquire(janitor_lock, LockMode::Exclusive, true, purpose)
                .context("claim transcript-stage janitor pass")?
            {
                Ok(lock) => {
                    clear_lock_provenance_at(&janitor_lock_path)
                        .context("clear retired transcript-stage creation holders")?;
                    publish_lock_context(
                        lock.file(),
                        purpose,
                        LockMode::Exclusive,
                        LockProvenance::ExclusiveAcquisition,
                    )
                    .context("publish transcript-stage janitor acquisition")?;
                    lock
                }
                Err(_) => {
                    return Ok(ChatStageCleanup {
                        more_possible: true,
                        janitor_busy: true,
                        ..ChatStageCleanup::default()
                    })
                }
            };
        // A pass's time slice is the janitor's own budget: behaviour time.
        let started = seeddesk_core::clock::behaviour();
        let mut cleanup = ChatStageCleanup::default();
        let mut state = self
            .stage_janitor
            .lock()
            .map_err(|_| anyhow::anyhow!("transcript-stage janitor cursor is poisoned"))?;
        let mut entries = match state.entries.take() {
            Some(entries) => entries,
            None => {
                // A fresh traversal answers for every entry itself and so
                // begins owing nothing from the one before it.
                state.carried_deferred_publications = 0;
                state.carried_publication_debt = 0;
                state.carried_retirement = false;
                state.deferred_stages.clear();
                fs::read_dir(&directory).with_context(|| {
                    format!(
                        "list Mutator transcript staging store {}",
                        directory.display()
                    )
                })?
            }
        };
        loop {
            #[cfg(any(test, feature = "test-support"))]
            let deferred_yield = state.yield_after_deferral
                && (cleanup.deferred_publications > 0 || cleanup.deferred_retirement);
            #[cfg(not(any(test, feature = "test-support")))]
            let deferred_yield = false;
            if deferred_yield
                || cleanup.scanned >= MAX_CHAT_STAGE_JANITOR_SCANS_PER_OPEN
                || cleanup.removed >= MAX_CHAT_STAGE_JANITOR_REMOVALS_PER_OPEN
                || seeddesk_core::clock::behaviour_since(started) >= MAX_CHAT_STAGE_JANITOR_TIME
            {
                cleanup.more_possible = true;
                // This traversal is unfinished, so anything it stepped over is
                // still unanswered. Hand the debt to whichever pass ends it.
                state.carried_deferred_publications = state
                    .carried_deferred_publications
                    .saturating_add(cleanup.deferred_publications);
                state.carried_publication_debt = state
                    .carried_publication_debt
                    .saturating_add(cleanup.publication_debt);
                state.entries = Some(entries);
                break;
            }
            let Some(entry) = entries.next() else {
                // Traversal complete: drop the snapshot so newly abandoned stages become
                // discoverable next time, and fold all `carried_*` deferrals/debt into this final
                // result so callers don't mistake it for a clean sweep.
                cleanup.deferred_publications = cleanup
                    .deferred_publications
                    .saturating_add(state.carried_deferred_publications);
                cleanup.publication_debt = cleanup
                    .publication_debt
                    .saturating_add(state.carried_publication_debt);
                state.carried_deferred_publications = 0;
                cleanup.more_possible |= std::mem::take(&mut state.carried_retirement);
                state.entries = None;
                break;
            };
            cleanup.scanned = cleanup.scanned.saturating_add(1);
            let Ok(entry) = entry else {
                // One unreadable directory slot must not suppress cleanup of
                // every valid stage reached on later bounded passes.
                continue;
            };
            let name = entry.file_name();
            let Some((identity, stage_kind)) = staged_chat_entry(&name) else {
                // Unknown names have no retained-lock contract and are
                // intentionally untouchable.
                continue;
            };
            let path = directory.join(&name);
            let mut file = match OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
                .open(&path)
            {
                Ok(file) => file,
                Err(_) => continue,
            };
            let opened = match file.metadata() {
                Ok(metadata)
                    if metadata.is_file() && metadata.uid() == unsafe { libc::geteuid() } =>
                {
                    metadata
                }
                _ => continue,
            };
            // Probe through a second descriptor of this open file
            // description, keeping `file` itself for the reads below.
            let stage_claim = file.try_clone().and_then(|description| {
                HeldFlock::acquire(
                    description,
                    LockMode::Exclusive,
                    true,
                    CrossProcessLockPurpose::TranscriptStageProbe,
                )
            });
            let Ok(Ok(_stage_claim)) = stage_claim else {
                // Treat any lock-probe failure (not just `WouldBlock`) as insufficient authority to
                // delete. Record deferrals only for `.ready` stages; live `.incomplete` writers
                // made no publication promise and do not block recovery.
                if stage_kind == ChatStageKind::Ready {
                    cleanup.deferred_publications = cleanup.deferred_publications.saturating_add(1);
                    if state.deferred_stages.len() < MAX_REMEMBERED_DEFERRED_STAGES {
                        state.deferred_stages.push(path.clone());
                    }
                }
                continue;
            };
            let named = match fs::symlink_metadata(&path) {
                Ok(metadata)
                    if metadata.is_file()
                        && !metadata.file_type().is_symlink()
                        && metadata.uid() == unsafe { libc::geteuid() }
                        && metadata.dev() == opened.dev()
                        && metadata.ino() == opened.ino() =>
                {
                    metadata
                }
                _ => continue,
            };
            if stage_kind == ChatStageKind::Ready
                && validate_complete_chat_log_file(&mut file, &path, identity, opened.len())
                    .is_err()
            {
                // Preserve name-shaped foreign or corrupt files for inspection rather than deleting
                // or linking them into a discoverable broken chat.
                continue;
            }

            let destination = self.log_path(identity);
            let final_matches = || {
                fs::symlink_metadata(&destination)
                    .ok()
                    .is_some_and(|metadata| {
                        metadata.is_file()
                            && !metadata.file_type().is_symlink()
                            && metadata.uid() == unsafe { libc::geteuid() }
                            && metadata.dev() == opened.dev()
                            && metadata.ino() == opened.ino()
                    })
            };
            let (removable, expected_links) = match (stage_kind, named.nlink()) {
                // A dead writer never crossed the durable publication-intent
                // boundary, so its sole hidden name is safe to discard.
                (ChatStageKind::Writing, 1) => (true, 1),
                // A `.ready` stage is a durable post-crash publication request, not garbage;
                // hard-link without replacing any existing chat and leave ambiguity untouched.
                (ChatStageKind::Ready, 1) => {
                    let _references =
                        seeddesk_core::lock_diagnostics::diagnostic_reference_publication(
                            self.directory
                                .parent()
                                .context("chat store has no shared directory")?,
                        )?;
                    let linked = match link(&file, &destination) {
                        Ok(()) => true,
                        Err(error)
                            if error.downcast_ref::<io::Error>().is_some_and(|error| {
                                error.kind() == io::ErrorKind::AlreadyExists
                            }) =>
                        {
                            final_matches()
                        }
                        Err(error) => {
                            cleanup.publication_debt = cleanup.publication_debt.saturating_add(1);
                            let _ = crate::diagnostic_line(format!("mutator_chat_publication_deferred chat={identity} reason={error:#}\n"));
                            false
                        }
                    };
                    (
                        linked
                            && final_matches()
                            && sync_directory(
                                &self.directory,
                                "recovered published chat-history identity",
                            )
                            .is_ok(),
                        2,
                    )
                }
                (ChatStageKind::Ready, 2) if final_matches() => (
                    sync_directory(&self.directory, "published chat-history identity").is_ok(),
                    2,
                ),
                // Extra aliases or a conflicting destination mean an actor
                // outside this protocol touched the inode. Preserve it.
                _ => (false, named.nlink()),
            };
            if !removable {
                continue;
            }
            // Recheck both the name and link count immediately before unlink.
            // The store and staging directories are private to this uid; the
            // inode lock is the inter-Mutator serialization contract.
            let current = match fs::symlink_metadata(&path) {
                Ok(metadata)
                    if metadata.is_file()
                        && !metadata.file_type().is_symlink()
                        && metadata.uid() == unsafe { libc::geteuid() }
                        && metadata.dev() == opened.dev()
                        && metadata.ino() == opened.ino()
                        && metadata.nlink() == expected_links =>
                {
                    metadata
                }
                _ => continue,
            };
            if current.nlink() == 2 {
                let final_link_still_matches =
                    fs::symlink_metadata(&destination)
                        .ok()
                        .is_some_and(|metadata| {
                            metadata.is_file()
                                && !metadata.file_type().is_symlink()
                                && metadata.uid() == unsafe { libc::geteuid() }
                                && metadata.dev() == opened.dev()
                                && metadata.ino() == opened.ino()
                        });
                if !final_link_still_matches {
                    continue;
                }
            }
            if stage_kind == ChatStageKind::Ready {
                // Remove from pending_chat_publications under its mutex before unlinking .ready so
                // a concurrent barrier never opens an unlinked path.
                let mut pending = self
                    .pending_chat_publications
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if pending.get(identity) == Some(&path) {
                    pending.remove(identity);
                }
            }
            let _placement = if stage_kind == ChatStageKind::Writing {
                let Some(claim) = self.try_lock_worktree_placement()? else {
                    cleanup.more_possible = true;
                    cleanup.deferred_retirement = true;
                    state.carried_retirement = true;
                    continue;
                };
                Some(claim)
            } else {
                None
            };
            if fs::remove_file(&path).is_ok() {
                if stage_kind == ChatStageKind::Writing {
                    if let Some(common) = self.shared_state_directory.parent() {
                        seeddesk_workflow::worktree_storage::placement::cancel_stage(
                            common,
                            identity,
                            path.file_name().and_then(|n| n.to_str()).unwrap_or(""),
                        )?;
                    }
                }
                cleanup.removed = cleanup.removed.saturating_add(1);
            }
        }
        if cleanup.removed > 0 {
            sync_directory(&directory, "Mutator transcript staging store")?;
        }
        Ok(cleanup)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests_prelude::*;

    #[test]
    fn the_background_traversal_waits_out_another_janitor_pass_instead_of_giving_up() {
        use std::os::fd::AsFd;
        let (_temporary, store) = test_chat_store();
        let directory = store.stage_directory().unwrap();
        // Another window's pass, holding the janitor for as long as this test
        // says: every pass the traversal makes meanwhile finds it busy.
        // The fixture waits for any injected holder before becoming that pass.
        let other_pass = HeldFlock::acquire(
            store.open_stage_janitor_lock(&directory).unwrap(),
            LockMode::Exclusive,
            false,
            CrossProcessLockPurpose::TranscriptStageJanitor,
        )
        .unwrap()
        .expect("a blocking fixture acquisition waits for the janitor");

        // The other pass ends only once the traversal is waiting for it.
        // Looking again at once instead spends every pass on refusals, and
        // the traversal ends unfinished before that.
        let awaited = CHAT_STAGE_JANITOR_AWAITED.subscribe().unwrap();
        let traversal = {
            let store = store.clone();
            seeddesk_wait::spawn(thread::Builder::new(), move || {
                store.finish_chat_stage_traversal(false)
            })
            .unwrap()
        };
        let deadline = test_deadline(Duration::from_secs(10));
        let first = seeddesk_wait::first_ready(
            &[
                (awaited.as_fd(), seeddesk_wait::Interest::Readable),
                (traversal.as_fd(), seeddesk_wait::Interest::Readable),
            ],
            &|| seeddesk_test_seal::hang_guard::remaining(deadline),
        )
        .unwrap();
        if first != Some(0) {
            let outcome = traversal.is_finished().then(|| traversal.join().unwrap());
            panic!("the traversal never waited for the janitor another pass held: {outcome:?}");
        }
        drop(other_pass);
        assert!(
            traversal.join().unwrap().unwrap(),
            "the traversal reaches its end once the other pass lets go"
        );
    }

    #[test]
    fn janitor_never_publishes_a_malformed_ready_name() {
        let (_temporary, store) = test_chat_store();
        let identity = "17171717171717171717171717171717";
        let ready = store.stage_directory().unwrap().join(format!(
            "{CHAT_STAGE_FILE_PREFIX}{identity}-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa{CHAT_STAGE_READY_FILE_SUFFIX}"
        ));
        seeddesk_atomic_file::write(&ready, b"not a complete transcript\n").unwrap();
        assert_eq!(store.cleanup_abandoned_chat_stages().unwrap().removed, 0);
        assert!(ready.exists());
        assert!(!store.log_path(identity).exists());
    }

    #[test]
    fn stage_janitor_cannot_enter_the_create_to_inode_lock_window() {
        let (_temporary, store) = test_chat_store();
        let staging = store.stage_directory().unwrap();
        // A creator inside its window takes the creation lock rather than
        // offering for it, so a janitor pass's injected holder is waited out.
        let creation_lock = HeldFlock::acquire(
            store.open_stage_janitor_lock(&staging).unwrap(),
            LockMode::Shared,
            false,
            CrossProcessLockPurpose::TranscriptStageCreation,
        )
        .unwrap()
        .expect("a blocking acquisition waits for the staging store");
        let stage = staging.join(format!(
            "{CHAT_STAGE_FILE_PREFIX}29292929292929292929292929292929-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa{CHAT_STAGE_FILE_SUFFIX}"
        ));
        // This is the exact protocol instant after create_new and before the
        // new recorder obtains its own inode lock.
        seeddesk_atomic_file::write(&stage, b"not locked yet").unwrap();
        let blocked = store.cleanup_abandoned_chat_stages().unwrap();
        assert_eq!(blocked.scanned, 0);
        assert_eq!(blocked.removed, 0);
        assert!(blocked.more_possible);
        assert!(stage.exists());

        drop(creation_lock);
        // A pass is bounded by wall time as well as by entry counts, so a
        // loaded host can end one before it has reached the stage. Only the
        // complete traversal owes an answer.
        let removal_deadline = test_deadline(Duration::from_secs(3));
        let removed = store
            .finish_chat_stage_removal(&stage, removal_deadline)
            .unwrap();
        assert_eq!(removed, 1);
        assert!(!stage.exists());
    }

    #[test]
    fn stage_janitor_ignores_malformed_and_hostile_entries() {
        let (_temporary, store) = test_chat_store();
        let staging = store.stage_directory().unwrap();
        let identity = "25252525252525252525252525252525";
        let nonce = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let exact = |suffix: &str| {
            staging.join(format!(
                "{CHAT_STAGE_FILE_PREFIX}{identity}-{nonce}{CHAT_STAGE_FILE_SUFFIX}{suffix}"
            ))
        };

        seeddesk_atomic_file::write(exact("-malformed"), b"not a recognized stage").unwrap();

        let target = staging.join("symlink-target");
        seeddesk_atomic_file::write(&target, b"target").unwrap();
        let symlink = exact("");
        std::os::unix::fs::symlink(&target, &symlink).unwrap();

        let fifo_identity = "26262626262626262626262626262626";
        let fifo = staging.join(format!(
            "{CHAT_STAGE_FILE_PREFIX}{fifo_identity}-{nonce}{CHAT_STAGE_FILE_SUFFIX}"
        ));
        let fifo_name = CString::new(fifo.as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo_name.as_ptr(), 0o600) }, 0);

        let directory_identity = "27272727272727272727272727272727";
        let hostile_directory = staging.join(format!(
            "{CHAT_STAGE_FILE_PREFIX}{directory_identity}-{nonce}{CHAT_STAGE_FILE_SUFFIX}"
        ));
        fs::create_dir(&hostile_directory).unwrap();

        let linked_identity = "28282828282828282828282828282828";
        let unexpected_links = staging.join(format!(
            "{CHAT_STAGE_FILE_PREFIX}{linked_identity}-{nonce}{CHAT_STAGE_FILE_SUFFIX}"
        ));
        seeddesk_atomic_file::write(&unexpected_links, b"preserve ambiguous inode").unwrap();
        fs::hard_link(&unexpected_links, staging.join("foreign-alias")).unwrap();

        let cleanup = store.cleanup_abandoned_chat_stages().unwrap();
        assert_eq!(cleanup.removed, 0);
        for path in [&symlink, &fifo, &hostile_directory, &unexpected_links] {
            assert!(
                path.exists(),
                "janitor touched hostile entry {}",
                path.display()
            );
        }
        assert!(staged_chat_identity(OsStr::new(
            ".stage-v2-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.incomplete"
        ))
        .is_none());
        assert!(staged_chat_identity(OsStr::new(
            ".stage-v2-25252525252525252525252525252525-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.incomplete"
        ))
        .is_none());
    }
}
