//! Where Notepad's tabs live between one window and the next.
//!
//! Every tab a user ever opened is one record in a store below the session
//! home, together with the text it currently holds. A running window *claims*
//! the records it shows by holding a lock the kernel drops when the process
//! ends, however it ends. That is the whole multi-window rule:
//!
//! - a starting window adopts every open record nobody is holding, oldest
//!   first, so tabs come back in the order they were made;
//! - a second window therefore never shows the tabs of the first;
//! - closing a window releases its claim and leaves its records open, so the
//!   next window picks them all up again;
//! - closing a *tab* is what actually removes a record, and a local file that
//!   was never saved by hand takes its stored text with it.

#[path = "disposal.rs"]
mod disposal;
pub use disposal::{DisposalAccess, DisposalReceipt, DisposalToken};

use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use seeddesk_app_storage::lock::{HeldLock, LockPurpose};
use seeddesk_app_storage::saved::{Document, Format, Saved, Why};
use serde::{Deserialize, Serialize};

use crate::document::{hash_bytes, LineEnding};

pub type Result<T> = std::result::Result<T, crate::messages::Notice>;

#[derive(Debug, PartialEq, Eq)]
pub struct Content {
    pub text: String,
    pub damaged: bool,
}

impl std::ops::Deref for Content {
    type Target = str;
    fn deref(&self) -> &str {
        &self.text
    }
}

const SCHEMA: u32 = 3;

/// The largest record list Notepad reads. Every tab ever opened is a few
/// hundred bytes in it; this is far past any number of them anybody keeps,
/// and a stop for a file that is not Notepad's at all.
const MAX_STATE_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Backing {
    File {
        #[serde(with = "seeddesk_app_storage::saved::unix_path")]
        path: PathBuf,
    },
    /// A file of Notepad's own, kept in the store. It survives a restart from
    /// the moment it is made; saving it by hand is what makes it survive its
    /// own tab being closed.
    Local { name: Option<String>, saved: bool },
}

impl Backing {
    pub const fn is_local(&self) -> bool {
        matches!(self, Self::Local { .. })
    }

    /// True only for hand-saved local files; disk-backed and scratch local tabs delete their stored
    /// text when closed.
    pub const fn survives_close(&self) -> bool {
        matches!(self, Self::Local { saved: true, .. })
    }
}

/// What a file on disk looked like the last time Notepad read or wrote it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiskSignature {
    pub len: u64,
    pub modified_nanos: u64,
    pub hash: u64,
    #[serde(default)]
    pub object: Option<FileVersion>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileVersion {
    pub device: u64,
    pub inode: u64,
    pub changed: (i64, i64),
}
impl FileVersion {
    pub fn of(metadata: &std::fs::Metadata) -> Self {
        use std::os::unix::fs::MetadataExt;
        Self {
            device: metadata.dev(),
            inode: metadata.ino(),
            changed: (metadata.ctime(), metadata.ctime_nsec()),
        }
    }
}

impl DiskSignature {
    pub fn of(bytes: &[u8], modified: Option<SystemTime>) -> Self {
        Self {
            len: bytes.len() as u64,
            modified_nanos: modified.map_or(0, system_time_nanos),
            hash: hash_bytes(bytes),
            object: None,
        }
    }

    pub fn of_metadata(bytes: &[u8], metadata: &std::fs::Metadata) -> Self {
        Self {
            object: Some(FileVersion::of(metadata)),
            ..Self::of(bytes, metadata.modified().ok())
        }
    }

    pub fn matches_file(self, metadata: &std::fs::Metadata) -> bool {
        self.object.map_or_else(
            || {
                self.matches_metadata(
                    metadata.len(),
                    metadata.modified().ok().map_or(0, system_time_nanos),
                )
            },
            |known| {
                known == FileVersion::of(metadata)
                    && self.matches_metadata(
                        metadata.len(),
                        metadata.modified().ok().map_or(0, system_time_nanos),
                    )
            },
        )
    }

    /// Whether the cheap half of the comparison already says the file moved.
    /// A file whose length and timestamp both match is not read again.
    pub const fn matches_metadata(self, len: u64, modified_nanos: u64) -> bool {
        self.len == len && self.modified_nanos == modified_nanos
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub id: String,
    /// Creation order, which is the order tabs come back in.
    pub sequence: u64,
    /// Whether this record is a tab at all. A saved local file whose tab was
    /// closed stays in the store with `open` false and waits to be reopened.
    pub open: bool,
    pub backing: Backing,
    /// Whether the text differs from the copy on disk. Only file-backed tabs
    /// can differ: a local file's stored text *is* the file.
    #[serde(default)]
    pub modified: bool,
    #[serde(default)]
    pub line_ending: StoredLineEnding,
    #[serde(default)]
    pub encoding: crate::representation::Encoding,
    #[serde(default)]
    pub disk: Option<DiskSignature>,
    /// Retained after damaged storage or an unreadable cache. Never silently
    /// present a reconstructed file binding as an ordinary saved note.
    #[serde(default)]
    pub recovered: bool,
}

impl Record {
    pub fn name(&self) -> String {
        match &self.backing {
            Backing::File { path } => path.file_name().map_or_else(
                || path.display().to_string(),
                |name| name.to_string_lossy().into_owned(),
            ),
            Backing::Local {
                name: Some(name), ..
            } => name.clone(),
            Backing::Local { name: None, .. } => crate::messages::text("Untitled").to_owned(),
        }
    }

    pub fn title(&self) -> String {
        let title = self.name();
        if self.recovered {
            crate::messages::format("Recovered after a problem: {title}", &[("title", &title)])
        } else {
            title
        }
    }

    pub fn sync_document(
        &mut self,
        document: &crate::document::Document,
        disk: Option<DiskSignature>,
        modified: bool,
    ) {
        self.disk = disk;
        self.modified = modified;
        self.line_ending = document.line_ending().into();
        self.encoding = document.encoding();
    }

    pub fn subtitle(&self) -> String {
        if self.recovered {
            return crate::messages::text(
                "Recovered text; review it before choosing where to save it",
            )
            .to_owned();
        }
        match &self.backing {
            Backing::File { path } => path.display().to_string(),
            Backing::Local { saved: true, .. } => crate::messages::text("Notepad file").to_owned(),
            Backing::Local { saved: false, .. } => {
                crate::messages::text("Notepad file, not saved yet").to_owned()
            }
        }
    }
}

/// How much of a note's first words names it.
const NAME_FROM_TEXT: usize = 48;

/// What to call a note nobody named: the start of its first line with anything on it.
pub fn name_from<'a>(mut lines: impl Iterator<Item = &'a str>) -> Option<String> {
    lines
        .find(|line| !line.trim().is_empty())
        .map(|line| line.trim().chars().take(NAME_FROM_TEXT).collect())
}

/// The line ending as the store writes it, which keeps the document module
/// free of serialization.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StoredLineEnding {
    #[default]
    Lf,
    Crlf,
}

impl From<LineEnding> for StoredLineEnding {
    fn from(ending: LineEnding) -> Self {
        match ending {
            LineEnding::Lf => Self::Lf,
            LineEnding::CrLf => Self::Crlf,
        }
    }
}

impl From<StoredLineEnding> for LineEnding {
    fn from(ending: StoredLineEnding) -> Self {
        match ending {
            StoredLineEnding::Lf => Self::Lf,
            StoredLineEnding::Crlf => Self::CrLf,
        }
    }
}

/// One document in the atomic comparison recovery file. Text is normalized;
/// its file line endings and unsaved state are retained separately.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecoveryText {
    pub text: String,
    pub ending: StoredLineEnding,
    #[serde(default)]
    pub encoding: crate::representation::Encoding,
    pub modified: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum RecoveryState {
    Ordinary {
        document: RecoveryText,
    },
    Comparing {
        left: RecoveryText,
        right: RecoveryText,
        right_disk: DiskSignature,
    },
}

