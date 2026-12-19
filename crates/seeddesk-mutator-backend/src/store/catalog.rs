use super::*;
use anyhow::{Context, Result};
use seeddesk_workflow::mutator_archive::{
    MUTATOR_CHAT_ARCHIVE_REQUEST_SUFFIX, MUTATOR_CHAT_ARCHIVE_REQUEST_TAKEN_SUFFIX,
};
use std::{
    collections::{BTreeSet, VecDeque},
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

/// Advisory threshold across shared chats: dormant unterminated tails may rewind to the last
/// committed newline and reread. Active records still receive slices past this bound so complete
/// content is never refused or treated as corrupt.
pub const MAX_RETAINED_SHARED_TAIL_BYTES: usize = 16 * 1024 * 1024;
/// Per-repository cap on dormant CLI-prepared chats neither opened nor archived. Stops errant loops
/// from filling the store (the command is free and starts nothing) without crowding normal use.
pub const MAX_UNOPENED_COMMAND_LINE_CHATS: usize = 32;
/// Durable per-repository cap on unopened crash chats across restarts and competing windows
/// (desktop also coalesces one app/build pair per session). Archived investigations do not count.
pub const MAX_UNOPENED_APPLICATION_CRASH_CHATS: usize = 16;
/// Per-pass `read_dir` slice cap to prevent starving other chat observations while keeping cursor
/// state. Kept large (8192 vs ~100) because a listing must finish before separating in-use chats
/// from archived ones, scanning thousands of chats in 1-2 passes.
pub const MAX_CHAT_DISCOVERY_DIRECTORY_SCANS_PER_PASS: usize = 8192;
pub const MAX_CHAT_DISCOVERY_TIME: Duration = Duration::from_millis(20);
pub fn shared_tail_pending_limit(total: usize, current: usize) -> usize {
    MAX_RETAINED_SHARED_TAIL_BYTES
        .saturating_sub(total.saturating_sub(current))
        .max(current.saturating_add(MAX_CHAT_TAIL_READ_BYTES_PER_POLL))
}
#[derive(Debug, Default)]
pub struct ChatDiscoveryScanState {
    listing: Option<StoreListing>,
    /// The chat logs the last complete listing found and discovery has not
    /// offered yet, the chats in use ahead of the archive.
    queue: VecDeque<(String, PathBuf)>,
    /// How many archived chats the last complete listing found, which the
    /// window shows while it is still reading them.
    listed_archived: Option<usize>,
}

/// In-progress store listing. Because a chat log and its archive marker are separate files returned
/// in arbitrary filesystem order, nothing is offered until every directory entry is seen.
#[derive(Debug)]
struct StoreListing {
    entries: fs::ReadDir,
    logs: Vec<(String, PathBuf)>,
    archived: BTreeSet<String>,
    /// Chats with an archive change still waiting to be applied, whose
    /// archive marker says nothing final about them.
    unsettled: BTreeSet<String>,
    /// Chats being deleted, which no sidebar list counts.
    deleting: BTreeSet<String>,
}

impl StoreListing {
    fn note(&mut self, name: &str, path: PathBuf) {
        let suffixed = |suffix: &str| {
            name.strip_suffix(suffix)
                .filter(|identity| is_chat_identity(identity))
                .map(str::to_owned)
        };
        if let Some(identity) = suffixed(CHAT_LOG_SUFFIX) {
            self.logs.push((identity, path));
        } else if let Some(identity) = suffixed(CHAT_ARCHIVED_SUFFIX) {
            self.archived.insert(identity);
        } else if let Some(identity) = suffixed(CHAT_DELETING_SUFFIX) {
            self.deleting.insert(identity);
        } else if let Some(identity) = suffixed(MUTATOR_CHAT_ARCHIVE_REQUEST_SUFFIX)
            .or_else(|| suffixed(MUTATOR_CHAT_ARCHIVE_REQUEST_TAKEN_SUFFIX))
        {
            self.unsettled.insert(identity);
        }
    }

    /// Orders in-use chats before archived ones using marker names alone: pending archive changes
    /// count as in use so restores are not delayed, and unreadable markers only affect ordering
    /// since each chat is still read in full.
    fn ordered(self) -> (VecDeque<(String, PathBuf)>, usize) {
        let archived =
            |identity: &str| self.archived.contains(identity) && !self.unsettled.contains(identity);
        let (in_use, history): (Vec<_>, Vec<_>) = self
            .logs
            .into_iter()
            .partition(|(identity, _)| !archived(identity));
        let listed_archived = history
            .iter()
            .filter(|(identity, _)| !self.deleting.contains(identity))
            .count();
        (in_use.into_iter().chain(history).collect(), listed_archived)
    }
}
/// Every chat log in the chat-history store at `directory`, as `(identity,
/// path)` pairs, for a caller that must not open the store itself.
pub fn chat_logs_in(directory: &Path) -> Result<Vec<(String, PathBuf)>> {
    let mut logs = Vec::new();
    let entries = fs::read_dir(directory).with_context(|| {
        format!(
            "list shared Mutator chat-history store {}",
            directory.display()
        )
    })?;
    for entry in entries {
        let entry = entry.with_context(|| {
            format!(
                "list shared Mutator chat-history store {}",
                directory.display()
            )
        })?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let Some(identity) = name.strip_suffix(CHAT_LOG_SUFFIX) else {
            continue;
        };
        if is_chat_identity(identity) {
            logs.push((identity.to_owned(), entry.path()));
        }
    }
    Ok(logs)
}

impl ChatStore {
    /// Full-store walk returning `(32-hex-UUID, path)` pairs (ignoring sockets/foreign files).
    /// Frontend discovery must use `scan_unknown_chat_logs` instead; reserved for one-shot callers
    /// like CLI preparation surveys.
    pub fn scan_chat_logs(&self) -> Result<Vec<(String, PathBuf)>> {
        chat_logs_in(&self.directory)
    }

    /// Returns a bounded slice of a retained store traversal (`traversal_finished` when done).
    /// Lists the whole directory incrementally without offering anything until complete, then
    /// yields up to `limit` unknown chats, in-use before archived so active chats appear first.
    pub fn scan_unknown_chat_logs(
        &self,
        known: &BTreeSet<String>,
        _unreadable: &BTreeSet<String>,
        _after: Option<&str>,
        limit: usize,
    ) -> Result<ChatLogScanSlice> {
        if limit == 0 {
            return Ok(ChatLogScanSlice {
                logs: Vec::new(),
                traversal_finished: true,
                listed_archived: None,
            });
        }
        // A pass's time slice is the discovery's own budget: behaviour time.
        let started = seeddesk_core::clock::behaviour();
        let mut state = self
            .chat_discovery
            .lock()
            .map_err(|_| anyhow::anyhow!("chat discovery cursor is poisoned"))?;
        if state.listing.is_none() && state.queue.is_empty() {
            state.listing = Some(StoreListing {
                entries: fs::read_dir(&self.directory).with_context(|| {
                    format!(
                        "list shared Mutator chat-history store {}",
                        self.directory.display()
                    )
                })?,
                logs: Vec::new(),
                archived: BTreeSet::new(),
                unsettled: BTreeSet::new(),
                deleting: BTreeSet::new(),
            });
        }
        if let Some(mut listing) = state.listing.take() {
            let mut scanned = 0_usize;
            let listed = loop {
                if scanned >= MAX_CHAT_DISCOVERY_DIRECTORY_SCANS_PER_PASS
                    || seeddesk_core::clock::behaviour_since(started) >= MAX_CHAT_DISCOVERY_TIME
                {
                    break false;
                }
                let Some(entry) = listing.entries.next() else {
                    break true;
                };
                scanned = scanned.saturating_add(1);
                // A transiently unreadable directory slot cannot discard the
                // retained cursor or starve every entry after it.
                let Ok(entry) = entry else {
                    continue;
                };
                if let Some(name) = entry.file_name().to_str() {
                    listing.note(name, entry.path());
                }
            };
            if !listed {
                state.listing = Some(listing);
                return Ok(ChatLogScanSlice {
                    logs: Vec::new(),
                    traversal_finished: false,
                    listed_archived: state.listed_archived,
                });
            }
            let (queue, listed_archived) = listing.ordered();
            state.queue = queue;
            state.listed_archived = Some(listed_archived);
        }
        let mut logs = Vec::new();
        while logs.len() < limit {
            let Some((identity, path)) = state.queue.pop_front() else {
                break;
            };
            if !known.contains(&identity) {
                logs.push((identity, path));
            }
        }
        // Drop what is already listed from the head of the queue, so a slice
        // that offered its last unknown chat also reports the end.
        while state
            .queue
            .front()
            .is_some_and(|(identity, _)| known.contains(identity))
        {
            state.queue.pop_front();
        }
        // The next observation begins a fresh traversal, so paths created
        // after this listing are eventually seen.
        let traversal_finished = state.queue.is_empty();
        Ok(ChatLogScanSlice {
            logs,
            traversal_finished,
            listed_archived: state.listed_archived,
        })
    }

    /// Test helper draining a full traversal slice by slice. A single slice can return empty if its
    /// time budget expires mid-listing, which would make single-call tests flaky under machine
    /// load.
    #[cfg(any(test, feature = "test-support"))]
    pub fn unknown_chat_logs_to_the_end(
        &self,
        known: &BTreeSet<String>,
        unreadable: &BTreeSet<String>,
        limit: usize,
    ) -> Vec<(String, PathBuf)> {
        let mut logs = Vec::new();
        loop {
            let slice = self
                .scan_unknown_chat_logs(known, unreadable, None, limit)
                .unwrap();
            logs.extend(slice.logs);
            if slice.traversal_finished {
                return logs;
            }
        }
    }

    /// Give back the chats a discovery pass took and had no time left to
    /// read, ahead of everything else, in the order they were offered.
    pub fn return_unread_chat_logs(&self, logs: Vec<(String, PathBuf)>) {
        if let Ok(mut state) = self.chat_discovery.lock() {
            for log in logs.into_iter().rev() {
                state.queue.push_front(log);
            }
        }
    }
}

#[derive(Debug)]
pub struct ChatLogScanSlice {
    pub logs: Vec<(String, PathBuf)>,
    pub traversal_finished: bool,
    /// How many archived chats the last complete listing of the store found,
    /// once one has completed.
    pub listed_archived: Option<usize>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests_prelude::*;

    /// Verifies in-use chats precede archived ones, `listed_archived` is known before reading any
    /// archived chat, pending restores count as in use, and deleting chats are excluded.
    #[test]
    fn discovery_offers_chats_in_use_before_the_archive() {
        let (_temporary, store) = test_chat_store();
        let _clock = seeddesk_core::clock::harness::HarnessClock::install(_temporary.path());
        let identity = |index: usize| format!("{index:032x}");
        for index in 0..12 {
            seeddesk_atomic_file::write(store.log_path(&identity(index)), "").unwrap();
        }
        for index in (0..12).filter(|index| index % 4 != 0) {
            seeddesk_atomic_file::write(store.archived_path(&identity(index)), "").unwrap();
        }
        // One archived chat's restore waits for a removal to let go of it, a
        // second has had its restore taken by the settlement applying it,
        // and a third is being deleted.
        seeddesk_atomic_file::write(store.archive_request_path(&identity(1)), "").unwrap();
        seeddesk_atomic_file::write(store.taken_archive_request_path(&identity(2)), "").unwrap();
        seeddesk_atomic_file::write(store.deleting_path(&identity(3)), "").unwrap();

        let mut offered = Vec::new();
        let mut listed_archived = None;
        loop {
            let slice = store
                .scan_unknown_chat_logs(&BTreeSet::new(), &BTreeSet::new(), None, 2)
                .unwrap();
            assert!(slice.logs.len() <= 2, "a slice keeps its bound");
            listed_archived = listed_archived.or(slice.listed_archived);
            offered.extend(slice.logs.into_iter().map(|(identity, _)| identity));
            if slice.traversal_finished {
                break;
            }
        }
        let in_use: BTreeSet<String> = [0, 1, 2, 4, 8].into_iter().map(identity).collect();
        assert_eq!(offered.len(), 12, "every chat is offered once: {offered:?}");
        assert_eq!(
            offered[..in_use.len()]
                .iter()
                .cloned()
                .collect::<BTreeSet<_>>(),
            in_use,
            "the chats in use come before the archive: {offered:?}"
        );
        assert_eq!(listed_archived, Some(6));

        let known: BTreeSet<String> = (0..12).map(identity).collect();
        let slice = store
            .scan_unknown_chat_logs(&known, &BTreeSet::new(), None, 2)
            .unwrap();
        assert!(slice.logs.is_empty());
        assert!(slice.traversal_finished);
    }

    #[test]
    fn unread_chats_are_offered_again_first() {
        let (_temporary, store) = test_chat_store();
        let _clock = seeddesk_core::clock::harness::HarnessClock::install(_temporary.path());
        for index in 0..6 {
            seeddesk_atomic_file::write(store.log_path(&format!("{index:032x}")), "").unwrap();
        }
        let scan = || {
            store
                .scan_unknown_chat_logs(&BTreeSet::new(), &BTreeSet::new(), None, 3)
                .unwrap()
        };
        let first = scan();
        assert_eq!(first.logs.len(), 3);
        store.return_unread_chat_logs(first.logs[1..].to_vec());
        let second = scan();
        assert_eq!(second.logs[..2], first.logs[1..]);
        assert!(!second.traversal_finished);
    }

    #[test]
    fn discovery_opens_only_one_bounded_slice_of_a_large_valid_log() {
        let (_temporary, store) = test_chat_store();
        let identity = "0000000000000000000000000000007c";
        drop(
            store
                .create_recorder(&test_created_record(identity, 1))
                .unwrap(),
        );
        let mut file = OpenOptions::new()
            .append(true)
            .open(store.log_path(identity))
            .unwrap();
        for index in 0..256 {
            serde_json::to_writer(
                &mut file,
                &TranscriptRecord::System {
                    text: format!("{index}:{}", "x".repeat(4096)),
                    at_unix_ms: None,
                },
            )
            .unwrap();
            file.write_all(b"\n").unwrap();
        }
        file.sync_all().unwrap();

        let bounded = open_chat_log_with_pending_limit(
            &store.log_path(identity),
            MAX_CHAT_TAIL_READ_BYTES_PER_POLL,
        )
        .unwrap()
        .unwrap();
        assert!(bounded.tail.has_immediate_work().unwrap());
        assert!(bounded.transcript_messages_total < 256);
        let complete = open_chat_log(&store.log_path(identity)).unwrap().unwrap();
        assert_eq!(complete.transcript_messages_total, 256);
    }
}
