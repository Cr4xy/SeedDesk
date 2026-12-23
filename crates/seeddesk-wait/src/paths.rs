//! Non-recursive watches which follow missing paths and atomic replacement.
use crate::Changes;
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    os::fd::{AsFd, BorrowedFd},
    path::{Path, PathBuf},
};

pub struct Paths {
    changes: Changes,
    paths: Vec<PathBuf>,
    watched: BTreeMap<PathBuf, i32>,
    full_keys: BTreeSet<i32>,
    directories: BTreeSet<PathBuf>,
}

fn watch_path(changes: &Changes, path: &Path, full: bool) -> io::Result<i32> {
    if full {
        changes.watch_key(path)
    } else {
        changes.watch_entries_key(path)
    }
}

impl Paths {
    /// Subscribe before reading initial state. A bounded set of ancestor
    /// directories follows creation, removal and replacement of any target;
    /// nothing below a directory is watched recursively.
    pub fn new(paths: impl IntoIterator<Item = PathBuf>) -> io::Result<Self> {
        let paths = paths
            .into_iter()
            .map(std::path::absolute)
            .collect::<io::Result<BTreeSet<_>>>()?;
        if paths.len() > 256 {
            return Err(io::Error::other("too many watched paths"));
        }
        let mut this = Self {
            changes: Changes::new()?,
            paths: paths.into_iter().collect(),
            watched: BTreeMap::new(),
            full_keys: BTreeSet::new(),
            directories: BTreeSet::new(),
        };
        this.refresh()?;
        Ok(this)
    }

    pub fn replace(&mut self, paths: impl IntoIterator<Item = PathBuf>) -> io::Result<bool> {
        self.replace_with(paths, watch_path)
    }

    fn replace_with(
        &mut self,
        paths: impl IntoIterator<Item = PathBuf>,
        mut watch: impl FnMut(&Changes, &Path, bool) -> io::Result<i32>,
    ) -> io::Result<bool> {
        let paths = paths
            .into_iter()
            .map(std::path::absolute)
            .collect::<io::Result<BTreeSet<_>>>()?;
        if paths.len() > 256 {
            return Err(io::Error::other("too many watched paths"));
        }
        let paths = paths.into_iter().collect::<Vec<_>>();
        if self.paths == paths {
            return Ok(false);
        }
        let previous = std::mem::replace(&mut self.paths, paths);
        if let Err(error) = self.refresh_with(&mut watch) {
            self.paths = previous;
            return Err(error);
        }
        Ok(true)
    }

    fn refresh(&mut self) -> io::Result<()> {
        self.refresh_with(&mut watch_path)
    }

