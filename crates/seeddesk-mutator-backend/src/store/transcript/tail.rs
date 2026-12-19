use super::super::*;
use anyhow::{bail, Context, Result};
use std::{
    fs::{self, OpenOptions},
    io::{self, Read, Seek},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

// Header fields contain internal identities and paths, never message content.
pub const MAX_CHAT_LOG_HEADER_BYTES: usize = 64 * 1024;
pub const MAX_CHAT_HEADER_REF_BYTES: usize = 4 * 1024;
pub const MAX_CHAT_HEADER_PATH_BYTES: usize = 4 * 1024;
pub const MAX_CHAT_HEADER_OPERATION_BYTES: usize = 1024;
/// A shared transcript may grow continuously. One store poll reads a bounded
/// slice so another window producing a large burst cannot monopolize this
/// window's Wayland turn; the file cursor retains the rest for later polls.
pub const MAX_CHAT_TAIL_READ_BYTES_PER_POLL: usize = 512 * 1024;
/// Parsing can cost materially more than reading when a burst consists of
/// many tiny records. Bound both dimensions of one UI turn; complete records
/// left in `pending` are parsed by later polls without moving the file cursor.
pub const MAX_CHAT_TAIL_RECORDS_PER_POLL: usize = 256;
/// An incremental reader over one growing chat log. Only complete lines are
/// consumed: a line the owner is still appending stays on disk until its
/// newline arrives, so a reader never parses a torn write.
#[derive(Debug)]
pub struct TranscriptTail {
    pub path: PathBuf,
    pub device: u64,
    pub inode: u64,
    /// Byte boundary through the last complete record this reader accepted.
    /// `position` may be later while it collects a newline-committed record.
    pub committed_position: u64,
    pub position: u64,
    pub pending: Vec<u8>,
    /// Every collected byte lies before a newline already observed on disk.
    horizon: u64,
    header_limit: Option<usize>,
    discovery_length: u64,
    discovery_cursor: u64,
    search_offset: usize,
    progress: u64,
    #[cfg(any(test, feature = "test-support"))]
    read_requests: usize,
    #[cfg(any(test, feature = "test-support"))]
    poll_read_requests: usize,
    /// Set after a complete line fails to parse; keeps earlier messages and an error notice
    /// visible, and halts further reading because bytes after corruption cannot be trusted.
    pub corrupt: bool,
}

/// Fallibly compact retained bytes, preserving both contents and the old
/// allocation unless the complete replacement is ready to install.
pub fn try_compact_bytes(bytes: &mut Vec<u8>, desired_capacity: usize) -> bool {
    if bytes.len() > desired_capacity {
        return false;
    }
    let mut replacement = Vec::new();
    if replacement.try_reserve_exact(desired_capacity).is_err() {
        return false;
    }
    replacement.extend_from_slice(bytes);
    *bytes = replacement;
    true
}

impl TranscriptTail {
    /// The empty reader carried by a temporary requested-chat row before its
    /// host publishes the durable deferred transcript. It is never followed;
    /// discovery replaces the whole row with the reader opened on that log.
    pub fn unopened() -> Self {
        Self {
            path: PathBuf::new(),
            device: 0,
            inode: 0,
            committed_position: 0,
            position: 0,
            pending: Vec::new(),
            horizon: 0,
            header_limit: None,
            discovery_length: 0,
            discovery_cursor: 0,
            search_offset: 0,
            progress: 0,
            #[cfg(any(test, feature = "test-support"))]
            read_requests: 0,
            #[cfg(any(test, feature = "test-support"))]
            poll_read_requests: 0,
            corrupt: false,
        }
    }

    pub fn open(path: &Path) -> Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(path)
            .with_context(|| format!("open chat log {}", path.display()))?;
        let metadata = file
            .metadata()
            .with_context(|| format!("inspect chat log {}", path.display()))?;
        let effective_uid = unsafe { libc::geteuid() };
        if !metadata.is_file() || metadata.uid() != effective_uid {
            bail!(
                "chat log {} must be a regular file owned by uid {effective_uid}",
                path.display()
            );
        }
        Ok(Self {
            path: path.to_owned(),
            device: metadata.dev(),
            inode: metadata.ino(),
            committed_position: 0,
            position: 0,
            pending: Vec::new(),
            horizon: 0,
            header_limit: None,
            discovery_length: 0,
            discovery_cursor: 0,
            search_offset: 0,
            progress: 0,
            #[cfg(any(test, feature = "test-support"))]
            read_requests: 0,
            #[cfg(any(test, feature = "test-support"))]
            poll_read_requests: 0,
            corrupt: false,
        })
    }

    /// Reads one bounded slice of complete newline-terminated records, deferring trailing partial
    /// lines and excess bytes. Reports corruption once alongside prior valid records, then halts
    /// further reads.
    pub fn take_complete_lines(&mut self) -> (Vec<TranscriptRecord>, Option<String>) {
        self.take_complete_lines_with_pending_limit(usize::MAX)
    }

    /// Read like [`Self::take_complete_lines`], but stop without error when
    /// the caller's process-wide speculative-byte allowance is exhausted.
    /// This is a speculative cache allowance; it does not change the valid record format.
    pub fn take_complete_lines_with_pending_limit(
        &mut self,
        pending_limit: usize,
    ) -> (Vec<TranscriptRecord>, Option<String>) {
        self.take_complete_lines_bounded(pending_limit, None)
    }

    /// Read a captured prefix without chasing a concurrently growing transcript.
    pub fn take_complete_lines_through(
        &mut self,
        end: u64,
    ) -> (Vec<TranscriptRecord>, Option<String>) {
        self.take_complete_lines_bounded(usize::MAX, Some(end))
    }

    /// Every complete record in this captured prefix has been consumed. An
    /// unterminated append is settled too: rereading it cannot yield a record
    /// until a later capture includes its newline.
    pub fn prefix_is_settled(&self, end: u64) -> bool {
        self.committed_position >= end
            || (self.committed_position == self.position
                && self.horizon <= self.position
                && self.discovery_length == end
                && self.discovery_cursor <= self.position)
    }

    fn take_complete_lines_bounded(
        &mut self,
        pending_limit: usize,
        end: Option<u64>,
    ) -> (Vec<TranscriptRecord>, Option<String>) {
        if self.corrupt {
            return (Vec::new(), None);
        }
        let mut file = match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(&self.path)
        {
            Ok(file) => file,
            Err(error) => {
                self.corrupt = true;
                return (
                    Vec::new(),
                    Some(format!(
                        "stored chat history {} stopped being readable: {error}",
                        self.path.display()
                    )),
                );
            }
        };
        let metadata = match file.metadata() {
            Ok(metadata)
                if metadata.is_file()
                    && metadata.uid() == unsafe { libc::geteuid() }
                    && metadata.dev() == self.device
                    && metadata.ino() == self.inode =>
            {
                metadata
            }
            Ok(_) => {
                self.corrupt = true;
                return (
                    Vec::new(),
                    Some(format!(
                        "stored chat history {} was replaced or stopped being an owned regular file",
                        self.path.display()
                    )),
                );
            }
            Err(error) => {
                self.corrupt = true;
                return (
                    Vec::new(),
                    Some(format!(
                        "stored chat history {} stopped being inspectable: {error}",
                        self.path.display()
                    )),
                );
            }
        };
        #[cfg(any(test, feature = "test-support"))]
        {
            self.poll_read_requests = 0;
        }
        if metadata.len() < self.position {
            self.corrupt = true;
            self.pending.clear();
            return (
                Vec::new(),
                Some(format!(
                    "stored chat history {} was truncated through a committed record",
                    self.path.display()
                )),
            );
        }
        let mut remaining = MAX_CHAT_TAIL_READ_BYTES_PER_POLL;
        if self.horizon <= self.position {
            if let Err(error) = self.discover_horizon(
                &mut file,
                end.map_or(metadata.len(), |end| end.min(metadata.len())),
                &mut remaining,
            ) {
                self.corrupt = true;
                return (
                    Vec::new(),
                    Some(format!(
                        "stored chat history {} stopped being readable: {error}",
                        self.path.display()
                    )),
                );
            }
        }
        let mut records = Vec::new();
        let mut chunk = [0_u8; 64 * 1024];
        let mut consumed = 0;
        loop {
            while records.len() < MAX_CHAT_TAIL_RECORDS_PER_POLL {
                let Some(relative_newline) = self.pending[self.search_offset..]
                    .iter()
                    .position(|byte| *byte == b'\n')
                else {
                    self.search_offset = self.pending.len();
                    break;
                };
                let newline = self.search_offset + relative_newline;
                match serde_json::from_slice::<TranscriptRecord>(&self.pending[consumed..newline]) {
                    Ok(record) => {
                        records.push(record);
                        if self.header_limit.take().is_some() {
                            self.discovery_length = 0;
                        }
                    }
                    Err(error) => {
                        self.corrupt = true;
                        self.pending.clear();
                        self.search_offset = 0;
                        return (records, Some(format!("stored chat history {} is corrupted ({error}); later entries are not shown", self.path.display())));
                    }
                }
                consumed = newline + 1;
                self.search_offset = consumed;
            }
            if records.len() == MAX_CHAT_TAIL_RECORDS_PER_POLL || remaining == 0 {
                break;
            }
            let requested = remaining
                .min(chunk.len())
                .min(pending_limit.saturating_sub(self.pending.len().saturating_sub(consumed)))
                .min(
                    usize::try_from(self.horizon.saturating_sub(self.position))
                        .unwrap_or(usize::MAX),
                );
            if requested == 0 {
                break;
            }
            if self.pending.try_reserve(requested).is_err() {
                break;
            }
            match self.read_slice(
                &mut file,
                self.position,
                &mut chunk[..requested],
                &mut remaining,
            ) {
                Ok(0) => break,
                Ok(read) => {
                    self.position += read as u64;
                    self.pending.extend_from_slice(&chunk[..read]);
                }
                Err(error) => {
                    self.corrupt = true;
                    self.pending.clear();
                    return (
                        records,
                        Some(format!(
                            "stored chat history {} stopped being readable: {error}",
                            self.path.display()
                        )),
                    );
                }
            }
        }
        if consumed > 0 {
            self.pending.drain(..consumed);
            self.committed_position += consumed as u64;
            self.search_offset = self.search_offset.saturating_sub(consumed);
        }
        if self.pending.capacity() > 128 * 1024 && self.pending.len() < 64 * 1024 {
            let _ = try_compact_bytes(&mut self.pending, 64 * 1024);
        }
        (records, None)
    }

    /// Find the last newline boundary before reading into pending; recorder rollback never crosses
    /// a newline.
    fn discover_horizon(
        &mut self,
        file: &mut std::fs::File,
        length: u64,
        remaining: &mut usize,
    ) -> io::Result<()> {
        // Discovering the identity does not walk an arbitrarily long broken
        // header. Later records have no content-size limit.
        let end = self
            .header_limit
            .map_or(length, |limit| length.min((limit + 1) as u64));
        if end <= self.position {
            // Record the EOF observation so reconciliation reaches quiescence even when
            // header_limit caps end.
            self.discovery_length = length;
            self.discovery_cursor = self.position;
            return Ok(());
        }
        if self.discovery_length != length || self.discovery_cursor <= self.position {
            self.discovery_length = length;
            self.discovery_cursor = end;
        }
        let mut last = [0_u8; 1];
        if self.read_slice(file, end - 1, &mut last, remaining)? == 1 && last[0] == b'\n' {
            self.horizon = end;
            self.discovery_cursor = self.position;
            return Ok(());
        }
        let mut chunk = [0_u8; 64 * 1024];
        while *remaining > 0 && self.discovery_cursor > self.position {
            let count = (*remaining)
                .min(chunk.len())
                .min(usize::try_from(self.discovery_cursor - self.position).unwrap_or(usize::MAX));
            let start = self.discovery_cursor - count as u64;
            let read = self.read_slice(file, start, &mut chunk[..count], remaining)?;
            if read != count {
                // Short read means a failed append rolled back while scanning; reset discovery to
                // rescan next poll.
                self.discovery_length = 0;
                self.discovery_cursor = self.position;
                return Ok(());
            }
            if let Some(newline) = chunk[..read].iter().rposition(|byte| *byte == b'\n') {
                self.horizon = start + newline as u64 + 1;
                self.discovery_cursor = self.position;
                return Ok(());
            }
            self.discovery_cursor = start;
        }
        if self
            .header_limit
            .is_some_and(|limit| self.discovery_cursor == 0 && end >= limit as u64)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("no complete identity within {MAX_CHAT_LOG_HEADER_BYTES} bytes"),
            ));
        }
        Ok(())
    }

    fn read_slice(
        &mut self,
        file: &mut std::fs::File,
        at: u64,
        bytes: &mut [u8],
        remaining: &mut usize,
    ) -> io::Result<usize> {
        debug_assert!(bytes.len() <= *remaining);
        *remaining -= bytes.len();
        #[cfg(any(test, feature = "test-support"))]
        {
            self.read_requests += bytes.len();
            self.poll_read_requests += bytes.len();
        }
        self.progress = self.progress.wrapping_add(1);
        file.seek(io::SeekFrom::Start(at))?;
        file.read(bytes)
    }

    pub fn bound_initial_header(&mut self) {
        self.header_limit = Some(MAX_CHAT_LOG_HEADER_BYTES);
    }

    pub fn progress_stamp(&self) -> u64 {
        self.progress
    }

    /// Release cached committed bytes without consuming them. A later poll
    /// collects them again from the last accepted record.
    pub fn defer_pending(&mut self) {
        self.position = self.committed_position;
        self.pending = Vec::new();
        self.horizon = self.position;
        self.discovery_length = 0;
        self.discovery_cursor = self.position;
        self.search_offset = 0;
    }

    pub fn has_immediate_work(&self) -> Result<bool> {
        if self.corrupt {
            return Ok(false);
        }
        if self.search_offset < self.pending.len()
            || self.position < self.horizon
            || self.discovery_cursor > self.position
        {
            return Ok(true);
        }
        let metadata = fs::metadata(&self.path)
            .with_context(|| format!("inspect chat log {}", self.path.display()))?;
        Ok(metadata.len() != self.discovery_length)
    }

    /// How much of the log this reader has never seen. A tail that stopped
    /// reading reports none: nothing after a corrupt line is going to be
    /// consumed however far behind the position stands.
    pub fn unread_bytes(&self) -> Result<u64> {
        if self.corrupt {
            return Ok(0);
        }
        let metadata = fs::metadata(&self.path)
            .with_context(|| format!("inspect chat log {}", self.path.display()))?;
        Ok(metadata.len().saturating_sub(self.position))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests_prelude::*;

    #[test]
    fn a_consumed_initial_header_reaches_a_quiet_horizon_and_notices_later_appends() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("quiet.jsonl");
        let header = test_created_record("00000000000000000000000000000001", 1);
        let mut encoded = serde_json::to_vec(&header).unwrap();
        encoded.push(b'\n');
        seeddesk_atomic_file::write(&path, encoded).unwrap();
        let mut tail = TranscriptTail::open(&path).unwrap();
        tail.bound_initial_header();
        assert_eq!(tail.take_complete_lines(), (vec![header], None));
        assert_eq!(tail.take_complete_lines(), (Vec::new(), None));
        assert!(!tail.has_immediate_work().unwrap());

        let later = TranscriptRecord::System {
            text: "later committed context".into(),
            at_unix_ms: None,
        };
        let encoded = serde_json::to_vec(&later).unwrap();
        let mut writer = OpenOptions::new().append(true).open(&path).unwrap();
        writer.write_all(&encoded).unwrap();
        assert!(tail.has_immediate_work().unwrap());
        assert_eq!(tail.take_complete_lines(), (Vec::new(), None));
        assert!(!tail.has_immediate_work().unwrap());
        assert!(tail.pending.is_empty());
        writer.write_all(b"\n").unwrap();
        assert!(tail.has_immediate_work().unwrap());
        assert_eq!(tail.take_complete_lines(), (vec![later], None));
        assert!(!tail.has_immediate_work().unwrap());
    }

    #[test]
    fn large_committed_records_are_collected_once_with_bounded_linear_reads() {
        let measure = |copies| {
            let directory = tempfile::tempdir().unwrap();
            let path = directory.path().join("large.jsonl");
            seeddesk_atomic_file::write(&path, b"").unwrap();
            let record = TranscriptRecord::System {
                text: "\0\n\t\r".repeat(copies),
                at_unix_ms: None,
            };
            let mut encoded = serde_json::to_vec(&record).unwrap();
            encoded.push(b'\n');
            let mut writer = OpenOptions::new().append(true).open(&path).unwrap();
            let mut tail = TranscriptTail::open(&path).unwrap();
            let mut delivered = Vec::new();
            for slice in encoded.chunks(MAX_CHAT_TAIL_READ_BYTES_PER_POLL) {
                writer.write_all(slice).unwrap();
                let (records, problem) = tail.take_complete_lines();
                assert!(problem.is_none(), "{problem:?}");
                assert!(tail.poll_read_requests <= MAX_CHAT_TAIL_READ_BYTES_PER_POLL);
                delivered.extend(records);
            }
            while tail.has_immediate_work().unwrap() {
                let (records, problem) = tail.take_complete_lines();
                assert!(problem.is_none(), "{problem:?}");
                assert!(tail.poll_read_requests <= MAX_CHAT_TAIL_READ_BYTES_PER_POLL);
                delivered.extend(records);
            }
            assert_eq!(delivered, [record]);
            assert!(tail.pending.is_empty());
            assert!(tail.read_requests <= 3 * encoded.len());
            tail.read_requests
        };
        let smaller = measure(1_200_000); // More than twelve MiB after escaping.
        let larger = measure(2_400_000);
        assert!(larger <= smaller * 2 + MAX_CHAT_TAIL_READ_BYTES_PER_POLL);
    }

    #[test]
    fn rollback_reuse_at_the_same_length_never_adopts_speculative_bytes() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("same-length.jsonl");
        let good = serde_json::to_vec(&TranscriptRecord::System {
            text: "accepted".into(),
            at_unix_ms: None,
        })
        .unwrap();
        seeddesk_atomic_file::write(&path, vec![b'x'; good.len() + 2]).unwrap();
        let mut tail = TranscriptTail::open(&path).unwrap();
        assert!(tail.take_complete_lines().0.is_empty());
        assert!(tail.pending.is_empty());
        let mut writer = OpenOptions::new().write(true).open(&path).unwrap();
        writer.write_all(&good).unwrap();
        writer.write_all(b"\nx").unwrap();
        let (records, problem) = tail.take_complete_lines();
        assert!(problem.is_none());
        assert_eq!(records.len(), 1);
        writer.set_len(0).unwrap();
        let (_, problem) = tail.take_complete_lines();
        assert!(problem
            .unwrap()
            .contains("truncated through a committed record"));
    }

    #[test]
    fn a_second_store_reader_tails_only_complete_lines() {
        let (_temporary, store) = test_chat_store();
        let uuid = "00000000000000000000000000000001";
        let mut chat = chat();
        chat.recorder = Some(
            store
                .create_recorder(&test_created_record(uuid, 1))
                .unwrap(),
        );
        chat.push_user_message("hello");

        let path = store.log_path(uuid);
        let mut log = open_chat_log(&path).unwrap().unwrap();
        assert_eq!(log.messages, chat.messages);

        chat.append_assistant_delta("item-1", "part one");
        let (records, problem) = log.tail.take_complete_lines();
        assert!(problem.is_none());
        for record in &records {
            apply_transcript_record(&mut log.messages, record);
        }
        assert_eq!(log.messages, chat.messages);

        // A torn append stays pending until its newline arrives.
        let mut file = OpenOptions::new().append(true).open(&path).unwrap();
        file.write_all(br#"{"kind":"delta","item":"item-1","#)
            .unwrap();
        let (records, problem) = log.tail.take_complete_lines();
        assert!(records.is_empty() && problem.is_none());
        file.write_all(b"\"text\":\" and two\"}\n").unwrap();
        let (records, problem) = log.tail.take_complete_lines();
        assert!(problem.is_none());
        assert_eq!(records.len(), 1);
        for record in &records {
            apply_transcript_record(&mut log.messages, record);
        }
        assert_eq!(
            log.messages.last().unwrap().text,
            "part one and two",
            "both windows converge on the same streamed text"
        );

        // Corruption is reported once, and nothing after it is consumed.
        file.write_all(b"not json\n").unwrap();
        file.write_all(b"{\"kind\":\"user\",\"text\":\"after\"}\n")
            .unwrap();
        let (records, problem) = log.tail.take_complete_lines();
        assert!(records.is_empty());
        assert!(problem.unwrap().contains("corrupted"));
        let (records, problem) = log.tail.take_complete_lines();
        assert!(records.is_empty() && problem.is_none());
    }

    #[test]
    fn failed_or_declined_byte_compaction_preserves_pending_data() {
        let mut pending = Vec::with_capacity(64);
        pending.extend_from_slice(b"partial record");
        let old_capacity = pending.capacity();

        assert!(!try_compact_bytes(&mut pending, 3));
        assert_eq!(pending, b"partial record");
        assert_eq!(pending.capacity(), old_capacity);

        assert!(!try_compact_bytes(&mut pending, usize::MAX));
        assert_eq!(pending, b"partial record");
        assert_eq!(pending.capacity(), old_capacity);
        pending.extend_from_slice(b" continues");
        assert_eq!(pending, b"partial record continues");
    }
    #[test]
    fn transcript_tails_do_not_hold_one_descriptor_per_durable_chat() {
        let directory = tempfile::tempdir().unwrap();
        let mut tails = Vec::new();
        let mut chat_logs = BTreeSet::new();
        for index in 0..512 {
            let path = directory.path().join(format!("{index}.jsonl"));
            seeddesk_atomic_file::write(&path, b"{}\n").unwrap();
            let metadata = fs::metadata(&path).unwrap();
            chat_logs.insert((metadata.dev(), metadata.ino()));
            tails.push(TranscriptTail::open(&path).unwrap());
        }
        // Parallel tests share this process's descriptor table. Count only
        // descriptors for these logs so unrelated sockets and files cannot
        // move a process-wide before/after total while this test is running.
        let held_chat_logs = fs::read_dir("/proc/self/fd")
            .unwrap()
            .filter_map(Result::ok)
            .filter_map(|entry| fs::metadata(entry.path()).ok())
            .filter(|metadata| chat_logs.contains(&(metadata.dev(), metadata.ino())))
            .count();
        assert!(
            held_chat_logs <= 8,
            "{held_chat_logs} descriptors still name one of the 512 chat logs"
        );
        assert_eq!(tails.len(), 512);
    }

    #[test]
    fn transcript_tail_budget_pressure_rewinds_without_losing_or_corrupting_a_partial_record() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("chat.jsonl");
        let record = serde_json::to_vec(&TranscriptRecord::System {
            text: "界🦀".repeat(32_768),
            at_unix_ms: Some(7),
        })
        .unwrap();
        seeddesk_atomic_file::write(&path, &record).unwrap();
        let mut tail = TranscriptTail::open(&path).unwrap();
        let (records, problem) = tail.take_complete_lines_with_pending_limit(4_096);
        assert!(records.is_empty());
        assert!(problem.is_none());
        assert!(
            tail.pending.is_empty(),
            "an unterminated record is never collected"
        );
        assert!(!tail.corrupt, "budget pressure is not malformed input");

        tail.defer_pending();
        assert!(tail.pending.is_empty());
        assert_eq!(tail.position, tail.committed_position);
        OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(b"\n")
            .unwrap();
        let mut restored = Vec::new();
        while restored.is_empty() {
            let (records, problem) = tail.take_complete_lines();
            assert!(problem.is_none(), "{problem:?}");
            restored.extend(records);
        }
        assert_eq!(
            restored,
            [TranscriptRecord::System {
                text: "界🦀".repeat(32_768),
                at_unix_ms: Some(7),
            }]
        );
    }

    #[test]
    fn transcript_tail_recovers_when_a_partial_append_is_rolled_back_and_reused() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("rollback.jsonl");
        let first = serde_json::to_string(&TranscriptRecord::System {
            text: "first".to_owned(),
            at_unix_ms: None,
        })
        .unwrap();
        seeddesk_atomic_file::write(&path, format!("{first}\n{{\"kind\":\"sys")).unwrap();
        let committed = u64::try_from(first.len() + 1).unwrap();
        let mut tail = TranscriptTail::open(&path).unwrap();
        let (records, problem) = tail.take_complete_lines();
        assert!(problem.is_none());
        assert_eq!(records.len(), 1);
        assert!(
            tail.pending.is_empty(),
            "speculative rollback bytes stay on disk"
        );

        OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_len(committed)
            .unwrap();
        let retry = serde_json::to_string(&TranscriptRecord::System {
            text: "valid retry after rollback".to_owned(),
            at_unix_ms: None,
        })
        .unwrap();
        OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(format!("{retry}\n").as_bytes())
            .unwrap();
        let (records, problem) = tail.take_complete_lines();
        assert!(problem.is_none(), "{problem:?}");
        assert!(matches!(
            records.as_slice(),
            [TranscriptRecord::System { text, .. }] if text == "valid retry after rollback"
        ));
    }
}