/// A single authoritative state, including resolution markers. A marker is
/// removed only after the ordinary content and record have both caught up.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Recovery {
    pub record: Record,
    pub view: RecoveryState,
}

impl Saved for Recovery {
    const FORMAT: Format = Format::versioned("schema", 2, 0).owner_only().synced();
    fn settled(self) -> std::result::Result<Self, String> {
        if !is_safe_id(&self.record.id) {
            return Err(
                crate::messages::text("This comparison has an invalid tab name").to_owned(),
            );
        }
        Ok(self)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct State {
    #[serde(default)]
    next_sequence: u64,
    #[serde(default)]
    documents: Vec<Record>,
    /// Whether windows draw long lines broken to fit. This belongs to Notepad
    /// rather than to any one tab, so it is kept beside them rather than in
    /// them.
    #[serde(default)]
    wrap: bool,
    /// Logical deletion is committed before unlinking bytes. A restart must
    /// finish it, rather than mistake those bytes for an orphaned note.
    #[serde(default)]
    deleted: BTreeSet<String>,
}

impl Saved for State {
    const FORMAT: Format = Format::versioned("schema", SCHEMA, MAX_STATE_BYTES)
        .owner_only()
        .synced();

    fn settled(mut self) -> std::result::Result<Self, String> {
        // Record identifiers become file names, so a hand-edited one that
        // could name somewhere else is dropped rather than followed.
        self.documents.retain(|record| is_safe_id(&record.id));
        self.deleted.retain(|id| is_safe_id(id));
        Ok(self)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Claim {
    documents: Vec<String>,
    /// Integrity for interrupted in-place writes, not authentication. A partial
    /// write can otherwise leave valid JSON containing a hybrid list of IDs.
    checksum: u64,
}

impl Claim {
    fn new(documents: Vec<String>) -> Result<Self> {
        let encoded = serde_json::to_vec(&documents).map_err(|error| error.to_string())?;
        Ok(Self {
            documents,
            checksum: hash_bytes(&encoded),
        })
    }

    fn decode(bytes: &[u8]) -> Result<Self> {
        let claim: Self = serde_json::from_slice(bytes).map_err(|error| crate::messages::detail(
            "A live window's note reservation could not be read. Its notes have not been taken over.", &[], error.to_string(),
        ))?;
        let expected = Self::new(claim.documents.clone())?.checksum;
        if claim.checksum != expected {
            return Err(crate::messages::notice("A live window's note reservation has an incomplete update. Its notes have not been taken over.", &[]));
        }
        Ok(claim)
    }
}

pub struct Store {
    root: PathBuf,
    memory: Option<std::sync::Arc<std::sync::Mutex<Memory>>>,
    /// The claim file, held open and locked for as long as this window lives.
    /// Dropping it — including by dying — is what releases the tabs.
    claim: Option<std::sync::Arc<HeldLock>>,
    claim_path: PathBuf,
    /// The records this window shows, in tab order.
    mine: Vec<String>,
    recovered: usize,
    #[cfg(test)]
    pub(super) content_failure: Option<crate::messages::Notice>,
    /// The free space a test states for the store's folders. Tests never
    /// measure the real disk: without a stated reading no reading is taken,
    /// as for a filesystem that cannot be measured.
    #[cfg(test)]
    pub(super) free_space: Option<seeddesk_app_storage::free_space::Reading>,
    #[cfg(test)]
    pub(super) state_failure: Option<crate::messages::Notice>,
}

#[derive(Clone)]
pub struct SaveClaim {
    _claim: Option<std::sync::Arc<HeldLock>>,
}

/// The claim as seen from a window whose store lives on its own worker. It
/// keeps nothing alive by itself, so releasing the store is never held up by
/// the window remembering it; a save or a deletion holds it while it runs.
#[derive(Clone)]
pub struct WeakClaim(Option<std::sync::Weak<HeldLock>>);

impl WeakClaim {
    pub fn save_claim(&self) -> SaveClaim {
        SaveClaim {
            _claim: self.0.as_ref().and_then(std::sync::Weak::upgrade),
        }
    }

    pub fn disposal_access(&self, reader: &Store, mine: Vec<String>) -> DisposalAccess {
        let mut store = reader.reader();
        store.claim = self.0.as_ref().and_then(std::sync::Weak::upgrade);
        store.disposal_access_for(mine)
    }
}

#[derive(Default)]
struct Memory {
    state: State,
    content: std::collections::BTreeMap<String, String>,
    recovery: std::collections::BTreeMap<String, Recovery>,
}

impl Store {
    fn with_parts(
        root: PathBuf,
        memory: Option<std::sync::Arc<std::sync::Mutex<Memory>>>,
        claim: Option<std::sync::Arc<HeldLock>>,
        claim_path: PathBuf,
    ) -> Self {
        Self {
            root,
            memory,
            claim,
            claim_path,
            mine: Vec::new(),
            recovered: 0,
            #[cfg(test)]
            content_failure: None,
            #[cfg(test)]
            free_space: None,
            #[cfg(test)]
            state_failure: None,
        }
    }

    /// Owner windows never open the permanent store or write tab state to disk.
    pub fn unkept() -> Self {
        Self::with_parts(
            PathBuf::new(),
            Some(Default::default()),
            None,
            PathBuf::new(),
        )
    }

    pub fn is_unkept(&self) -> bool {
        self.memory.is_some()
    }

    fn lock(&self) -> Result<Option<HeldLock>> {
        if self.is_unkept() {
            Ok(None)
        } else {
            lock_state(&self.root).map(Some)
        }
    }
    #[cfg(test)]
    pub fn save_claim(&self) -> SaveClaim {
        SaveClaim {
            _claim: self.claim.clone(),
        }
    }

    pub fn weak_claim(&self) -> WeakClaim {
        WeakClaim(self.claim.as_ref().map(std::sync::Arc::downgrade))
    }
    #[cfg(test)]
    pub fn save_order_for_test(
        &self,
    ) -> Result<seeddesk_app_documents::document::save_order::Service> {
        use seeddesk_app_documents::document::save_order::{Owner, Service};
        if self.is_unkept() {
            return Ok(Service::script_for_test().0);
        }
        Ok(Service::from_owner(Owner::open(
            &self.root.join("test-save-order"),
        )?))
    }

    pub fn open_default() -> Result<Self> {
        Self::open(default_root()?)
    }

    pub fn open(root: PathBuf) -> Result<Self> {
        // Tab text and records are the person's private drafts, whatever the
        // umask or the modes of the directories above. Only this app's own
        // root and its declared children become private; nothing above it.
        private_directory(&root, true)?;
        for child in ["content", "claims", "comparison"] {
            private_directory(&root.join(child), false)?;
        }
        // Creating and locking the claim happens under the store's lock, or a
        // window starting at the same moment could read the file after it
        // appeared but before it was locked and take it for an abandoned one.
        let guard = lock_state(&root)?;
        let claims = root.join("claims");
        let mut error = crate::messages::notice("no claim file could be taken", &[]);
        for attempt in 0..MAX_CLAIM_ATTEMPTS {
            let claim_path = claims.join(format!("{}-{attempt}.json", std::process::id()));
            match take_claim(&claim_path) {
                Ok(claim) => {
                    drop(guard);
                    return Ok(Self::with_parts(
                        root,
                        None,
                        Some(std::sync::Arc::new(claim)),
                        claim_path,
                    ));
                }
                Err(refusal) => error = refusal,
            }
        }
        drop(guard);
        Err(error)
    }

    /// Take over every open record no live window is holding, oldest first.
    /// A store with nothing to adopt hands back one fresh local file, because
    /// a window with no tab at all can do nothing.
    pub fn adopt(&mut self) -> Result<Vec<Record>> {
        if self.is_unkept() {
            return Ok(Vec::new());
        }
        let guard = self.lock()?;
        let (mut state, loaded_cleanly) = self.read_state_for_adoption()?;
        let loaded = loaded_cleanly.then(|| state.clone());
        self.finish_deletions(&mut state)?;
        let claimed = self.claimed_elsewhere()?;
        self.recovered = self.recover_orphans(&mut state, &claimed)?;
        let mut adopted: Vec<Record> = state
            .documents
            .iter()
            .filter(|record| record.open && !claimed.contains(&record.id))
            .cloned()
            .collect();
        adopted.sort_by_key(|record| record.sequence);
        if adopted.is_empty() {
            let record = self.new_local_record(&mut state)?;
            self.write_content(&record.id, "")?;
            state.documents.push(record.clone());
            adopted.push(record);
        }
        self.mine = adopted.iter().map(|record| record.id.clone()).collect();
        if loaded.as_ref() != Some(&state) {
            self.write_state(&state)?;
        }
        self.write_claim()?;
        drop(guard);
        Ok(adopted)
    }

    /// Keep this window's tab order without changing another window's ranks.
    pub fn reorder(&mut self, ids: &[String]) -> Result<()> {
        if ids.len() != self.mine.len()
            || ids.iter().any(|id| !self.mine.contains(id))
            || ids.iter().enumerate().any(|(i, id)| ids[..i].contains(id))
        {
            return Err(crate::messages::notice(
                "The tabs changed while they were being moved",
                &[],
            ));
        }
        let _guard = self.lock()?;
        let mut state = self.read_state()?;
        let mut ranks: Vec<_> = state
            .documents
            .iter()
            .filter(|r| ids.contains(&r.id))
            .map(|r| r.sequence)
            .collect();
        ranks.sort_unstable();
        if ranks.len() != ids.len() {
            return Err(crate::messages::notice(
                "A moved tab could not be found",
                &[],
            ));
        }
        for (id, rank) in ids.iter().zip(ranks) {
            state
                .documents
                .iter_mut()
                .find(|r| &r.id == id)
                .unwrap()
                .sequence = rank;
        }
        self.write_state(&state)?;
        self.mine = ids.to_vec();
        self.write_claim()
    }

    /// The saved local files that no window has open — Notepad's own library.
    #[cfg(test)]
    pub fn library(&self) -> Result<Vec<Record>> {
        self.library_reader()
            .read()
            .map_err(|failure| failure.reason)
    }

    /// Read-only access to the library for a worker: it takes no claim and
    /// owns no record, so reading it can never change what a window holds.
    pub fn library_reader(&self) -> LibraryReader {
        LibraryReader {
            root: self.root.clone(),
            memory: self.memory.clone(),
        }
    }

    pub fn create_local(&mut self) -> Result<Record> {
        let guard = self.lock()?;
        let mut state = self.read_state()?;
        let record = self.new_local_record(&mut state)?;
        state.documents.push(record.clone());
        self.mine.push(record.id.clone());
        self.write_state(&state)?;
        self.write_claim()?;
        drop(guard);
        self.write_content(&record.id, "")?;
        Ok(record)
    }

    pub fn open_file(
        &mut self,
        path: &Path,
        signature: DiskSignature,
        ending: LineEnding,
        encoding: crate::representation::Encoding,
        text: &str,
    ) -> Result<(Record, Option<crate::messages::Notice>)> {
        let guard = self.lock()?;
        let mut state = self.read_state()?;
        let sequence = self.allocate_sequence(&mut state)?;
        let record = Record {
            id: format!("d-{sequence:06}"),
            sequence,
            open: true,
            backing: Backing::File {
                path: path.to_path_buf(),
            },
            modified: false,
            line_ending: ending.into(),
            encoding,
            disk: Some(signature),
            recovered: false,
        };
        // The text reaches disk before the list can mention it. Even when
        // storage fails the window may show the file; its claim reserves the
        // ID, but the list must not restore an unprotected tab after a crash.
        // A readable file is never refused because only its protection failed.
        let mut complaint = self.write_content(&record.id, text).err();
        self.mine.push(record.id.clone());
        self.write_claim()?;
        if complaint.is_none() {
            state.documents.push(record.clone());
            complaint = self.write_state(&state).err();
        }
        drop(guard);
        Ok((record, complaint))
    }

    /// Reopen a saved local file from the library as this window's last tab.
    pub fn reopen(&mut self, id: &str) -> Result<Record> {
        let guard = self.lock()?;
        let mut state = self.read_state()?;
        let sequence = self.allocate_sequence(&mut state)?;
        let Some(record) = state.documents.iter_mut().find(|record| record.id == id) else {
            return Err(crate::messages::notice(
                "that Notepad file is no longer in the store",
                &[],
            ));
        };
        if record.open {
            return Err(crate::messages::notice(
                "that Notepad file is already open in a window",
                &[],
            ));
        }
        record.open = true;
        record.sequence = sequence;
        let record = record.clone();
        self.mine.push(record.id.clone());
        self.write_state(&state)?;
        self.write_claim()?;
        drop(guard);
        Ok(record)
    }

    pub fn update(&mut self, record: &Record) -> Result<()> {
        let guard = self.lock()?;
        let mut state = self.read_state()?;
        if let Some(stored) = state
            .documents
            .iter_mut()
            .find(|stored| stored.id == record.id)
        {
            let sequence = stored.sequence;
            *stored = record.clone();
            stored.sequence = sequence;
            stored.open = true;
        } else {
            state.documents.push(record.clone());
        }
        self.write_state(&state)?;
        drop(guard);
        Ok(())
    }

    /// Close one tab: disk files and unsaved local files leave the store (unsaved local files also
    /// delete their stored text), while hand-saved local files remain closed in the library.
    pub fn close(&mut self, record: &Record) -> Result<()> {
        self.close_with_discard(record, false)
    }

    /// The person explicitly confirmed discarding this draft. Unlike an
    /// ordinary close, this may remove retained damaged bytes.
    pub fn discard(&mut self, record: &Record) -> Result<()> {
        self.close_with_discard(record, true)
    }

    fn close_with_discard(&mut self, record: &Record, discard_requested: bool) -> Result<()> {
        if !discard_requested {
            self.read_recovery(&record.id)?;
        }
        let protected = match self.read_content(&record.id) {
            Err(_) => true,
            Ok(Some(content)) => content.damaged,
            Ok(None) => false,
        };
        let discard = (discard_requested && record.recovered)
            || (!record.backing.survives_close() && (discard_requested || !protected));
        let guard = self.lock()?;
        let mut state = self.read_state()?;
        if discard {
            state.documents.retain(|stored| stored.id != record.id);
            state.deleted.insert(record.id.clone());
        } else if let Some(stored) = state
            .documents
            .iter_mut()
            .find(|stored| stored.id == record.id)
        {
            stored.open = false;
            stored.modified = false;
            if protected {
                let mut original = stored.clone();
                original.recovered = false;
                let name = original.title();
                stored.backing = Backing::Local {
                    name: Some(name),
                    saved: false,
                };
                stored.recovered = true;
            }
        }
        self.mine.retain(|id| id != &record.id);
        self.write_state(&state)?;
        self.write_claim()?;
        if discard {
            self.finish_deletions(&mut state)?;
            self.write_state(&state)?;
        }
        drop(guard);
        Ok(())
    }

    /// Called with the record-list lock. The persisted tombstone remains
    /// authoritative until both directory removals are durable.
    fn finish_deletions(&self, state: &mut State) -> Result<()> {
        if state.deleted.is_empty() {
            return Ok(());
        }
        for id in &state.deleted {
            if let Some(memory) = &self.memory {
                let mut memory = memory.lock().unwrap();
                memory.content.remove(id);
                memory.recovery.remove(id);
            } else {
                remove_file_if_present(&self.root.join("comparison").join(format!("{id}.json")))?;
                remove_file_if_present(&self.content_path(id))?;
            }
        }
        if self.memory.is_none() {
            for name in ["comparison", "content"] {
                File::open(self.root.join(name))?.sync_all()?;
            }
        }
        state
            .documents
            .retain(|record| !state.deleted.contains(&record.id));
        state.deleted.clear();
        Ok(())
    }

    /// Retire only the current window's claim after confirmed disposal. The
    /// deleted state/content must never be reconstructed by this bookkeeping.
    pub fn forget_disposed_claim(&mut self, id: &str) -> Result<()> {
        let _guard = self.lock()?;
        self.mine.retain(|mine| mine != id);
        self.write_claim()
    }

    /// Whether long lines are drawn broken to fit the window. A window asks
    /// once, when it starts, so the setting the user left is the one they get
    /// back.
    pub fn wrap(&self) -> bool {
        let guard = self.lock().ok();
        let wrap = self.read_state().is_ok_and(|state| state.wrap);
        drop(guard);
        wrap
    }

    pub fn set_wrap(&self, wrap: bool) -> Result<()> {
        let guard = self.lock()?;
        let mut state = self.read_state()?;
        state.wrap = wrap;
        let written = self.write_state(&state);
        drop(guard);
        written
    }

    /// Store the text of one tab. This is what makes a tab survive a restart,
    /// so it happens while the user types rather than only when they save.
    pub fn write_content(&self, id: &str, text: &str) -> Result<()> {
        if let Some(memory) = &self.memory {
            memory
                .lock()
                .unwrap()
                .content
                .insert(id.into(), text.into());
            return Ok(());
        }
        #[cfg(test)]
        if let Some(error) = &self.content_failure {
            return Err(error.clone());
        }
        if self
            .read_content(id)
            .map_err(|error| {
                crate::messages::context(
                    "cannot store this tab's text: {error}",
                    &[],
                    "error",
                    error,
                    "This tab's text could not be stored.",
                )
            })?
            .is_some_and(|content| content.damaged)
        {
            return Err(crate::messages::notice(
                "This note has damaged text. Save it as a new note to keep the original bytes.",
                &[],
            ));
        }
        if !self.holds(&self.content_path(id), text.len() as u64) {
            return Err(crate::messages::notice(
                "There is not enough free space to keep a copy of this tab's text.",
                &[],
            ));
        }
        // The stage is private before any text reaches it, and so is the
        // replacement, even over a copy an earlier version left readable.
        seeddesk_app_storage::saved::write_whole(
            &self.content_path(id),
            text.as_bytes(),
            Format::unversioned(0).owner_only().synced(),
        )
        .map_err(|error| {
            crate::messages::notice_arg(
                "cannot store this tab's text: {error}",
                "error",
                error,
                "This tab's text could not be stored.",
            )
        })
    }

    /// Only a missing file means absence. Damaged UTF-8 is readable, but
    /// its replacement text must never be written over the original bytes.
    pub fn read_content(&self, id: &str) -> Result<Option<Content>> {
        if let Some(memory) = &self.memory {
            return Ok(memory.lock().unwrap().content.get(id).map(|text| Content {
                text: text.clone(),
                damaged: false,
            }));
        }
        let path = self.content_path(id);
        let unreadable = |error: Why| {
            crate::messages::notice_arg(
                "Can't read this note: {error}",
                "error",
                error,
                "This note could not be read.",
            )
        };
        let Some(file) = seeddesk_app_storage::saved::open_regular(&path).map_err(unreadable)?
        else {
            return Ok(None);
        };
        make_private(&file);
        let bytes = seeddesk_app_storage::saved::read_regular_file(file).map_err(unreadable)?;
        let damaged = std::str::from_utf8(&bytes).is_err();
        Ok(Some(Content {
            text: String::from_utf8_lossy(&bytes).into_owned(),
            damaged,
        }))
    }

    fn recovery(&self, id: &str) -> Result<Document<Recovery>> {
        if !is_safe_id(id) {
            return Err(crate::messages::notice(
                "This comparison has an invalid tab name",
                &[],
            ));
        }
        Ok(Document::in_directory(
            self.root.join("comparison"),
            &format!("{id}.json"),
        ))
    }

    pub fn read_recovery(&self, id: &str) -> Result<Option<Recovery>> {
        if let Some(memory) = &self.memory {
            return Ok(memory.lock().unwrap().recovery.get(id).cloned());
        }
        let saved = self.recovery(id)?.load().map_err(|error| {
            crate::messages::notice_arg(
                "Cannot read comparison recovery: {error}. Its original file is kept.",
                "error",
                error,
                "The comparison recovery could not be read. Its original file is kept.",
            )
        })?;
        if saved.as_ref().is_some_and(|saved| saved.record.id != id) {
            return Err(crate::messages::notice(
                "This comparison recovery belongs to another tab. Its original file is kept.",
                &[],
            ));
        }
        Ok(saved)
    }

    pub fn write_recovery(&self, saved: &Recovery) -> Result<()> {
        if let Some(memory) = &self.memory {
            memory
                .lock()
                .unwrap()
                .recovery
                .insert(saved.record.id.clone(), saved.clone());
            return Ok(());
        }
        let path = self.recovery(&saved.record.id)?.path().to_owned();
        if !self.holds(&path, crate::app::encoded_len(saved)) {
            return Err(crate::messages::notice(
                "There is not enough free space to keep this tab's comparison.",
                &[],
            ));
        }
        // Saved::save can set unreadable data aside. Recovery instead refuses
        // to replace it: a newer or damaged snapshot must remain authoritative.
        self.read_recovery(&saved.record.id)?;
        self.recovery(&saved.record.id)?
            .save(saved)
            .map_err(|error| {
                crate::messages::notice_arg(
                    "Cannot store comparison recovery: {error}",
                    "error",
                    error,
                    "The comparison recovery could not be stored.",
                )
            })
    }

    pub fn remove_recovery(&self, id: &str) -> Result<()> {
        if let Some(memory) = &self.memory {
            memory.lock().unwrap().recovery.remove(id);
            return Ok(());
        }
        if self.read_recovery(id)?.is_none() {
            return Ok(());
        }
        let directory = self.root.join("comparison");
        remove_file_if_present(&directory.join(format!("{id}.json")))?;
        // Do not let a power loss resurrect an older authoritative snapshot
        // after newer ordinary content and its record have been synced.
        seeddesk_atomic_file::sync_directory(&directory)?;
        Ok(())
    }

    pub fn recovered_notes(&self) -> usize {
        self.recovered
    }

    fn note_ids(&self) -> Result<BTreeSet<String>> {
        if let Some(memory) = &self.memory {
            return Ok(memory.lock().unwrap().content.keys().cloned().collect());
        }
        let mut ids = BTreeSet::new();
        let list_error = |e: std::io::Error| {
            crate::messages::notice_arg(
                "Cannot list notes: {e}",
                "e",
                e,
                "The notes could not be listed.",
            )
        };
        for (directory, suffix) in [("content", ".txt"), ("comparison", ".json")] {
            for entry in fs::read_dir(self.root.join(directory)).map_err(list_error)? {
                let entry = entry.map_err(list_error)?;
                let name = entry.file_name();
                if let Some(id) = name.to_str().and_then(|name| name.strip_suffix(suffix)) {
                    if is_safe_id(id) {
                        ids.insert(id.to_owned());
                    }
                }
            }
        }
        Ok(ids)
    }

    // Called under the store lock. Failure to inspect any source of IDs is
    // a refusal, never permission to guess an unused name.
    fn allocate_sequence(&self, state: &mut State) -> Result<u64> {
        let mut used = state.next_sequence;
        let ids = self
            .note_ids()?
            .into_iter()
            .chain(self.claimed_elsewhere()?)
            .chain(self.mine.iter().cloned())
            .chain(state.documents.iter().map(|r| r.id.clone()));
        for id in ids {
            if let Some(number) = id.strip_prefix("d-").and_then(|n| n.parse::<u64>().ok()) {
                used = used.max(number);
            } else if id.starts_with("d-") && id[2..].bytes().all(|b| b.is_ascii_digit()) {
                return Err(crate::messages::notice(
                    "Cannot create a tab: a retained note's number is too large",
                    &[],
                ));
            }
        }
        used = used.max(
            state
                .documents
                .iter()
                .map(|r| r.sequence)
                .max()
                .unwrap_or(0),
        );
        let sequence = used.checked_add(1).ok_or_else(|| {
            crate::messages::notice("Cannot create a tab: no unused note number remains", &[])
        })?;
        state.next_sequence = sequence;
        Ok(sequence)
    }

    fn new_local_record(&self, state: &mut State) -> Result<Record> {
        Ok(new_local_record(self.allocate_sequence(state)?))
    }

    fn recover_orphans(&self, state: &mut State, claimed: &BTreeSet<String>) -> Result<usize> {
        let mut recovered = 0;
        for id in self.note_ids()? {
            if state.deleted.contains(&id)
                || state.documents.iter().any(|r| r.id == id)
                || claimed.contains(&id)
                || self.mine.contains(&id)
            {
                continue;
            }
            let name = self
                .read_content(&id)
                .ok()
                .flatten()
                .and_then(|content| name_from(content.text.lines()))
                .unwrap_or_else(|| {
                    crate::messages::format("Recovered note {id}", &[("id", &(id).to_string())])
                });
            let sequence = self.allocate_sequence(state)?;
            state.documents.push(Record {
                id,
                sequence,
                open: false,
                backing: Backing::Local {
                    name: Some(name),
                    saved: true,
                },
                modified: false,
                line_ending: StoredLineEnding::Lf,
                encoding: Default::default(),
                disk: None,
                recovered: true,
            });
            recovered += 1;
        }
        Ok(recovered)
    }

    /// Release this window's claim. Its records stay open and unheld, so the
    /// next window takes all of them.
    pub fn release(&mut self) {
        let Some(claim) = &self.claim else {
            self.mine.clear();
            return;
        };
        if std::sync::Arc::strong_count(claim) > 1 {
            return;
        }
        let guard = self.lock().ok();
        let _ = remove_file_if_present(&self.claim_path);
        drop(guard);
        self.mine.clear();
    }

    /// Checks via one `statvfs` on the nearest existing ancestor of `path` whether `needed` bytes
    /// fit; unmeasurable filesystems are not judged.
    fn holds(&self, path: &Path, needed: u64) -> bool {
        #[cfg(test)]
        let reading = {
            let _ = path;
            self.free_space
        };
        #[cfg(not(test))]
        let reading = path
            .ancestors()
            .skip(1)
            .find(|folder| folder.is_dir())
            .and_then(|folder| seeddesk_app_storage::free_space::Reading::at(folder).ok());
        reading.is_none_or(|reading| reading.holds(needed))
    }

    fn content_path(&self, id: &str) -> PathBuf {
        self.root.join("content").join(format!("{id}.txt"))
    }

    fn state(&self) -> Document<State> {
        Document::in_directory(&self.root, "state.json")
    }

    fn read_state(&self) -> Result<State> {
        if let Some(memory) = &self.memory {
            return Ok(memory.lock().unwrap().state.clone());
        }
        self.state()
            .load()
            .map(Option::unwrap_or_default)
            .map_err(|error| {
                crate::messages::detail(
                    "Notepad's tab records could not be read. They are kept unchanged.",
                    &[],
                    error.to_string(),
                )
            })
    }

    /// Reads the record list for adoption and reports whether it came from a
    /// clean saved file on disk (false when missing or recovered from damaged
    /// data, in which case adoption must persist the resulting state).
    fn read_state_for_adoption(&self) -> Result<(State, bool)> {
        if let Some(memory) = &self.memory {
            return Ok((memory.lock().unwrap().state.clone(), true));
        }
        match self.state().load() {
            Ok(Some(state)) => Ok((state, true)),
            Ok(None) => Ok((State::default(), false)),
            Err(unreadable) if unreadable.is_newer() => Err(crate::messages::detail(
                "Notepad's tab records were written by a newer Notepad. They are kept unchanged; use the newer Notepad to open them.",
                &[], unreadable.to_string(),
            )),
            Err(unreadable) if matches!(unreadable.why(), Why::Unopenable(_) | Why::NotRegular | Why::NoMemory | Why::NeedsMemory(_) | Why::TooLarge { .. }) => Err(unreadable.to_string().into()),
            // This is the only recovery entry point. adopt() preserves the
            // original list through Document::save's set-aside behavior and
            // recover_orphans marks every reconstructed item explicitly.
            Err(_) => Ok((State::default(), false)),
        }
    }

    fn write_state(&self, state: &State) -> Result<()> {
        if let Some(memory) = &self.memory {
            memory.lock().unwrap().state = state.clone();
            return Ok(());
        }
        #[cfg(test)]
        if let Some(error) = &self.state_failure {
            return Err(error.clone());
        }
        self.state().save(state).map_err(|error| {
            crate::messages::detail(
                "The tab records could not be stored.",
                &[],
                format!("{}\n{}", error.path().display(), error.detail()),
            )
        })
    }

    fn write_claim(&mut self) -> Result<()> {
        let Some(held) = &self.claim else {
            return Ok(());
        };
        let claim = Claim::new(self.mine.clone())?;
        let claim_write_err = |error: &dyn std::fmt::Display| {
            crate::messages::notice_arg(
                "cannot write this window's claim: {error}",
                "error",
                error,
                "This window's reservation could not be written.",
            )
        };
        let encoded = serde_json::to_vec(&claim).map_err(|error| claim_write_err(&error))?;
        overwrite_file(held.file(), &encoded).map_err(|error| claim_write_err(&error))
    }

    /// Every record another live window holds, with dead windows' claims
    /// cleaned up on the way past. A claim nobody locks belongs to a process
    /// that is gone, whether it exited or was killed.
    fn claimed_elsewhere(&self) -> Result<BTreeSet<String>> {
        if self.is_unkept() {
            return Ok(BTreeSet::new());
        }
        let directory = self.root.join("claims");
        let mut claimed = BTreeSet::new();
        let entries = fs::read_dir(&directory).map_err(|error| {
            crate::messages::path_error(
                "cannot read {path}: {error}",
                &directory,
                error,
                "cannot read this file.",
            )
        })?;
        let inspect_err = |e: std::io::Error| {
            crate::messages::notice_arg(
                "Cannot inspect live note claims: {e}",
                "e",
                e,
                "The live note reservations could not be inspected.",
            )
        };
        let read_err = |e: std::io::Error| {
            crate::messages::notice_arg(
                "Cannot read live note claims: {e}",
                "e",
                e,
                "The live note reservations could not be read.",
            )
        };
        for entry in entries {
            let entry = entry.map_err(inspect_err)?;
            let path = entry.path();
            if path == self.claim_path {
                continue;
            }
            let kind = entry.file_type().map_err(inspect_err)?;
            if !kind.is_file() {
                return Err(crate::messages::notice(
                    "Cannot inspect live note claims: a claim is not a regular file",
                    &[],
                ));
            }
            let mut file = File::open(&path).map_err(read_err)?;
            if let Ok(_nobody) = HeldLock::try_exclusive_data_for(
                file.try_clone().map_err(|e| e.to_string())?,
                STALE_CLAIM_PROBE,
            )
            .map_err(|e| {
                crate::messages::notice_arg(
                    "Cannot check live note claims: {e}",
                    "e",
                    e,
                    "The live note reservations could not be checked.",
                )
            })? {
                drop(remove_file_if_present(&path));
                continue;
            }
            let mut text = String::new();
            file.read_to_string(&mut text).map_err(read_err)?;

            let claim = Claim::decode(text.as_bytes())?;
            claimed.extend(claim.documents);
        }
        Ok(claimed)
    }
}

/// One tab's crash protection, written in the order recovery depends on: a
/// comparison or authoritative snapshot first, then the ordinary text, then
/// its record, and only then the snapshot's marker is removed.
#[derive(Clone, Debug)]
pub struct Protection {
    pub id: String,
    pub recovery: Option<Recovery>,
    pub content: Option<std::sync::Arc<str>>,
    pub record: Option<Record>,
    pub remove_recovery: bool,
}

/// Which steps of a [`Protection`] reached the store. The first failure
/// stops the rest, so a later step never claims what an earlier one lacks.
#[derive(Clone, Debug, Default)]
pub struct Protected {
    pub recovery: bool,
    pub content: bool,
    pub record: bool,
    pub removed: bool,
    pub failure: Option<crate::messages::Notice>,
}

impl Store {
    pub fn protect(&mut self, protection: &Protection) -> Protected {
        let mut done = Protected::default();
        let failed = |done: &mut Protected, error| {
            done.failure = Some(error);
            done.clone()
        };
        if let Some(saved) = &protection.recovery {
            if let Err(error) = self.write_recovery(saved) {
                return failed(&mut done, error);
            }
            done.recovery = true;
        }
        if let Some(text) = &protection.content {
            if let Err(error) = self.write_content(&protection.id, text) {
                return failed(&mut done, error);
            }
            done.content = true;
        }
        if let Some(record) = &protection.record {
            if let Err(error) = self.update(record) {
                return failed(&mut done, error);
            }
            done.record = true;
        }
        if protection.remove_recovery {
            if let Err(error) = self.remove_recovery(&protection.id) {
                return failed(&mut done, error);
            }
            done.removed = true;
        }
        done
    }

    /// Returns a tab-less store clone (same root and claim) for lock-free worker reads of text and
    /// comparisons; all mutations go through the store's own worker.
    pub fn reader(&self) -> Self {
        Self::with_parts(
            self.root.clone(),
            self.memory.clone(),
            None,
            self.claim_path.clone(),
        )
    }
}

/// Notepad's own library, read without a claim. Reading waits on the store's
/// lock and storage, so it runs on a worker, never on a window.
#[derive(Clone)]
pub struct LibraryReader {
    root: PathBuf,
    memory: Option<std::sync::Arc<std::sync::Mutex<Memory>>>,
}

/// Why the library could not be read. A lasting refusal stays until something
/// outside Notepad changes, so nothing retries it by itself; a person's Retry
/// still reads again.
#[derive(Clone, Debug)]
pub struct LibraryFailure {
    pub reason: crate::messages::Notice,
    pub lasting: bool,
}

impl LibraryReader {
    /// Returns closed saved local files sorted by title; errors if the lock or record list cannot
    /// be read, is damaged, or was written by a newer Notepad.
    pub fn read(&self) -> std::result::Result<Vec<Record>, LibraryFailure> {
        let state = match &self.memory {
            Some(memory) => memory.lock().unwrap().state.clone(),
            None => self.read_kept()?,
        };
        let mut library: Vec<Record> = state
            .documents
            .into_iter()
            .filter(|record| !record.open && record.backing.is_local())
            .collect();
        library.sort_by(|left, right| {
            left.title()
                .to_lowercase()
                .cmp(&right.title().to_lowercase())
        });
        Ok(library)
    }

    fn read_kept(&self) -> std::result::Result<State, LibraryFailure> {
        let path = self.root.join("state.lock");
        let held =
            open_private_rw(&path).and_then(|file| HeldLock::exclusive_for(file, RECORD_LIST));
        let _guard = held.map_err(|error| LibraryFailure {
            lasting: error.kind() == std::io::ErrorKind::PermissionDenied,
            reason: crate::messages::path_error(
                "cannot lock {path}: {error}",
                &path,
                error,
                "cannot lock this file.",
            ),
        })?;
        // Never treat an unreadable `state.json` as empty: only transient storage/memory errors may
        // pass on their own, while damaged or newer-version lists stay lasting failures without
        // auto-retry.
        Document::<State>::in_directory(&self.root, "state.json")
            .load()
            .map(Option::unwrap_or_default)
            .map_err(|unreadable| LibraryFailure {
                lasting: !matches!(unreadable.why(), Why::Unopenable(_) | Why::NoMemory),
                reason: unreadable.to_string().into(),
            })
    }
}

/// Claim files are named after the process and a number, so two windows in
/// one process — which is what the tests are — hold two different claims.
const MAX_CLAIM_ATTEMPTS: u32 = 64;

fn open_private_rw(path: &Path) -> std::io::Result<File> {
    OpenOptions::new()
        .mode(0o600)
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)
}

fn overwrite_file(mut file: &File, bytes: &[u8]) -> std::io::Result<()> {
    file.seek(SeekFrom::Start(0))?;
    file.write_all(bytes)?;
    file.set_len(bytes.len() as u64)?;
    file.flush()
}

/// Open one claim file and hold it locked. A file already locked belongs to a
/// live window, and the caller tries the next name.
fn take_claim(path: &Path) -> Result<HeldLock> {
    let claim = open_private_rw(path).map_err(|error| {
        crate::messages::path_error(
            "cannot claim tabs in {path}: {error}",
            path,
            error,
            "The tabs could not be reserved.",
        )
    })?;
    let claim = match HeldLock::try_exclusive_data_for(claim, WINDOW_CLAIM) {
        Ok(Ok(claim)) => claim,
        Ok(Err(_held)) => {
            return Err(crate::messages::notice_arg(
                "{path} is held by a live window",
                "path",
                path.display(),
                "The file is held by a live window.",
            ))
        }
        Err(error) => {
            return Err(crate::messages::path_error(
                "cannot lock {path}: {error}",
                path,
                error,
                "cannot lock this file.",
            ))
        }
    };
    // Publish a valid empty claim before the store lock can be released.
    // A failed live update is never confused with an uninitialized window.
    let encoded =
        serde_json::to_vec(&Claim::new(Vec::new())?).map_err(|error| error.to_string())?;
    overwrite_file(claim.file(), &encoded).map_err(|error| {
        crate::messages::detail(
            "This window's reservation could not be initialized.",
            &[],
            error.to_string(),
        )
    })?;
    Ok(claim)
}

const RECORD_LIST: LockPurpose = LockPurpose::named("notepad_record_list");
/// What a live window's claim file is locked for; the file itself carries
/// the window's claimed tab list, so the lock preserves its semantic bytes.
const WINDOW_CLAIM: LockPurpose = LockPurpose::named("notepad_window_claim");
/// What a window probes another claim file for before reclaiming a dead
/// window's tabs; the file carries semantic tab data, so probing preserves it.
const STALE_CLAIM_PROBE: LockPurpose = LockPurpose::named("notepad_stale_claim_probe");

/// Takes the exclusive state lock so concurrent startups cannot adopt the same tab; unlike
/// `state.lock`, claim files use a typed data lease without writing lock records over the tab list.
fn lock_state(root: &Path) -> Result<HeldLock> {
    let path = root.join("state.lock");
    let file = open_private_rw(&path).map_err(|error| {
        crate::messages::path_error(
            "cannot open {path}: {error}",
            &path,
            error,
            "cannot open this file.",
        )
    })?;
    HeldLock::exclusive_for(file, RECORD_LIST).map_err(|error| {
        crate::messages::path_error(
            "cannot lock {path}: {error}",
            &path,
            error,
            "cannot lock this file.",
        )
    })
}

fn new_local_record(sequence: u64) -> Record {
    Record {
        id: format!("d-{sequence:06}"),
        sequence,
        open: true,
        backing: Backing::Local {
            name: None,
            saved: false,
        },
        modified: false,
        line_ending: StoredLineEnding::Lf,
        encoding: Default::default(),
        disk: None,
        recovered: false,
    }
}

/// Record identifiers become file names, so nothing else may ever be one.
fn is_safe_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

/// Root may be a user symlink; children must be real directories so mode changes never follow
/// links.
fn private_directory(path: &Path, root: bool) -> Result<()> {
    let refused = |error: std::io::Error| {
        crate::messages::path_error(
            "cannot make {path} private: {error}",
            path,
            error,
            "Notepad's tab storage could not be made private. Nothing in it was changed.",
        )
    };
    if !root && fs::symlink_metadata(path).is_ok_and(|found| !found.is_dir()) {
        return Err(refused(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "not a directory",
        )));
    }
    seeddesk_app_storage::saved::make_directory(path, Format::unversioned(0).owner_only())
        .map_err(|error| refused(std::io::Error::other(error.detail().to_owned())))
}

/// Tightens permissions on files left readable by older versions via the already-open descriptor
/// (defense in depth behind the private directory); failure leaves the file readable and unchanged.
fn make_private(file: &File) {
    use std::os::unix::fs::PermissionsExt;
    if let Ok(found) = file.metadata() {
        if found.permissions().mode() & 0o077 != 0 {
            let _ = file.set_permissions(fs::Permissions::from_mode(0o600));
        }
    }
}

fn remove_file_if_present(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(crate::messages::path_error(
            "cannot remove {path}: {error}",
            path,
            error,
            "cannot remove this file.",
        )),
    }
}

pub const DIRECTORY: &str = "seeddesk-notepad";

pub fn default_root() -> Result<PathBuf> {
    seeddesk_app_storage::homes::Home::Data
        .app_directory(DIRECTORY)
        .ok_or_else(|| {
            crate::messages::notice("this session has no home directory to store tabs in", &[])
        })
}

/// One timestamp as whole nanoseconds since the epoch, saturating rather than
/// wrapping for a file dated past the year 2554.
pub fn system_time_nanos(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|since| u64::try_from(since.as_nanos()).ok())
        .unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::{Backing, DiskSignature, Record, Store, StoredLineEnding};
    use crate::document::hash_bytes;
    pub(super) use crate::test_support::{open_adopted_store, open_store, ScratchStore as Scratch};
    use std::path::PathBuf;