    fn refresh_with(
        &mut self,
        watch: &mut impl FnMut(&Changes, &Path, bool) -> io::Result<i32>,
    ) -> io::Result<()> {
        use std::os::unix::fs::MetadataExt;
        let mut wanted = BTreeSet::new();
        let mut full_wanted = BTreeSet::new();
        let mut directories = BTreeSet::new();
        for path in &self.paths {
            wanted.insert(path.clone());
            full_wanted.insert(path.clone());
            let mut ancestor = path.parent();
            if let Some(parent) = ancestor {
                full_wanted.insert(parent.to_owned());
            }
            let mut depth = 0;
            while let Some(directory) = ancestor {
                if depth >= 256 {
                    return Err(io::Error::other("watched path is too deep"));
                }
                depth += 1;
                wanted.insert(directory.to_owned());
                ancestor = directory.parent();
            }
        }
        if wanted.len() > 4096 {
            return Err(io::Error::other("too many watched ancestors"));
        }
        // Re-adding an existing path returns its current key. Replacing a
        // directory gives a new key, without replacing the registered fd.
        // Strict ancestors (neither a target nor a target's immediate parent)
        // only need directory-entry events: writes to unrelated files in an
        // ancestor such as /tmp or a home directory must not wake the watcher.
        let mut watched = BTreeMap::new();
        let mut full_keys = BTreeSet::new();
        let mut full_inodes = BTreeSet::new();
        let previous = self.watched.values().copied().collect::<BTreeSet<_>>();
        for path in &wanted {
            // Subscribe sorted ancestors before checking descendants so creations race-free either
            // appear now or notify the parent.
            let Some(metadata) = std::fs::metadata(path).ok().filter(|meta| meta.is_dir()) else {
                continue;
            };
            let inode = (metadata.dev(), metadata.ino());
            let want_full = full_wanted.contains(path) || full_inodes.contains(&inode);
            match watch(&self.changes, path, want_full) {
                Ok(key) => {
                    let key = if !want_full && full_keys.contains(&key) {
                        // A symlink swapped onto an inode already watched with
                        // full flags between metadata and add_watch; restore
                        // the full mask immediately.
                        match watch(&self.changes, path, true) {
                            Ok(upgraded) => {
                                full_keys.insert(upgraded);
                                full_inodes.insert(inode);
                                upgraded
                            }
                            Err(error)
                                if matches!(
                                    error.kind(),
                                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                                ) =>
                            {
                                continue;
                            }
                            Err(error) => {
                                self.rollback_partial_refresh(
                                    &watched, &previous, &full_keys, watch,
                                );
                                return Err(error);
                            }
                        }
                    } else {
                        if want_full {
                            full_keys.insert(key);
                            full_inodes.insert(inode);
                        }
                        key
                    };
                    watched.insert(path.clone(), key);
                    if self.paths.binary_search(path).is_ok() {
                        directories.insert(path.clone());
                    }
                }
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                    ) =>
                {
                    // A directory may disappear or become a file after
                    // metadata. Ancestors sort before descendants, so the
                    // nearest surviving parent is already subscribed. Its
                    // queued change causes rearm before the next state read.
                }
                Err(error) => {
                    self.rollback_partial_refresh(&watched, &previous, &full_keys, watch);
                    return Err(error);
                }
            }
        }
        let retained = watched.values().copied().collect::<BTreeSet<_>>();
        for key in self
            .watched
            .values()
            .copied()
            .collect::<BTreeSet<_>>()
            .difference(&retained)
        {
            let _ = self.changes.unwatch(*key);
        }
        self.watched = watched;
        self.full_keys = full_keys;
        self.directories = directories;
        Ok(())
    }

    fn rollback_partial_refresh(
        &self,
        watched: &BTreeMap<PathBuf, i32>,
        previous: &BTreeSet<i32>,
        new_full_keys: &BTreeSet<i32>,
        watch: &mut impl FnMut(&Changes, &Path, bool) -> io::Result<i32>,
    ) {
        // Keep the previous subscription authoritative until all new watches
        // exist. Retire partial acquisitions and restore any previous watch
        // whose mask changed before the failure.
        let acquired = watched.values().copied().collect::<BTreeSet<_>>();
        for key in acquired.difference(previous) {
            let _ = self.changes.unwatch(*key);
        }
        let mut restored = BTreeSet::new();
        for (path, key) in &self.watched {
            if acquired.contains(key)
                && self.full_keys.contains(key) != new_full_keys.contains(key)
                && restored.insert(*key)
            {
                let _ = watch(&self.changes, path, self.full_keys.contains(key));
            }
        }
    }

    /// Whether a target may have changed. Overflow is an invalidation of all
    /// targets. Reestablish subscriptions before the caller resynchronizes.
    pub fn take(&mut self) -> io::Result<bool> {
        self.take_before_refresh(|| {})
    }

    /// Like [`Self::take`], calls `before_refresh` once before a relevant batch reestablishes
    /// subscriptions so callers can publish pending-refresh before blocking operations; irrelevant
    /// events skip it.
    pub fn take_before_refresh(&mut self, before_refresh: impl FnOnce()) -> io::Result<bool> {
        self.apply(self.changes.take()?, before_refresh)
    }

    fn apply(
        &mut self,
        events: Vec<crate::Change>,
        before_refresh: impl FnOnce(),
    ) -> io::Result<bool> {
        let mut changed = false;
        for event in events {
            if event.invalidated {
                // IN_IGNORED from our own retired/rolled-back watch is not a
                // new invalidation. Kernel overflow has no watch key.
                changed |= event.key < 0 || self.watched.values().any(|key| *key == event.key);
                continue;
            }
            // Aliases of the same directory share one kernel watch key.
            // Classify every spelling so an alias cannot hide another target.
            for (directory, _) in self.watched.iter().filter(|(_, key)| **key == event.key) {
                let candidate = event
                    .name
                    .as_ref()
                    .map_or_else(|| directory.clone(), |name| directory.join(name));
                changed |= self.paths.iter().any(|target| {
                    target == &candidate
                        || target.starts_with(&candidate)
                        || (self.directories.contains(target) && candidate.starts_with(target))
                });
            }
        }
        if changed {
            before_refresh();
            self.refresh()?;
        }
        Ok(changed)
    }
}
impl AsFd for Paths {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.changes.as_fd()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn creation_before_the_ancestor_subscription_cannot_leave_descendants_unwatched() {
        let temporary = tempfile::tempdir().unwrap();
        let directory = temporary.path().join("new/observed");
        let record = directory.join("record");
        let mut changes = Paths::new([]).unwrap();
        let mut created = false;
        changes
            .replace_with([record.clone()], |changes, path, full| {
                if path == temporary.path() {
                    // No watch on this ancestor exists yet. The initial
                    // observation must discover and subscribe these children.
                    fs::create_dir_all(&directory)?;
                    seeddesk_atomic_file::write(&record, "initial")?;
                    created = true;
                }
                watch_path(changes, path, full)
            })
            .unwrap();
        assert!(created);
        assert!(changes.watched.contains_key(&directory));
        assert_eq!(fs::read_to_string(&record).unwrap(), "initial");
        assert!(!changes.take().unwrap(), "creation preceded subscription");
        seeddesk_atomic_file::write(&record, "next change").unwrap();
        assert!(
            changes.take().unwrap(),
            "the next update must wake its owner"
        );
        assert!(!changes.take().unwrap());
    }

