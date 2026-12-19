use super::*;
use crate::{create_or_verify_real_subdirectory, diagnostic_line, require_owned_real_directory};
use anyhow::{ensure, Context, Result};
#[cfg(any(test, feature = "test-support"))]
use std::collections::{BTreeMap, BTreeSet};
use std::{
    fs::{self, OpenOptions},
    io::{Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::Duration,
};

/// Hint-only change-notice directory; durable sidecars and live chat host remain authoritative, and
/// no normal reader repeatedly scans it. Deliberately unfenced: losing or missing a notice costs
/// only window latency, never state.
pub const CHAT_CHANGE_NOTICE_DIRECTORY_NAME: &str = "mutator-chat-changes";
pub const CHAT_CHANGE_NOTICE_STAGE_PREFIX: &str = ".notice-v1-";
pub const CHAT_CHANGE_NOTICE_STAGE_SUFFIX: &str = ".writing";
/// Retention before any window may reap a notice; cleanup runs in bounded slices only when
/// observation work wakes it (no idle timer). Startup and invalidation resync authoritative records
/// regardless.
pub const CHAT_CHANGE_NOTICE_RETENTION: Duration = Duration::from_secs(60);
/// A safety valve on one notice-directory pass. Retention already bounds the
/// directory; this bounds it again if a clock moves backwards or removal is
/// refused, so the observation worker can never be held by the traversal.
#[cfg(any(test, feature = "test-support"))]
pub const MAX_CHAT_CHANGE_NOTICE_SCANS_PER_PASS: usize = 2_048;
const MAX_CHAT_CHANGE_NOTICE_PRUNES_PER_PASS: usize = 64;
#[derive(Debug, Default)]
pub struct ChatChangeNoticeState {
    /// The notice directory once this process has created or verified it, so
    /// the ownership and permission checks are paid once rather than on every
    /// poll of every window.
    directory: Option<PathBuf>,
    cleanup: Option<fs::ReadDir>,
    /// Per-chat acted-on notice stamp; publishing renames a fresh file over the name (new inode and
    /// later timestamp), so detection needs no clock. Entries drop as notices are reaped, keeping
    /// only recent chats.
    #[cfg(any(test, feature = "test-support"))]
    applied: BTreeMap<String, ChatChangeNoticeStamp>,
    /// The last reason this process could not read the notices. A window
    /// reads them several times a second, so a directory it cannot reach at
    /// all says so once rather than filling the log at that cadence.
    #[cfg(any(test, feature = "test-support"))]
    unreadable: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg(any(test, feature = "test-support"))]
pub struct ChatChangeNoticeStamp {
    inode: u64,
    published_seconds: i64,
    published_nanoseconds: i64,
}

impl ChatStore {
    /// A retained iterator makes cleanup fair without rebuilding or retaining
    /// a catalog of notice identities. Never hold the UI's cache mutex while
    /// reading directory entries or metadata. At most one iterator is retained.
    pub fn prune_chat_change_notices(&self) -> Result<()> {
        let directory = self.chat_change_notice_directory()?;
        let retained = self
            .chat_changes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .cleanup
            .take();
        let mut entries = match retained {
            Some(entries) => entries,
            None => fs::read_dir(&directory)?,
        };
        let expired_before = seeddesk_core::clock::wall().checked_sub(CHAT_CHANGE_NOTICE_RETENTION);
        for _ in 0..MAX_CHAT_CHANGE_NOTICE_PRUNES_PER_PASS {
            let Some(entry) = entries.next() else {
                return Ok(());
            };
            let entry = entry?;
            if let Ok(metadata) = fs::symlink_metadata(entry.path()) {
                if metadata.is_file()
                    && metadata.uid() == unsafe { libc::geteuid() }
                    && expired_before
                        .is_some_and(|before| metadata.modified().is_ok_and(|at| at < before))
                {
                    let _ = fs::remove_file(entry.path());
                }
            }
        }
        self.chat_changes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .cleanup = Some(entries);
        Ok(())
    }
    /// The shared directory windows drop change notices in, created on this
    /// process's first use of it and verified the same way the attachment
    /// store beside it is.
    pub fn chat_change_notice_directory(&self) -> Result<PathBuf> {
        if let Some(directory) = self
            .chat_changes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .directory
            .clone()
        {
            return Ok(directory);
        }
        // Keep dir verification outside chat_changes lock so Wayland thread never blocks on
        // observation traversal.
        let directory = create_or_verify_real_subdirectory(
            &self.shared_state_directory,
            Path::new(CHAT_CHANGE_NOTICE_DIRECTORY_NAME),
            "shared Mutator chat-change notices",
        )?;
        require_owned_real_directory(&directory, "shared Mutator chat-change notices")?;
        crate::restrict_directory_mode(&directory, 0o700, "shared Mutator chat-change notices")?;
        self.chat_changes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .directory = Some(directory.clone());
        Ok(directory)
    }

    /// Broadcast a hint that `identity` changed so peer windows read it immediately. Never fails an
    /// already-landed operation; publish failures log a diagnostic line and fall back to rotation
    /// convergence.
    pub fn publish_chat_change(&self, identity: &str) {
        if let Err(error) = self.publish_chat_change_notice(identity) {
            let _ = diagnostic_line(format!(
                "mutator_chat_change_notice_failed chat={identity} reason={}\n",
                serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
            ));
        }
    }

    fn publish_chat_change_notice(&self, identity: &str) -> Result<()> {
        ensure!(
            is_chat_identity(identity),
            "a chat-change notice is named by a chat identity"
        );
        let directory = self.chat_change_notice_directory()?;
        let temporary = directory.join(format!(
            "{CHAT_CHANGE_NOTICE_STAGE_PREFIX}{}{CHAT_CHANGE_NOTICE_STAGE_SUFFIX}",
            uuid::Uuid::new_v4().simple()
        ));
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(&temporary)
            .with_context(|| format!("create chat-change notice {}", temporary.display()))?;
        drop(file);
        // Unfenced rename is intentional: notices are hints, and fsyncing would stall every archive
        // press.
        if let Err(error) = fs::rename(&temporary, directory.join(identity)) {
            let _ = fs::remove_file(&temporary);
            return Err(error)
                .with_context(|| format!("publish chat-change notice for chat {identity}"));
        }
        Ok(())
    }

    /// Returns chats changed by other windows in one bounded, non-blocking pass. Unreadable
    /// directories/slots or concurrently removed notices only skip the early read and fall back to
    /// rotation convergence.
    #[cfg(any(test, feature = "test-support"))]
    pub fn take_chat_changes(&self) -> Vec<String> {
        let outcome = self.read_chat_changes();
        let reason = outcome.as_ref().err().map(|error| format!("{error:#}"));
        let mut state = self
            .chat_changes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.unreadable != reason {
            if let Some(reason) = &reason {
                let _ = diagnostic_line(format!(
                    "mutator_chat_change_notices_unreadable reason={}\n",
                    serde_json::to_string(reason).unwrap_or_default()
                ));
            }
            state.unreadable = reason;
        }
        outcome.unwrap_or_default()
    }

    #[cfg(any(test, feature = "test-support"))]
    fn read_chat_changes(&self) -> Result<Vec<String>> {
        let directory = self.chat_change_notice_directory()?;
        let mut entries = fs::read_dir(&directory).with_context(|| {
            format!(
                "list shared Mutator chat-change notices {}",
                directory.display()
            )
        })?;
        let expired_before = seeddesk_core::clock::wall().checked_sub(CHAT_CHANGE_NOTICE_RETENTION);
        let mut published = Vec::new();
        let mut live = BTreeSet::new();
        let mut scanned = 0_usize;
        let mut whole_directory = true;
        loop {
            if scanned >= MAX_CHAT_CHANGE_NOTICE_SCANS_PER_PASS {
                whole_directory = false;
                break;
            }
            let Some(entry) = entries.next() else { break };
            scanned = scanned.saturating_add(1);
            // A transiently unreadable slot says nothing about the notices
            // after it.
            let Ok(entry) = entry else { continue };
            let name = entry.file_name();
            let path = directory.join(&name);
            let Ok(metadata) = fs::symlink_metadata(&path) else {
                continue;
            };
            let expired = expired_before.is_some_and(|expired_before| {
                metadata
                    .modified()
                    .is_ok_and(|published| published < expired_before)
            });
            let identity = name
                .to_str()
                .filter(|identity| is_chat_identity(identity))
                .filter(|_| metadata.is_file() && metadata.uid() == unsafe { libc::geteuid() })
                .map(str::to_owned);
            let Some(identity) = identity else {
                // A writer's abandoned stage, or anything else this user did
                // not publish as a notice. Only its age removes it.
                if expired {
                    let _ = fs::remove_file(&path);
                }
                continue;
            };
            if !expired {
                live.insert(identity.clone());
            }
            published.push((
                identity,
                ChatChangeNoticeStamp {
                    inode: metadata.ino(),
                    published_seconds: metadata.mtime(),
                    published_nanoseconds: metadata.mtime_nsec(),
                },
                expired,
            ));
        }
        let mut changed = Vec::new();
        let mut state = self
            .chat_changes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for (identity, stamp, expired) in published {
            if state.applied.get(&identity) != Some(&stamp) {
                state.applied.insert(identity.clone(), stamp);
                changed.push(identity.clone());
            }
            if expired {
                // Reaping after answering for the notice, never instead of
                // it: the pass that removes one is still the pass that acts
                // on it.
                let _ = fs::remove_file(directory.join(&identity));
                state.applied.remove(&identity);
            }
        }
        // Only a pass that saw the whole directory knows which notices are
        // gone, and that is what keeps the map to recently changed chats.
        if whole_directory {
            state.applied.retain(|identity, _| live.contains(identity));
        }
        Ok(changed)
    }

    /// Hint asking the next window that notices `identity` to open it; writes the request file
    /// before re-publishing the chat notice so readers see both. Write failures only cost a sidebar
    /// click, and unclaimed requests expire via notice retention.
    pub fn request_chat_selection(&self, identity: &str) {
        if let Err(error) = self.write_chat_selection_request(identity) {
            let _ = diagnostic_line(format!(
                "mutator_chat_selection_request_failed chat={identity} reason={}\n",
                serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
            ));
        }
        self.publish_chat_change(identity);
    }

    fn write_chat_selection_request(&self, identity: &str) -> Result<()> {
        ensure!(
            is_chat_identity(identity),
            "a chat-selection request is named by a chat identity"
        );
        self.publish_change_notice_request(CHAT_SELECTION_REQUEST_NAME, identity)
            .with_context(|| format!("publish chat-selection request for chat {identity}"))
    }

    /// Claims the selection request if its chat is in `noticed` so one window opens it, leaving
    /// unmatched requests for the matching pass. Requests older than notice retention are dropped
    /// so stale clicks never surprise the user later.
    pub fn take_chat_selection_request(&self, noticed: &[String]) -> Option<String> {
        if noticed.is_empty() {
            return None;
        }
        self.take_change_notice_request(CHAT_SELECTION_REQUEST_NAME, |identity| {
            noticed.iter().any(|noticed| noticed == identity)
        })
    }

    pub(super) fn publish_change_notice_request(&self, name: &str, content: &str) -> Result<()> {
        ensure!(
            !is_chat_identity(name) && content.len() as u64 <= MAX_CHANGE_NOTICE_REQUEST_BYTES,
            "a change-notice request is a short record under a name that is not a chat"
        );
        let directory = self.chat_change_notice_directory()?;
        let temporary = directory.join(format!(
            "{CHAT_CHANGE_NOTICE_STAGE_PREFIX}{}{CHAT_CHANGE_NOTICE_STAGE_SUFFIX}",
            uuid::Uuid::new_v4().simple()
        ));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(&temporary)
            .with_context(|| format!("create change-notice request {}", temporary.display()))?;
        let written = file.write_all(content.as_bytes());
        drop(file);
        if let Err(error) = written.and_then(|()| fs::rename(&temporary, directory.join(name))) {
            let _ = fs::remove_file(&temporary);
            return Err(error).with_context(|| format!("publish change-notice request {name}"));
        }
        Ok(())
    }

    /// Claims request `name` only if `accept` returns true so one process acts on it, leaving
    /// refused requests intact for their target process. Requests past notice retention are removed
    /// unread.
    pub(super) fn take_change_notice_request(
        &self,
        name: &str,
        accept: impl FnOnce(&str) -> bool,
    ) -> Option<String> {
        let directory = self.chat_change_notice_directory().ok()?;
        let path = directory.join(name);
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(&path)
            .ok()?;
        let metadata = file.metadata().ok()?;
        if !metadata.is_file() || metadata.uid() != unsafe { libc::geteuid() } {
            return None;
        }
        let expired = seeddesk_core::clock::wall()
            .checked_sub(CHAT_CHANGE_NOTICE_RETENTION)
            .is_some_and(|expired_before| {
                metadata
                    .modified()
                    .is_ok_and(|published| published < expired_before)
            });
        if expired {
            let _ = fs::remove_file(&path);
            return None;
        }
        let mut content = String::new();
        file.take(MAX_CHANGE_NOTICE_REQUEST_BYTES)
            .read_to_string(&mut content)
            .ok()?;
        if !accept(&content) {
            return None;
        }
        // Rename claims exclusively; inode check ensures a newer concurrent request is not stolen.
        let claim = directory.join(format!(
            "{CHAT_CHANGE_NOTICE_STAGE_PREFIX}{}{CHAT_CHANGE_NOTICE_STAGE_SUFFIX}",
            uuid::Uuid::new_v4().simple()
        ));
        fs::rename(&path, &claim).ok()?;
        let claimed = fs::symlink_metadata(&claim).ok()?;
        if claimed.ino() != metadata.ino() {
            if fs::rename(&claim, &path).is_err() {
                let _ = fs::remove_file(&claim);
            }
            return None;
        }
        let _ = fs::remove_file(&claim);
        Some(content)
    }
}

/// The single selection request's name inside the change-notice directory.
/// It is not a chat identity, so a notice pass never reads it as a chat and
/// reaps it by age like an abandoned stage.
pub const CHAT_SELECTION_REQUEST_NAME: &str = "selection-request";
/// More than a chat identity or any other request's record, so a foreign file
/// cannot be read at length.
const MAX_CHANGE_NOTICE_REQUEST_BYTES: u64 = 64;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests_prelude::*;

    #[test]
    fn bounded_hint_cleanup_keeps_its_place_and_preserves_fresh_records() {
        let (_temporary, store) = test_chat_store();
        let directory = store.chat_change_notice_directory().unwrap();
        for number in 0..130 {
            let path = directory.join(format!("{number:032x}"));
            seeddesk_atomic_file::write(&path, b"").unwrap();
            set_file_modified_time(&path, aged());
        }
        let fresh = directory.join("fresh-request");
        seeddesk_atomic_file::write(&fresh, b"fresh").unwrap();
        store.prune_chat_change_notices().unwrap();
        assert!((67..=68).contains(&fs::read_dir(&directory).unwrap().count()));
        store.prune_chat_change_notices().unwrap();
        store.prune_chat_change_notices().unwrap();
        assert_eq!(fs::read_dir(&directory).unwrap().count(), 1);
        assert!(fresh.exists());
        assert!(store.chat_changes.lock().unwrap().cleanup.is_none());
    }

    #[test]
    fn a_change_notice_is_reaped_once_it_is_older_than_any_window_needs_it() {
        let (_temporary, store) = test_chat_store();
        let uuid = "00000000000000000000000000000034";
        store.write_chat_archived(uuid, true).unwrap();
        let notice = store.chat_change_notice_directory().unwrap().join(uuid);
        assert!(notice.is_file());

        set_file_modified_time(&notice, aged());

        // The pass that removes a notice is still the pass that answers for
        // it: a window that has not seen this one yet is not made to miss it
        // by being the one that reaps it.
        let peer = independently_reopened_chat_store(&store);
        assert_eq!(peer.take_chat_changes(), vec![uuid.to_owned()]);
        assert!(
            !notice.exists(),
            "a notice older than its retention is removed by whichever window reads it"
        );
        assert!(peer.take_chat_changes().is_empty());
    }

    #[test]
    fn an_abandoned_notice_stage_is_never_read_as_a_chat() {
        let (_temporary, store) = test_chat_store();
        let directory = store.chat_change_notice_directory().unwrap();
        let stage = directory.join(format!(
            "{CHAT_CHANGE_NOTICE_STAGE_PREFIX}abandoned{CHAT_CHANGE_NOTICE_STAGE_SUFFIX}"
        ));
        seeddesk_atomic_file::write(&stage, b"").unwrap();
        seeddesk_atomic_file::write(directory.join("not-a-chat"), b"").unwrap();
        std::os::unix::fs::symlink("/dev/null", directory.join("0".repeat(32))).unwrap();

        let peer = independently_reopened_chat_store(&store);
        assert!(peer.take_chat_changes().is_empty());
        assert!(stage.is_file(), "a fresh stage is left for its writer");

        set_file_modified_time(&stage, aged());
        assert!(peer.take_chat_changes().is_empty());
        assert!(
            !stage.exists(),
            "a stage older than the retention is reclaimed like a notice"
        );
    }

    #[test]
    fn a_selection_request_is_claimed_once_by_a_window_that_noticed_its_chat() {
        let (_temporary, store) = test_chat_store();
        let requested = "00000000000000000000000000000035";
        let other = "00000000000000000000000000000036";
        let first = independently_reopened_chat_store(&store);
        let second = independently_reopened_chat_store(&store);
        store.request_chat_selection(requested);

        let noticed = first.take_chat_changes();
        assert_eq!(noticed, vec![requested.to_owned()]);
        assert_eq!(first.take_chat_selection_request(&[other.to_owned()]), None);
        assert_eq!(
            first.take_chat_selection_request(&noticed),
            Some(requested.to_owned())
        );
        assert_eq!(second.take_chat_selection_request(&noticed), None);
        assert_eq!(first.take_chat_selection_request(&noticed), None);
        let directory = store.chat_change_notice_directory().unwrap();
        assert!(fs::read_dir(&directory).unwrap().all(|entry| !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(CHAT_CHANGE_NOTICE_STAGE_PREFIX)));

        store.request_chat_selection(requested);
        set_file_modified_time(&directory.join(CHAT_SELECTION_REQUEST_NAME), aged());
        assert_eq!(second.take_chat_selection_request(&noticed), None);
        assert!(!directory.join(CHAT_SELECTION_REQUEST_NAME).exists());
    }

    /// A fixed time older than any retention, never one read from the
    /// machine's clock: a file dated to it has outlived every window's need.
    fn aged() -> std::time::SystemTime {
        UNIX_EPOCH + Duration::from_secs(1)
    }

    fn set_file_modified_time(path: &Path, at: std::time::SystemTime) {
        let since_epoch = at.duration_since(UNIX_EPOCH).unwrap();
        let stamp = libc::timeval {
            tv_sec: since_epoch.as_secs() as libc::time_t,
            tv_usec: since_epoch.subsec_micros() as libc::suseconds_t,
        };
        let raw = CString::new(path.as_os_str().as_bytes()).unwrap();
        assert_eq!(
            unsafe { libc::utimes(raw.as_ptr(), [stamp, stamp].as_ptr()) },
            0,
            "backdate {}",
            path.display()
        );
    }
}