    fn store(scratch: &Scratch) -> Store {
        Store::open(scratch.root.clone()).expect("the scratch store opens")
    }

    #[test]
    fn owner_tabs_and_preferences_never_touch_the_persistent_store() {
        let (normal, scratch, original) = open_adopted_store("unkept-owner");
        normal
            .write_content(&original.id, "permanent note")
            .unwrap();
        let before = std::fs::read(scratch.root.join("state.json")).unwrap();
        let mut owner = Store::unkept();
        // A wrong backend selection would now change the ordinary store.
        owner.root = scratch.root.clone();
        assert!(owner.adopt().unwrap().is_empty());
        let tab = owner.create_local().unwrap();
        owner
            .write_content(&tab.id, "temporary comparison")
            .unwrap();
        owner.set_wrap(true).unwrap();
        owner.update(&tab).unwrap();
        assert_eq!(
            owner.read_content(&tab.id).unwrap().unwrap().text,
            "temporary comparison"
        );
        owner.close(&tab).unwrap();
        owner.release();
        drop(owner);
        assert_eq!(
            std::fs::read(scratch.root.join("state.json")).unwrap(),
            before
        );
        assert_eq!(
            normal.read_content(&original.id).unwrap().unwrap().text,
            "permanent note"
        );
        assert!(Store::unkept().adopt().unwrap().is_empty());
    }