    #[test]
    fn a_directory_removed_during_subscription_recovers_from_its_watched_ancestor() {
        for replaced_by_file in [false, true] {
            let temporary = tempfile::tempdir().unwrap();
            let parent = temporary.path().join("parent");
            let directory = parent.join("observed");
            let record = directory.join("record");
            fs::create_dir_all(&directory).unwrap();
            let mut changes = Paths::new([temporary.path().join("other")]).unwrap();
            let mut removed = false;
            changes
                .replace_with([record.clone()], |changes, path, full| {
                    if path == directory {
                        fs::remove_dir_all(&parent)?;
                        if replaced_by_file {
                            seeddesk_atomic_file::write(&parent, "no longer a directory")?;
                        }
                        removed = true;
                    }
                    watch_path(changes, path, full)
                })
                .unwrap();
            assert!(removed, "force the race after directory discovery");
            assert!(!changes.watched.contains_key(&directory));
            assert!(changes.take().unwrap(), "the ancestor retains the change");
            assert!(!changes.watched.contains_key(&parent));
            if replaced_by_file {
                fs::remove_file(&parent).unwrap();
            }
            fs::create_dir_all(&directory).unwrap();
            seeddesk_atomic_file::write(&record, "recreated").unwrap();
            assert!(changes.take().unwrap());
            assert!(changes.watched.contains_key(&directory));
            assert_eq!(fs::read_to_string(&record).unwrap(), "recreated");
            seeddesk_atomic_file::write(&record, "next change").unwrap();
            assert!(changes.take().unwrap());
            assert!(!changes.take().unwrap());
        }
    }

