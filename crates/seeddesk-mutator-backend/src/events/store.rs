//! Non-recursive observation of authoritative chat records and their hints.
use crate::{is_chat_identity, ChatStore};
use seeddesk_wait::Changes;
use std::{
    collections::BTreeSet,
    os::fd::{AsFd, BorrowedFd},
};

pub struct StoreWatch {
    changes: Changes,
    store: ChatStore,
    history: i32,
    stages: i32,
    notices: i32,
    state: i32,
    /// Watched directly for in-place edits since its parent directory uses entry-only events.
    settings: i32,
    /// Retired watches from replaced settings files whose removal events should be ignored.
    retired_settings: BTreeSet<i32>,
    ancestors: std::collections::BTreeMap<i32, std::path::PathBuf>,
}

const ENTRY_EVENTS: u32 = libc::IN_CREATE
    | libc::IN_DELETE
    | libc::IN_MOVED_FROM
    | libc::IN_MOVED_TO
    | libc::IN_DELETE_SELF
    | libc::IN_MOVE_SELF
    | libc::IN_ONLYDIR;

/// Watch entry events only (not writes): host-wide locks in this directory open and close for
/// writing hundreds of times/sec.
fn watch_entries(changes: &Changes, path: &std::path::Path) -> std::io::Result<i32> {
    use std::os::{fd::AsRawFd, unix::ffi::OsStrExt};
    let path = std::ffi::CString::new(path.as_os_str().as_bytes())
        .map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
    // SAFETY: the descriptor is the live inotify instance `changes` owns and
    // `path` is a NUL-terminated string that outlives the call.
    let key = unsafe {
        libc::inotify_add_watch(changes.as_fd().as_raw_fd(), path.as_ptr(), ENTRY_EVENTS)
    };
    if key < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(key)
}

/// Watch `path` with `watch`, answering `-1` while nothing is there.
fn watch_present(
    changes: &Changes,
    path: &std::path::Path,
    watch: impl Fn(&Changes, &std::path::Path) -> std::io::Result<i32>,
) -> std::io::Result<i32> {
    match watch(changes, path) {
        Ok(key) => Ok(key),
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(-1)
        }
        Err(error) => Err(error),
    }
}

fn settings_path(store: &ChatStore) -> std::path::PathBuf {
    store
        .shared_state_directory
        .join(seeddesk_core::vm_slots::MUTATOR_SETTINGS_FILE_NAME)
}

#[derive(Default, Debug)]
pub struct StoreChanges {
    pub chats: BTreeSet<String>,
    pub catalog: bool,
    pub metadata: BTreeSet<String>,
    pub relationships: bool,
    pub settings: bool,
    pub resync: bool,
}

impl StoreWatch {
    pub fn new(store: ChatStore) -> anyhow::Result<Self> {
        let changes = Changes::new()?;
        let history = changes.watch_key(&store.directory)?;
        let stages = changes.watch_key(&store.stage_directory()?)?;
        let notices = changes.watch_key(&store.chat_change_notice_directory()?)?;
        let state = watch_entries(&changes, &store.shared_state_directory)?;
        let settings = watch_present(&changes, &settings_path(&store), |changes, path| {
            changes.watch_key(path)
        })?;
        let mut ancestors = std::collections::BTreeMap::new();
        for target in [&store.directory, &store.shared_state_directory] {
            for path in target.ancestors().skip(1).take(256) {
                if path.is_dir() {
                    ancestors.insert(watch_entries(&changes, path)?, path.to_owned());
                }
            }
        }
        Ok(Self {
            changes,
            store,
            history,
            stages,
            notices,
            state,
            settings,
            retired_settings: BTreeSet::new(),
            ancestors,
        })
    }