    #[test]
    fn a_moved_tab_returns_in_its_saved_order() {
        let (mut first, scratch, one) = open_adopted_store("reordered-tabs");
        let two = first.create_local().unwrap();
        first.reorder(&[two.id.clone(), one.id.clone()]).unwrap();
        first.release();
        drop(first);
        let mut next = store(&scratch);
        let adopted = next.adopt().unwrap();
        assert_eq!(
            adopted.iter().map(|r| &r.id).collect::<Vec<_>>(),
            vec![&two.id, &one.id]
        );
    }

    #[test]
    fn a_first_window_starts_with_one_local_file() {
        let (mut store, _scratch) = open_store("first-window");
        let adopted = store.adopt().expect("adoption succeeds");
        assert_eq!(adopted.len(), 1);
        assert!(adopted[0].backing.is_local());
        assert_eq!(adopted[0].title(), "Untitled");
        assert!(!adopted[0].backing.survives_close());
    }

    #[test]
    fn a_second_window_never_shows_the_first_windows_tabs() {
        let (mut first, scratch) = open_store("second-window");
        let first_tabs = first.adopt().expect("the first window adopts");
        first.create_local().expect("a second tab");

        let mut second = store(&scratch);
        let second_tabs = second.adopt().expect("the second window adopts");
        assert_eq!(second_tabs.len(), 1, "it started on a fresh local file");
        assert!(
            second_tabs
                .iter()
                .all(|tab| !first_tabs.iter().any(|held| held.id == tab.id)),
            "the second window adopted a tab the first is showing"
        );
    }