    #[test]
    fn partial_subscription_failure_keeps_the_old_watch_and_allows_the_same_retry() {
        let temporary = tempfile::tempdir().unwrap();
        let old = temporary.path().join("old/record");
        let extra = temporary.path().join("a-extra/record");
        let failed = temporary.path().join("z-failed/record");
        for target in [&old, &extra, &failed] {
            fs::create_dir_all(target.parent().unwrap()).unwrap();
            seeddesk_atomic_file::write(target, "initial").unwrap();
        }
        let mut changes = Paths::new([old.clone()]).unwrap();
        let previous_paths = changes.paths.clone();
        let previous_watches = changes.watched.clone();
        let mut partial_key = None;
        let wanted = [old.clone(), extra.clone(), failed.clone()];
        let error = changes
            .replace_with(wanted.clone(), |changes, path, full| {
                if path == failed.parent().unwrap() {
                    return Err(io::Error::from(io::ErrorKind::PermissionDenied));
                }
                let key = watch_path(changes, path, full)?;
                if path == extra.parent().unwrap() {
                    partial_key = Some(key);
                }
                Ok(key)
            })
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(changes.paths, previous_paths);
        assert_eq!(changes.watched, previous_watches);
        assert_eq!(
            changes
                .changes
                .unwatch(partial_key.unwrap())
                .unwrap_err()
                .raw_os_error(),
            Some(rustix::io::Errno::INVAL.raw_os_error()),
            "partial acquisitions must be released"
        );
        assert!(
            !changes.take().unwrap(),
            "rollback must not make its own invalidation loop"
        );
        seeddesk_atomic_file::write(&old, "old watch still works").unwrap();
        assert!(changes.take().unwrap());
        assert!(
            changes.replace(wanted).unwrap(),
            "the identical desired set must retry acquisition"
        );
        seeddesk_atomic_file::write(failed, "new watch works after retry").unwrap();
        assert!(changes.take().unwrap());
    }

    #[test]
    fn directory_aliases_share_a_watch_without_losing_either_targets_changes() {
        let temporary = tempfile::tempdir().unwrap();
        let actual = temporary.path().join("a-actual");
        let alias = temporary.path().join("z-alias");
        fs::create_dir(&actual).unwrap();
        std::os::unix::fs::symlink(&actual, &alias).unwrap();
        let mut changes = Paths::new([actual.join("first"), alias.join("second")]).unwrap();
        seeddesk_atomic_file::write(alias.join("second"), "changed").unwrap();
        assert!(changes.take().unwrap());
        assert!(!changes.take().unwrap());
        seeddesk_atomic_file::write(actual.join("first"), "changed").unwrap();
        assert!(changes.take().unwrap());
    }