    pub fn take(&mut self) -> anyhow::Result<StoreChanges> {
        let mut result = StoreChanges::default();
        let mut settings_replaced = false;
        for event in self.changes.take()? {
            // The settings file's own watch: written in place, or replaced,
            // which retires that watch. Neither is a reason to read the whole
            // store again.
            if event.key >= 0 && event.key == self.settings {
                result.settings = true;
                settings_replaced |= event.invalidated;
                continue;
            }
            if self.retired_settings.contains(&event.key) {
                if event.invalidated {
                    self.retired_settings.remove(&event.key);
                }
                continue;
            }
            if event.invalidated {
                result.resync = true;
                continue;
            }
            let Some(name) = event.name.as_deref().and_then(|n| n.to_str()) else {
                continue;
            };
            if event.key == self.stages {
                if let Some(identity) = crate::staged_chat_identity(std::ffi::OsStr::new(name)) {
                    result.chats.insert(identity.to_owned());
                    result.catalog = true;
                }
            } else if event.key == self.history {
                if name == crate::CHAT_STAGE_DIRECTORY_NAME {
                    result.resync = true;
                    continue;
                }
                // Stages and locks are not committed records. Appends and
                // atomic replacement of a real record name both invalidate
                // exactly its chat, even when no notice was published.
                if let Some((identity, suffix)) = name.split_once('.') {
                    // Skip disk-usage cache updates to avoid a re-measurement feedback loop during
                    // active gates.
                    if Some(suffix) == crate::store::CHAT_WORKTREE_USAGE_SUFFIX.strip_prefix('.') {
                        continue;
                    }
                    let transient = suffix.split('.').any(|part| {
                        part == "lock"
                            || part.ends_with("-lock")
                            || part.starts_with("lock-")
                            || part.contains("-lock-")
                    }) || suffix.ends_with(".writing");
                    if is_chat_identity(identity) && !transient {
                        result.chats.insert(identity.to_owned());
                        if event.removed || (suffix != "jsonl" && suffix != "activity.jsonl") {
                            result.metadata.insert(identity.to_owned());
                        }
                        result.relationships |= suffix == "child-v1" || suffix == "child-report-v1";
                    }
                }
            } else if event.key == self.notices {
                if is_chat_identity(name) {
                    result.chats.insert(name.to_owned());
                    result.metadata.insert(name.to_owned());
                } else if !name.starts_with('.')
                    && !name.contains("lock")
                    && !name.ends_with(".writing")
                {
                    result.settings = true;
                }
            } else if event.key == self.state {
                // Only named records, not a worker's temporary inode, can
                // change a durable projection. Subdirectories are not watched
                // recursively: build output cannot reach this observer.
                if name == seeddesk_core::vm_slots::MUTATOR_SETTINGS_FILE_NAME {
                    result.settings = true;
                    settings_replaced = true;
                }
                if self.store.directory.file_name().is_some_and(|n| n == name)
                    || name == crate::CHAT_CHANGE_NOTICE_DIRECTORY_NAME
                {
                    result.resync = true;
                }
            } else if let Some(directory) = self.ancestors.get(&event.key) {
                let candidate = directory.join(name);
                result.resync |= self.store.directory.starts_with(&candidate)
                    || self.store.shared_state_directory.starts_with(&candidate);
            }
        }
        if settings_replaced && !result.resync {
            let previous = self.settings;
            self.settings = watch_present(&self.changes, &settings_path(&self.store), |c, p| {
                c.watch_key(p)
            })?;
            // Only watches explicitly unwatched here still emit IN_IGNORED.
            if previous >= 0 && previous != self.settings && self.changes.unwatch(previous).is_ok()
            {
                self.retired_settings.insert(previous);
            }
        }
        if result.resync {
            let previous = [
                self.history,
                self.stages,
                self.notices,
                self.state,
                self.settings,
            ]
            .into_iter()
            .chain(self.ancestors.keys().copied())
            .filter(|key| *key >= 0)
            .collect::<BTreeSet<_>>();
            // Rearm watches before the caller re-reads state so concurrent replacements queue on
            // the new watch.
            let rearm = |changes: &Changes, path: &std::path::Path| {
                watch_present(changes, path, |changes, path| changes.watch_key(path))
            };
            let entries = |changes: &Changes, path: &std::path::Path| {
                watch_present(changes, path, watch_entries)
            };
            self.history = rearm(&self.changes, &self.store.directory)?;
            // Reader on window thread must never create missing directories; observe via parent
            // until writer creates it.
            self.stages = rearm(
                &self.changes,
                &self.store.directory.join(crate::CHAT_STAGE_DIRECTORY_NAME),
            )?;
            self.notices = rearm(
                &self.changes,
                &self
                    .store
                    .shared_state_directory
                    .join(crate::CHAT_CHANGE_NOTICE_DIRECTORY_NAME),
            )?;
            self.state = entries(&self.changes, &self.store.shared_state_directory)?;
            self.settings = rearm(&self.changes, &settings_path(&self.store))?;
            self.ancestors.clear();
            for target in [&self.store.directory, &self.store.shared_state_directory] {
                for path in target.ancestors().skip(1).take(256) {
                    let key = entries(&self.changes, path)?;
                    if key >= 0 {
                        self.ancestors.insert(key, path.to_owned());
                    }
                }
            }
            let retained = [
                self.history,
                self.stages,
                self.notices,
                self.state,
                self.settings,
            ]
            .into_iter()
            .chain(self.ancestors.keys().copied())
            .collect::<BTreeSet<_>>();
            for key in previous.difference(&retained) {
                let _ = self.changes.unwatch(*key);
            }
        }
        Ok(result)
    }
}

impl AsFd for StoreWatch {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.changes.as_fd()
    }
}

pub const MAX_QUEUED_CHAT_INVALIDATIONS: usize = 4_096;

/// A bounded, coalescing FIFO. A hot chat returns at the back after it was
/// serviced; it cannot continually overtake another chat's invalidation.
#[derive(Default, Debug)]
pub struct DirtyChats {
    queue: std::collections::VecDeque<String>,
    set: BTreeSet<String>,
    pub overflow: bool,
}
impl DirtyChats {
    pub fn insert(&mut self, identity: String) {
        if self.set.contains(&identity) {
            return;
        }
        if self.set.len() >= MAX_QUEUED_CHAT_INVALIDATIONS {
            self.overflow = true;
            return;
        }
        self.set.insert(identity.clone());
        self.queue.push_back(identity);
    }
    pub fn pop(&mut self) -> Option<String> {
        let identity = self.queue.pop_front()?;
        self.set.remove(&identity);
        Some(identity)
    }
    pub fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }
}