    #[test]
    fn closing_a_window_leaves_every_tab_for_the_next_one() {
        let (mut first, scratch) = open_store("closing-a-window");
        let mut expected: Vec<String> = first
            .adopt()
            .expect("the first window adopts")
            .into_iter()
            .map(|record| record.id)
            .collect();
        expected.push(first.create_local().expect("a second tab").id);
        first.release();
        drop(first);

        let mut next = store(&scratch);
        let adopted = next.adopt().expect("the next window adopts");
        assert_eq!(
            adopted
                .iter()
                .map(|record| record.id.clone())
                .collect::<Vec<_>>(),
            expected,
            "the tabs came back, in the order they were made"
        );
    }

    #[test]
    fn a_window_that_died_without_releasing_still_frees_its_tabs() {
        let (mut first, scratch) = open_store("died-without-releasing");
        let held: Vec<String> = first
            .adopt()
            .expect("the first window adopts")
            .into_iter()
            .map(|record| record.id)
            .collect();
        // Dropping the store without releasing is what a killed process
        // leaves behind: the claim file stays, its lock does not.
        drop(first);

        let mut next = store(&scratch);
        let adopted: Vec<String> = next
            .adopt()
            .expect("the next window adopts")
            .into_iter()
            .map(|record| record.id)
            .collect();
        assert_eq!(adopted, held);
    }