    #[test]
    fn subscription_precedes_initial_read_and_follows_atomic_replacement() {
        let temporary = tempfile::tempdir().unwrap();
        let path = temporary.path().join("record");
        let mut changes = Paths::new([path.clone()]).unwrap();
        seeddesk_atomic_file::write(&path, "initial").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "initial");
        assert!(changes.take().unwrap());
        assert!(!changes.take().unwrap());
        let staged = temporary.path().join("staged");
        seeddesk_atomic_file::write(&staged, "replacement").unwrap();
        fs::rename(staged, &path).unwrap();
        assert!(changes.take().unwrap());
        assert_eq!(fs::read_to_string(path).unwrap(), "replacement");
    }

    #[test]
    fn missing_directory_creation_and_replacement_reestablish_subscriptions() {
        let temporary = tempfile::tempdir().unwrap();
        let parent = temporary.path().join("state");
        let path = parent.join("record");
        let mut changes = Paths::new([path.clone()]).unwrap();
        fs::create_dir(&parent).unwrap();
        seeddesk_atomic_file::write(&path, "first").unwrap();
        assert!(changes.take().unwrap());
        let previous_key = changes.watched[&parent];
        fs::rename(&parent, temporary.path().join("old")).unwrap();
        fs::create_dir(&parent).unwrap();
        seeddesk_atomic_file::write(&path, "replacement").unwrap();
        assert!(changes.take().unwrap());
        seeddesk_atomic_file::write(&path, "new").unwrap();
        assert!(changes.take().unwrap());
        assert_eq!(
            changes
                .changes
                .unwatch(previous_key)
                .unwrap_err()
                .raw_os_error(),
            Some(rustix::io::Errno::INVAL.raw_os_error())
        );
        // The moved-aside inode is no longer a subscription. Repeated
        // replacements cannot accumulate watches of abandoned directories.
        changes.take().unwrap();
        seeddesk_atomic_file::write(temporary.path().join("old/record"), "irrelevant").unwrap();
        assert!(!changes.take().unwrap());
    }

    #[test]
    fn overflow_resynchronizes_and_unrelated_generated_trees_are_quiet() {
        let temporary = tempfile::tempdir().unwrap();
        let path = temporary.path().join("record");
        seeddesk_atomic_file::write(&path, "state").unwrap();
        let mut changes = Paths::new([path]).unwrap();
        let mut refreshes = 0;
        assert!(changes
            .apply(
                vec![crate::Change {
                    key: -1,
                    removed: false,
                    name: None,
                    invalidated: true,
                    settled: false,
                    created: false,
                    opened: false,
                }],
                || refreshes += 1,
            )
            .unwrap());
        assert_eq!(refreshes, 1);
        assert!(!changes.take().unwrap());
        let generated = temporary.path().join("target");
        fs::create_dir(&generated).unwrap();
        seeddesk_atomic_file::write(generated.join("output"), "noise").unwrap();
        assert!(!changes.take().unwrap());
        assert!(!changes.replace(changes.paths.clone()).unwrap());
    }

    #[test]
    fn a_relevant_batch_announces_refresh_before_inspecting_paths() {
        let temporary = tempfile::tempdir().unwrap();
        let parent = temporary.path().join("new");
        let mut changes = Paths::new([parent.join("record")]).unwrap();
        let key = changes.watched[temporary.path()];
        let event = crate::Change {
            key,
            removed: false,
            name: Some("new".into()),
            invalidated: false,
            settled: false,
            created: false,
            opened: false,
        };
        let mut refreshes = 0;
        assert!(changes
            .apply(vec![event.clone(), event], || {
                refreshes += 1;
                // The refresh must inspect this directory after the callback.
                fs::create_dir(&parent).unwrap();
            })
            .unwrap());
        assert_eq!(refreshes, 1, "one announcement for the whole batch");
        assert!(changes.watched.contains_key(&parent));
    }

    #[test]
    fn irrelevant_events_and_retired_watches_do_not_announce_refresh() {
        let temporary = tempfile::tempdir().unwrap();
        let mut changes = Paths::new([temporary.path().join("record")]).unwrap();
        let key = changes.watched[temporary.path()];
        assert!(!changes
            .apply(
                vec![
                    crate::Change {
                        key,
                        removed: false,
                        name: Some("unrelated".into()),
                        invalidated: false,
                        settled: false,
                        created: false,
                        opened: false,
                    },
                    crate::Change {
                        key: i32::MAX,
                        removed: false,
                        name: None,
                        invalidated: true,
                        settled: false,
                        created: false,
                        opened: false,
                    },
                ],
                || panic!("irrelevant events must not announce a refresh"),
            )
            .unwrap());
    }

    #[test]
    fn writes_to_unrelated_files_in_strict_ancestors_do_not_wake_the_descriptor() {
        use std::ffi::OsStr;
        use std::io::Write;
        let temporary = tempfile::tempdir().unwrap();
        let temporary_root = std::path::absolute(temporary.path()).unwrap();
        let nested = temporary_root.join("nested/state");
        let record = nested.join("record");
        fs::create_dir_all(&nested).unwrap();
        seeddesk_atomic_file::write(&record, "initial").unwrap();
        let unrelated = temporary_root.join("harness.clock");
        let mut clock = fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .read(true)
            .write(true)
            .open(&unrelated)
            .unwrap();

        let mut changes = Paths::new([record.clone()]).unwrap();
        // Every real ancestor up to `/` is watched, and parallel tests create
        // and remove entries in shared ancestors such as TMPDIR. Only this
        // test touches its own tempdir, so inspect events on that subtree's
        // watch keys rather than raw readability of the whole descriptor.
        let own_keys = |changes: &Paths| {
            changes
                .watched
                .iter()
                .filter(|(path, _)| path.starts_with(&temporary_root))
                .map(|(_, key)| *key)
                .collect::<BTreeSet<_>>()
        };
        let temporary_key = changes.watched[&temporary_root];
        let keys = own_keys(&changes);
        assert!(keys.contains(&temporary_key));
        assert!(!changes.full_keys.contains(&temporary_key));
        let events = changes.changes.take().unwrap();
        assert!(
            !events.iter().any(|event| keys.contains(&event.key)),
            "quiet start: {events:?}"
        );

        // In-place writes to an unrelated file in a strict ancestor must not
        // emit any inotify event on our watched subtree.
        clock.write_all(b"tick-1").unwrap();
        clock.flush().unwrap();
        drop(clock);
        let events = changes.changes.take().unwrap();
        assert!(
            !events.iter().any(|event| keys.contains(&event.key)),
            "strict ancestor file writes must not wake the watcher: {events:?}"
        );

        // Direct writes to the watched target still wake the descriptor.
        let mut file = fs::OpenOptions::new().write(true).open(&record).unwrap();
        file.write_all(b"updated").unwrap();
        drop(file);
        let events = changes.changes.take().unwrap();
        let parent_key = changes.watched[&nested];
        assert!(
            events.iter().any(|event| event.key == parent_key
                && event.name.as_deref() == Some(OsStr::new("record"))),
            "direct write must emit an event on the target parent: {events:?}"
        );
        assert!(changes.apply(events, || {}).unwrap());
        assert!(!changes.take().unwrap());

        // Replacing an intermediate directory in that same strict ancestor
        // still wakes the descriptor and reestablishes subscriptions.
        let moved = temporary_root.join("nested-old");
        fs::rename(temporary_root.join("nested"), &moved).unwrap();
        fs::create_dir_all(&nested).unwrap();
        seeddesk_atomic_file::write(&record, "recreated").unwrap();
        let keys = own_keys(&changes);
        let events = changes.changes.take().unwrap();
        assert!(
            events.iter().any(|event| keys.contains(&event.key)),
            "strict ancestor directory replacement must wake the watcher: {events:?}"
        );
        assert!(changes.apply(events, || {}).unwrap());
        assert!(!changes.take().unwrap());
    }

    #[test]
    fn a_strict_ancestor_symlink_alias_does_not_downgrade_a_full_watch() {
        use std::io::Write;
        let temporary = tempfile::tempdir().unwrap();
        let actual = temporary.path().join("a-actual");
        let alias = temporary.path().join("z-alias");
        let sub = actual.join("sub");
        fs::create_dir_all(&sub).unwrap();
        std::os::unix::fs::symlink(&actual, &alias).unwrap();
        let direct_target = actual.join("record");
        let nested_target = alias.join("sub/other");
        seeddesk_atomic_file::write(&direct_target, "initial").unwrap();
        seeddesk_atomic_file::write(&nested_target, "initial").unwrap();

        let mut changes = Paths::new([direct_target.clone(), nested_target]).unwrap();
        // Modifying the direct target in place requires IN_MODIFY/IN_CLOSE_WRITE
        // on `actual`, which must survive `z-alias` being visited later as a
        // strict ancestor of `z-alias/sub/other`.
        let mut file = fs::OpenOptions::new()
            .write(true)
            .open(&direct_target)
            .unwrap();
        file.write_all(b"in-place").unwrap();
        drop(file);
        assert!(crate::ready(&changes, crate::Interest::Readable, &crate::Now).unwrap());
        assert!(changes.take().unwrap());
    }
}