    #[test]
    fn an_unsaved_local_file_takes_its_text_with_it_when_the_tab_closes() {
        let (mut store, scratch, record) = open_adopted_store("unsaved-local-close");
        store.write_content(&record.id, "scratch").expect("stored");
        assert_eq!(
            store.read_content(&record.id).unwrap().as_deref(),
            Some("scratch")
        );

        store.close(&record).expect("the tab closes");
        assert_eq!(store.read_content(&record.id).unwrap(), None);
        assert!(store.library().expect("a library").is_empty());
        let mut next = Store::open(scratch.root.clone()).expect("a later window");
        let adopted = next.adopt().expect("adoption");
        assert_ne!(adopted[0].id, record.id, "the closed tab did not come back");
    }

    #[test]
    fn a_saved_local_file_survives_its_tab_and_can_be_opened_again() {
        let (mut store, _scratch, mut record) = open_adopted_store("saved-local-close");
        store.write_content(&record.id, "keep me").expect("stored");
        record.backing = Backing::Local {
            name: Some("Shopping".to_owned()),
            saved: true,
        };
        store.update(&record).expect("the save is recorded");
        store.close(&record).expect("the tab closes");

        assert_eq!(
            store.read_content(&record.id).unwrap().as_deref(),
            Some("keep me")
        );
        let library = store.library().expect("a library");
        assert_eq!(library.len(), 1);
        assert_eq!(library[0].title(), "Shopping");

        let reopened = store.reopen(&record.id).expect("it opens again");
        assert!(reopened.open);
        assert!(store.library().expect("a library").is_empty());
        assert!(store.reopen(&record.id).is_err(), "and only once");
    }

    #[test]
    fn a_file_tab_remembers_its_path_and_what_the_file_looked_like() {
        let (mut store, scratch, _) = open_adopted_store("file-tab");
        let signature = DiskSignature::of(b"on disk", None);
        let record = store
            .open_file(
                &PathBuf::from("/tmp/notes.txt"),
                signature,
                crate::document::LineEnding::Lf,
                Default::default(),
                "on disk",
            )
            .expect("the file opens")
            .0;
        assert_eq!(record.title(), "notes.txt");
        assert_eq!(record.subtitle(), "/tmp/notes.txt");
        assert_eq!(record.disk, Some(signature));
        assert!(!record.backing.survives_close());

        store.release();
        drop(store);
        let mut next = Store::open(scratch.root.clone()).expect("a later window");
        let adopted = next.adopt().expect("adoption");
        assert_eq!(adopted.len(), 2, "both tabs came back");
        assert!(matches!(
            adopted[1].backing,
            Backing::File { ref path } if path == &PathBuf::from("/tmp/notes.txt")
        ));
    }

    #[test]
    fn a_signature_compares_cheaply_before_it_compares_by_content() {
        let signature = DiskSignature::of(b"abc", None);
        assert!(signature.matches_metadata(3, 0));
        assert!(!signature.matches_metadata(4, 0));
        assert!(!signature.matches_metadata(3, 1));
        assert_ne!(hash_bytes(b"abc"), hash_bytes(b"abd"));
        assert_eq!(hash_bytes(b""), 0xcbf2_9ce4_8422_2325);
    }

    #[test]
    fn a_damaged_store_starts_empty_rather_than_refusing_to_run() {
        let (mut store, scratch, _) = open_adopted_store("damaged-store");
        seeddesk_atomic_file::write(scratch.root.join("state.json"), b"{ not json")
            .expect("damage it");
        let adopted = store.adopt().expect("adoption still works");
        assert_eq!(adopted.len(), 1);
        assert!(adopted[0].backing.is_local());
        assert_eq!(
            std::fs::read(scratch.root.join("state.json.unreadable")).expect("set aside"),
            b"{ not json",
            "and the store nobody could read is kept beside the new one, never written over"
        );
    }

    #[test]
    fn a_record_describes_itself_for_the_tab_and_the_library() {
        let record = Record {
            id: "d-000001".to_owned(),
            sequence: 1,
            open: true,
            backing: Backing::Local {
                name: None,
                saved: false,
            },
            modified: false,
            line_ending: StoredLineEnding::Lf,
            encoding: Default::default(),
            disk: None,
            recovered: false,
        };
        assert_eq!(record.title(), "Untitled");
        assert_eq!(record.subtitle(), "Notepad file, not saved yet");
    }

    #[test]
    fn claim_locks_carry_typed_purposes_and_preserve_semantic_claim_bytes() {
        let (mut first, scratch) = open_store("claim-typed-purpose");
        let tabs = first.adopt().expect("first adopts");
        assert_eq!(
            first.claim.as_ref().and_then(|held| held.purpose()),
            Some(super::WINDOW_CLAIM)
        );
        let raw_before = std::fs::read(&first.claim_path).expect("claim bytes");
        assert_eq!(
            seeddesk_app_storage::lock::Acquisition::published(&first.claim_path),
            None,
            "the claim file holds semantic tab data rather than a lock acquisition record"
        );
        let decoded = super::Claim::decode(&raw_before).expect("valid semantic claim");
        assert_eq!(decoded.documents, vec![tabs[0].id.clone()]);

        let mut second = Store::open(scratch.root.clone()).expect("second window opens");
        let _ = second.adopt().expect("second adopts");
        assert_eq!(
            std::fs::read(&first.claim_path).expect("claim bytes after probe"),
            raw_before,
            "probing another live window's claim preserves its semantic bytes intact"
        );
    }

    #[test]
    fn adopting_unchanged_clean_state_does_not_rewrite_state_file() {
        use std::os::unix::fs::MetadataExt;

        let (mut first, scratch, record) = open_adopted_store("adopt-skip-rewrite");
        first.release();
        drop(first);

        let state_path = scratch.root.join("state.json");
        let inode_before = std::fs::metadata(&state_path).expect("state stat").ino();
        let bytes_before = std::fs::read(&state_path).expect("state bytes");

        let mut next = store(&scratch);
        next.state_failure = Some("unexpected state rewrite during clean adopt".into());
        let adopted = next
            .adopt()
            .expect("clean unchanged adoption skips writing state.json");
        assert_eq!(adopted.len(), 1);
        assert_eq!(adopted[0].id, record.id);
        assert_eq!(
            std::fs::metadata(&state_path).expect("state stat").ino(),
            inode_before,
            "state.json was not replaced on disk"
        );
        assert_eq!(
            std::fs::read(&state_path).expect("state bytes"),
            bytes_before
        );
        let claim = super::Claim::decode(&std::fs::read(&next.claim_path).expect("claim bytes"))
            .expect("claim written");
        assert_eq!(claim.documents, vec![record.id]);
    }

    #[test]
    fn adoption_still_writes_state_when_creating_recovering_or_cleaning_up() {
        let (mut fresh, scratch) = open_store("adopt-missing-writes");
        fresh.state_failure = Some("injected write failure".into());
        assert!(fresh.adopt().is_err());
        let (mut fresh_clean, scratch_clean) = open_store("adopt-missing-clean");
        fresh_clean.adopt().expect("creates initial state.json");
        assert!(scratch_clean.root.join("state.json").exists());
        drop(scratch);

        let (first, second_scratch, first_record) = open_adopted_store("adopt-second-window");
        let mut second_fail = store(&second_scratch);
        second_fail.state_failure = Some("injected write failure".into());
        assert!(second_fail.adopt().is_err());
        drop(second_fail);
        let (first_ok, second_scratch_ok, first_record_ok) =
            open_adopted_store("adopt-second-window-ok");
        let mut second = store(&second_scratch_ok);
        let second_tabs = second.adopt().expect("creates second tab");
        assert_ne!(second_tabs[0].id, first_record_ok.id);
        drop((first, first_record, first_ok, second));

        let (mut owner, orphan_scratch, _) = open_adopted_store("adopt-orphan-writes");
        owner.release();
        drop(owner);
        let orphan_path = orphan_scratch.root.join("content").join("d-000099.txt");
        seeddesk_atomic_file::write(&orphan_path, b"rescued note").expect("write orphan");
        let mut recover = store(&orphan_scratch);
        recover.state_failure = Some("injected write failure".into());
        assert!(recover.adopt().is_err());
        recover.state_failure = None;
        recover.adopt().expect("recovers orphan");
        assert_eq!(recover.recovered_notes(), 1);
        assert!(recover
            .read_state()
            .expect("state")
            .documents
            .iter()
            .any(|record| record.id == "d-000099"));
        drop(recover);

        let (mut del_owner, del_scratch, _) = open_adopted_store("adopt-deletion-writes");
        let mut state = del_owner.read_state().expect("state");
        state.deleted.insert("d-000099".to_owned());
        del_owner.write_state(&state).expect("persist tombstone");
        del_owner.release();
        drop(del_owner);

        let mut cleanup = store(&del_scratch);
        cleanup.state_failure = Some("injected write failure".into());
        assert!(cleanup.adopt().is_err());
        cleanup.state_failure = None;
        cleanup.adopt().expect("finishes deletion");
        assert!(cleanup.read_state().expect("state").deleted.is_empty());
    }
}

#[cfg(test)]
#[path = "store_recovery_tests.rs"]
mod recovery_tests;
