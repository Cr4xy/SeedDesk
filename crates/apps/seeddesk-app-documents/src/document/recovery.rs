//! Keeping a copy of unsaved work, and offering it back after a crash.
//!
//! While a document has changes nobody saved, its window writes a copy of it
//! now and then into the app's own state directory: once the person pauses,
//! and at least every little while when they never do ([`Autosave`]). Saving
//! the document, or answering **Don't save**, removes the copy. A window that
//! ends any other way — the app crashed, the session ended, the power went —
//! leaves it behind, and the next window of that app finds it and asks
//! whether to have it back ([`orphans`]).
//!
//! # Telling a crashed window's copy from a live one's
//!
//! Every copy lies beside a lock its window holds for as long as it lives
//! ([`Slot`]). A copy whose lock nobody holds belongs to a window that has
//! gone; one whose lock is held belongs to a window still open, perhaps in
//! another instance of the app, and is left alone. Taking the lock is also
//! what claims an abandoned copy, so two windows starting at once never both
//! offer the same one. The kernel lock is the only authority: nothing here
//! reads a process number and guesses.
//!
//! # One file per copy
//!
//! A copy is one file: a line describing it ([`Description`]) — what the
//! document was called, the file it came from, when the copy was written —
//! and then the app's own bytes, exactly as the app would read them. It is
//! written whole through [`saved::write_whole`], so a copy is never the new
//! description over the old bytes, and its description is a versioned
//! [`saved`] document, read and checked like any other.
//!
//! # Off the window's thread
//!
//! A copy is written by a thread of the document's own, so a large picture
//! being written never holds up a frame. The window hands it the bytes and
//! carries on. Only the latest pending state is written; superseded captures
//! are released. Closing a document closes its finite mailbox without waiting.
//! The process retains outstanding drains, and [`finish_drains`] waits for them
//! only after its windows are gone. [`Autosave::flush`] is for non-window callers.

use std::cell::RefCell;
use std::collections::{BTreeMap, VecDeque};
use std::ffi::OsStr;
use std::fs::{self, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::homes::Home;
use crate::lock::{HeldLock, LockPurpose};
use crate::saved::{self, Format, Saved};

/// The directory copies are kept in, inside the app's own state directory.
pub const DIRECTORY: &str = "unsaved";

const PURPOSE: LockPurpose = LockPurpose::named("unsaved_document_copy");

const LOCK: &str = "lock";
const COPY: &str = "copy";
/// What a lock file is called while it is being claimed, before any scan can
/// see it.
const CLAIMING: &str = "claiming";

/// Write a copy once the person has paused this long after a change.
pub const QUIET: Duration = Duration::from_secs(2);

/// And at least this often while they never pause.
pub const LONGEST: Duration = Duration::from_secs(30);

/// What a copy says about itself, ahead of the app's bytes.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Description {
    /// What the document was called in its window's title.
    pub name: String,
    /// The file it was opened from or last saved to, when it had one and its
    /// name is text.
    #[serde(default)]
    pub path: Option<String>,
    /// When the copy was written, in seconds since 1970.
    #[serde(default)]
    pub written: u64,
}

impl Saved for Description {
    const FORMAT: Format = Format::versioned("schema", 1, 64 * 1024)
        .preceded_by(b"SeedDesk unsaved document\n")
        .compact()
        .ending_with_newline();
}

impl Description {
    #[must_use]
    pub fn now(name: &str, path: Option<&Path>) -> Self {
        Self {
            name: name.to_owned(),
            path: path.and_then(Path::to_str).map(str::to_owned),
            written: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |since| since.as_secs()),
        }
    }

    #[must_use]
    pub fn path(&self) -> Option<PathBuf> {
        self.path.as_deref().map(PathBuf::from)
    }
}

/// Where the app whose state directory is called `directory` keeps its
/// copies, or nothing for a session with nowhere to keep them.
#[must_use]
pub fn directory_of_app(directory: &str) -> Option<PathBuf> {
    Home::State
        .app_directory(directory)
        .map(|directory| directory.join(DIRECTORY))
}

/// One document's place for its copy, held for as long as its window lives.
#[derive(Debug)]
pub struct Slot {
    directory: PathBuf,
    id: String,
    lock: Option<HeldLock>,
    holds_copy: bool,
}

impl Slot {
    /// Lock under a name scans ignore, then rename so scans never see an unlocked lock file.
    pub fn claim(directory: &Path) -> io::Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        saved::make_directory(directory, Description::FORMAT.owner_only())
            .map_err(|unwritable| io::Error::other(unwritable.to_string()))?;
        loop {
            let id = format!(
                "{:x}-{:x}-{:x}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_or(0, |since| since.as_nanos()),
                NEXT.fetch_add(1, Ordering::Relaxed)
            );
            let claiming = directory.join(format!("{id}.{CLAIMING}"));
            let file = match OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .open(&claiming)
            {
                Ok(file) => file,
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            };
            let lock = match HeldLock::try_exclusive_for(file, PURPOSE)? {
                Ok(lock) => lock,
                Err(_) => {
                    let _ = fs::remove_file(&claiming);
                    return Err(io::Error::other("a new lock file was already locked"));
                }
            };
            let slot = Self {
                directory: directory.to_owned(),
                id,
                lock: Some(lock),
                holds_copy: false,
            };
            if let Err(error) = fs::rename(&claiming, slot.file(LOCK)) {
                let _ = fs::remove_file(&claiming);
                return Err(error);
            }
            return Ok(slot);
        }
    }

    fn file(&self, ending: &str) -> PathBuf {
        self.directory.join(format!("{}.{ending}", self.id))
    }

    /// Write `bytes` with `description`, replacing any prior copy. Errors are user-facing sentences
    /// when encoding or writing fails.
    pub fn store(&mut self, description: &Description, bytes: &[u8]) -> Result<(), String> {
        self.write(description, bytes, Description::FORMAT.owner_only())
    }

    /// Like `Slot::store`, but fsynced before replacing the old copy so power loss after return
    /// leaves it intact; use on window close, not live edits. On error (including failed sync), the
    /// previous copy remains intact.
    pub fn store_synced(&mut self, description: &Description, bytes: &[u8]) -> Result<(), String> {
        self.write(
            description,
            bytes,
            Description::FORMAT.owner_only().synced(),
        )
    }

    fn write(
        &mut self,
        description: &Description,
        bytes: &[u8],
        format: Format,
    ) -> Result<(), String> {
        let mut whole = saved::to_bytes(description)?;
        whole.extend_from_slice(bytes);
        saved::write_whole(&self.file(COPY), &whole, format)
            .map_err(|unwritable| unwritable.to_string())?;
        self.holds_copy = true;
        Ok(())
    }

    /// Remove the copy, keeping the place for the next one.
    pub fn clear(&mut self) {
        if self.holds_copy {
            let _ = fs::remove_file(self.file(COPY));
            self.holds_copy = false;
        }
    }

    #[must_use]
    pub const fn holds_copy(&self) -> bool {
        self.holds_copy
    }
}

impl Drop for Slot {
    /// Leave the lock file when holding a copy so the next window can find and claim it.
    fn drop(&mut self) {
        if !self.holds_copy {
            let _ = fs::remove_file(self.file(LOCK));
        }
        drop(self.lock.take());
    }
}

/// Only storage ownership joins the retirement backlog. Descriptions and
/// document bytes remain on the caller and can be released immediately.
#[derive(Debug)]
struct Claim(Option<Slot>);

impl Claim {
    fn take(&mut self) -> Slot {
        self.0.take().expect("a recovery claim has one owner")
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        if let Some(slot) = self.0.take() {
            crate::owned_work::retire(slot);
        }
    }
}

/// One worker-owned operation: clear COPY before Slot drops its LOCK.
#[cfg(any(test, feature = "test-support"))]
type AfterClearHook = Box<dyn FnOnce(&Slot) + Send>;

struct Discard {
    slot: Slot,
    #[cfg(any(test, feature = "test-support"))]
    after_clear: Option<AfterClearHook>,
}

impl Discard {
    fn new(slot: Slot) -> Self {
        Self {
            slot,
            #[cfg(any(test, feature = "test-support"))]
            after_clear: None,
        }
    }
}

impl Drop for Discard {
    fn drop(&mut self) {
        self.slot.clear();
        #[cfg(any(test, feature = "test-support"))]
        if let Some(observe) = self.after_clear.take() {
            observe(&self.slot);
        }
    }
}

/// A copy a window that has gone left behind, claimed by this one.
#[derive(Debug)]
pub struct Orphan {
    slot: Claim,
    pub description: Description,
    pub bytes: Vec<u8>,
}

impl Orphan {
    /// Take the copy back: the document carries on with this place, so a
    /// second crash leaves it behind again.
    #[must_use]
    pub fn adopt(mut self) -> (Slot, Description, Vec<u8>) {
        (self.slot.take(), self.description, self.bytes)
    }

    pub fn discard(mut self) {
        crate::owned_work::retire(Discard::new(self.slot.take()));
    }

    /// Leave the copy where it is, for the next start to offer again.
    pub fn keep_for_later(self) {
        drop(self);
    }
}

/// A claimed copy whose payload has not been loaded.
#[derive(Debug)]
pub(super) struct Candidate {
    slot: Claim,
    pub description: Description,
}

impl Candidate {
    pub fn load(mut self) -> Result<Option<Orphan>, String> {
        // Loading runs on the reader. It owns the claim until an Orphan is
        // returned; stale or refused-to-start readers retire their Claim.
        let mut slot = self.slot.take();
        let copy = slot.file(COPY);
        let whole = saved::read_regular(&copy).map_err(|why| {
            format!(
                "Recovery copy {} {why}. It is kept for retry.",
                copy.display()
            )
        })?;
        let Some(whole) = whole else {
            slot.holds_copy = false;
            return Ok(None);
        };
        match read_copy(whole) {
            Some((description, bytes)) => Ok(Some(Orphan {
                slot: Claim(Some(slot)),
                description,
                bytes,
            })),
            None => Err(invalid_copy(&mut slot)?),
        }
    }
}

/// Every abandoned copy, oldest first, without a byte or document count cap.
/// The former byte-limit argument is retained for older apps. Windows use
/// `Flow::look_in` to scan on a worker and report unreadable copies.
#[must_use]
pub fn orphans(directory: &Path, _former_limit: u64) -> Vec<Orphan> {
    scan(directory)
        .orphans
        .into_iter()
        .filter_map(|candidate| candidate.load().ok().flatten())
        .collect()
}

#[derive(Debug, Default)]
pub struct Found {
    /// Every copy that could be read, oldest first, claimed by this window.
    pub orphans: Vec<Orphan>,
    /// Why the directory, or a copy in it, could not be read. Each such copy
    /// stays where it is for a later look.
    pub notices: Vec<String>,
}

/// [`orphans`], also saying what could not be read instead of passing over
/// it, so an empty answer means there was nothing to recover. It reads every
/// copy whole: call it off the window's thread.
#[must_use]
pub fn orphans_with_notices(directory: &Path) -> Found {
    let Scan {
        orphans: candidates,
        mut notices,
    } = scan(directory);
    let mut orphans = Vec::new();
    for candidate in candidates {
        match candidate.load() {
            Ok(Some(orphan)) => orphans.push(orphan),
            Ok(None) => {}
            Err(notice) => notices.push(notice),
        }
    }
    Found { orphans, notices }
}

pub(super) struct Scan {
    pub orphans: Vec<Candidate>,
    pub notices: Vec<String>,
}

pub(super) fn scan(directory: &Path) -> Scan {
    let mut scan = Scan {
        orphans: Vec::new(),
        notices: Vec::new(),
    };
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return scan,
        Err(error) => {
            scan.notices.push(format!(
                "Recovery copies in {} could not be checked: {error}. They are kept.",
                directory.display()
            ));
            return scan;
        }
    };
    let mut ids = Vec::new();
    for entry in entries {
        match entry {
            Ok(entry) => {
                let name = entry.file_name();
                let path = Path::new(&name);
                if path.extension() == Some(OsStr::new(LOCK)) {
                    if let Some(id) = path.file_stem().and_then(OsStr::to_str) {
                        ids.push(id.to_owned());
                    }
                }
            }
            Err(error) => scan.notices.push(format!(
                "A recovery copy could not be checked: {error}. It is kept."
            )),
        }
    }
    ids.sort();
    for id in ids {
        match claim_orphan(directory, id) {
            Ok(Some(orphan)) => scan.orphans.push(orphan),
            Ok(None) => {}
            Err(error) => scan.notices.push(error),
        }
    }
    scan.orphans
        .sort_by_key(|orphan| orphan.description.written);
    scan
}

fn claim_orphan(directory: &Path, id: String) -> Result<Option<Candidate>, String> {
    use std::os::unix::fs::OpenOptionsExt;
    let lock_path = directory.join(format!("{id}.{LOCK}"));
    let file = match OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(
            i32::try_from(rustix::fs::OFlags::NONBLOCK.bits()).expect("O_NONBLOCK fits in an int"),
        )
        .open(&lock_path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(format!(
                "Recovery lock {} could not be opened: {error}. Its copy is kept.",
                lock_path.display()
            ))
        }
    };
    if !file
        .metadata()
        .map_err(|error| error.to_string())?
        .is_file()
    {
        return Err(format!(
            "Recovery lock {} is not a regular file. Its copy is kept.",
            lock_path.display()
        ));
    }
    let Some(lock) = HeldLock::try_exclusive_for(file, PURPOSE)
        .map_err(|error| error.to_string())?
        .ok()
    else {
        return Ok(None);
    };
    let mut slot = Slot {
        directory: directory.to_owned(),
        id,
        lock: Some(lock),
        holds_copy: true,
    };
    let copy = slot.file(COPY);
    let file = match saved::open_regular(&copy) {
        Ok(None) => {
            slot.holds_copy = false;
            return Ok(None);
        }
        Ok(Some(file)) => file,
        Err(why) => {
            return Err(format!(
                "Recovery copy {} {why}. It is kept for retry.",
                copy.display()
            ))
        }
    };
    let description = read_description(file).map_err(|why| {
        format!(
            "Recovery copy {} {why}. It is kept for retry.",
            copy.display()
        )
    })?;
    match description {
        Some(description) => Ok(Some(Candidate {
            slot: Claim(Some(slot)),
            description,
        })),
        None => Err(invalid_copy(&mut slot)?),
    }
}

fn invalid_copy(slot: &mut Slot) -> Result<String, String> {
    let copy = slot.file(COPY);
    let aside = set_aside(&copy).map_err(|error| {
        format!(
            "Recovery copy {} is unreadable and could not be set aside: {error}. It is kept.",
            copy.display()
        )
    })?;
    slot.holds_copy = false;
    Ok(format!(
        "Recovery copy {} is not a valid recovery file. It is kept at {}.",
        copy.display(),
        aside.display()
    ))
}

/// Only the prefix and description line are retained, without a size cap.
fn read_description(file: fs::File) -> Result<Option<Description>, saved::Why> {
    use std::io::BufRead;
    let mut reader = io::BufReader::new(file);
    let mut header = Vec::new();
    for _ in 0..2 {
        loop {
            let chunk = reader
                .fill_buf()
                .map_err(|error| saved::Why::Unopenable(error.to_string()))?;
            if chunk.is_empty() {
                return Ok(None);
            }
            let end = chunk.iter().position(|byte| *byte == b'\n');
            let count = end.map_or(chunk.len(), |end| end + 1);
            header
                .try_reserve(count)
                .map_err(|_| saved::Why::NoMemory)?;
            header.extend_from_slice(&chunk[..count]);
            reader.consume(count);
            if end.is_some() {
                break;
            }
        }
    }
    Ok(saved::from_bytes(&header).ok())
}

fn read_copy(mut whole: Vec<u8>) -> Option<(Description, Vec<u8>)> {
    let prefix = b"SeedDesk unsaved document\n".len();
    let line_end = prefix
        + whole
            .get(prefix..)?
            .iter()
            .position(|byte| *byte == b'\n')?;
    let description = saved::from_bytes(&whole[..=line_end]).ok()?;
    whole.drain(..=line_end);
    Some((description, whole))
}

fn set_aside(copy: &Path) -> io::Result<PathBuf> {
    let mut aside = copy.as_os_str().to_owned();
    aside.push(".unreadable");
    let aside = PathBuf::from(aside);
    seeddesk_filesystem::rename_exclusive(copy, &aside)?;
    Ok(aside)
}

/// What a copy is made of: the work that makes its bytes, done on the
/// writer's thread, so a large document is never encoded between two frames.
/// An error leaves the last copy standing and is sent back to the window.
type Encode = Box<dyn FnOnce() -> Result<Vec<u8>, String> + Send>;

/// Requests retain Clear ordering while superseding not-yet-started stores.
enum Job {
    Store(u64, Description, Encode),
    Clear,
    Flush(mpsc::Sender<()>),
}

#[derive(Default)]
struct MailboxState {
    latest: Option<(u64, Description, Encode)>,
    clear: bool,
    flushes: Vec<mpsc::Sender<()>>,
    closing: bool,
    disconnected: bool,
}

#[derive(Default)]
struct Mailbox {
    state: Mutex<MailboxState>,
    changed: Condvar,
    /// Called by the writer after every outcome it sends and when it ends.
    wake: Mutex<Option<Wake>>,
}

/// What the writer calls to wake the window's loop after an outcome, so a
/// window waits for its receipts without a timer.
#[derive(Clone)]
struct Wake(Arc<dyn Fn() + Send + Sync>);

impl std::fmt::Debug for Wake {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Wake")
    }
}

impl Wake {
    fn call(mailbox: &Mailbox) {
        let wake = mailbox
            .wake
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if let Some(Wake(wake)) = wake {
            wake();
        }
    }
}

impl std::fmt::Debug for Mailbox {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Mailbox").finish_non_exhaustive()
    }
}

impl Mailbox {
    /// Nothing when the writer takes no more work; otherwise the number of
    /// a store this job replaced before it started.
    fn send(&self, job: Job) -> Option<Option<u64>> {
        let superseded;
        {
            let mut state = self.state.lock().unwrap();
            if state.disconnected || state.closing {
                return None;
            }
            superseded = match job {
                Job::Store(number, description, encode) => {
                    state.latest.replace((number, description, encode))
                }
                Job::Clear => {
                    state.clear = true;
                    state.latest.take()
                }
                Job::Flush(done) => {
                    state.flushes.push(done);
                    None
                }
            };
        }
        self.changed.notify_one();
        let number = superseded.as_ref().map(|(number, _, _)| *number);
        // Captured documents may be large, or have their own drop code.
        drop(superseded);
        Some(number)
    }

    fn close(&self) {
        self.state.lock().unwrap().closing = true;
        self.changed.notify_one();
    }
}

/// Always release waiters and captures, including after an encoder panics.
struct WriterEnded(Arc<Mailbox>);
impl Drop for WriterEnded {
    fn drop(&mut self) {
        let (latest, flushes) = {
            let mut state = self.0.state.lock().unwrap();
            state.disconnected = true;
            (state.latest.take(), std::mem::take(&mut state.flushes))
        };
        self.0.changed.notify_all();
        drop(latest);
        drop(flushes);
        Wake::call(&self.0);
    }
}

#[derive(Debug)]
enum StoreResult {
    Stored,
    StorageFailed(String),
    EncodingRefused(String),
}
#[derive(Debug)]
struct StoreOutcome {
    number: u64,
    result: StoreResult,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CopyFailure {
    /// Storing it: the directory, the lock or the write.
    Write,
    Encode,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StoreTicket {
    autosave: u64,
    number: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Receipt {
    Pending,
    Stored,
    /// It was not stored: why, as a whole sentence. A writer that stopped
    /// before answering fails its copies; it never counts as stored.
    Failed(String),
    /// A later copy or a clear replaced it before the writer started it, or
    /// the receipt is no longer kept because a later copy was answered.
    Superseded,
}

#[derive(Debug)]
struct Retry {
    latest: Option<u64>,
    due: Option<Option<Instant>>,
    delay: u64,
    episode: bool,
    submission_failed: bool,
    in_flight: bool,
    /// The latest copy failed and nothing has been stored or cleared since.
    failed: bool,
    notices: VecDeque<(CopyFailure, String)>,
    /// Ticketed copies by number, until a later one is answered.
    tickets: BTreeMap<u64, Receipt>,
}
impl Retry {
    const fn new() -> Self {
        Self {
            latest: None,
            due: None,
            delay: 30,
            episode: false,
            submission_failed: false,
            in_flight: false,
            failed: false,
            notices: VecDeque::new(),
            tickets: BTreeMap::new(),
        }
    }
    fn settle(&mut self, number: u64, receipt: Receipt) {
        if !matches!(self.tickets.get(&number), Some(Receipt::Pending)) {
            return;
        }
        self.tickets.insert(number, receipt);
        self.tickets
            .retain(|kept, receipt| *kept >= number || matches!(receipt, Receipt::Pending));
    }
    fn answer(&mut self, outcome: &StoreOutcome) {
        let receipt = match &outcome.result {
            StoreResult::Stored => Receipt::Stored,
            StoreResult::StorageFailed(words) | StoreResult::EncodingRefused(words) => {
                Receipt::Failed(words.clone())
            }
        };
        self.settle(outcome.number, receipt);
    }
    fn writer_ended(&mut self) {
        let mut oldest_failed = None;
        for (number, receipt) in &mut self.tickets {
            if matches!(receipt, Receipt::Pending) {
                oldest_failed.get_or_insert(*number);
                *receipt = Receipt::Failed(
                    crate::localization::text(
                        "The recovery writer stopped before it could finish the copy.",
                    )
                    .into(),
                );
            }
        }
        // Fail waiting copies together so none of these failures prunes another.
        if let Some(oldest_failed) = oldest_failed {
            self.tickets.retain(|number, _| *number >= oldest_failed);
        }
    }
    fn observe(&mut self, outcome: StoreOutcome) {
        if self.latest != Some(outcome.number) {
            return;
        }
        self.in_flight = false;
        match outcome.result {
            StoreResult::Stored => {
                self.due = None;
                self.delay = 30;
                self.episode = false;
                self.submission_failed = false;
                self.failed = false;
            }
            StoreResult::StorageFailed(words) => {
                if !self.episode {
                    self.notices.push_back((CopyFailure::Write, words));
                }
                self.episode = true;
                self.due = Some(None);
                self.failed = true;
            }
            StoreResult::EncodingRefused(words) => {
                self.due = None;
                self.notices.push_back((CopyFailure::Encode, words));
                self.failed = true;
            }
        }
    }
    fn stamp(&mut self, now: Instant) {
        if self.due == Some(None) {
            self.due = Some(Some(now + Duration::from_secs(self.delay)));
            self.delay = (self.delay * 2).min(300);
        }
    }
}

#[derive(Debug)]
pub struct Autosave {
    directory: Option<PathBuf>,
    writer: Option<(Arc<Mailbox>, JoinHandle<()>)>,
    errors: Option<mpsc::Receiver<StoreOutcome>>,
    adopted: Option<Slot>,
    /// The first change the copy does not have yet, and the latest.
    unwritten: Option<(Instant, Instant)>,
    /// Whether a copy was handed over since the last clear.
    stored: bool,
    next_store: u64,
    retry: RefCell<Retry>,
    /// This writer's identity in its tickets, given at the first one.
    tickets_of: u64,
    wake: Option<Wake>,
}

/// Writers whose documents closed, retained until they finish or the process exits.
static DRAINS: Mutex<Vec<JoinHandle<()>>> = Mutex::new(Vec::new());
pub use seeddesk_app_storage::drains::finish_after_windows;
pub(super) use seeddesk_app_storage::drains::retain_reader;

/// Have the shared shell's exit path wait for this crate's document cleanup
/// ([`finish_drains`]) once it first retains any.
pub(super) fn finish_on_exit() {
    static ADDED: std::sync::Once = std::sync::Once::new();
    ADDED.call_once(|| seeddesk_app_storage::drains::finish_on_exit(finish_drains));
}

fn retain_drain(thread: JoinHandle<()>) {
    finish_on_exit();
    let mut drains = DRAINS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    // Dropping a finished handle never joins on the window thread.
    drains.retain(|thread| !thread.is_finished());
    drains.push(thread);
}

/// Never call from a window event handler; runs only on final shell exit after windows drop.
pub fn finish_drains() {
    super::background::finish_drains();
    super::recent::finish_readers();
    seeddesk_app_storage::drains::finish_reader_drains();
    loop {
        let threads = std::mem::take(
            &mut *DRAINS
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        if threads.is_empty() {
            break;
        }
        for thread in threads {
            let _ = thread.join();
        }
    }
}

impl Autosave {
    #[must_use]
    pub const fn in_directory(directory: Option<PathBuf>) -> Self {
        Self {
            directory,
            writer: None,
            adopted: None,
            errors: None,
            unwritten: None,
            stored: false,
            next_store: 0,
            retry: RefCell::new(Retry::new()),
            tickets_of: 0,
            wake: None,
        }
    }

    #[must_use]
    pub fn of_app(directory: &str) -> Self {
        Self::in_directory(directory_of_app(directory))
    }

    pub fn resume(&mut self, slot: Slot) {
        self.stop_writing();
        self.stored = slot.holds_copy();
        self.adopted = Some(slot);
    }

    /// Drain Clear and the latest pending state, then end the writer.
    fn stop_writing(&mut self) {
        if let Some((jobs, thread)) = self.writer.take() {
            jobs.close();
            retain_drain(thread);
        }
    }

    /// Finish this document's finite drain in a deterministic test. Production
    /// callers close without waiting and use the process exit drain instead.
    #[cfg(any(test, feature = "test-support"))]
    pub fn finish_for_test(&mut self) {
        if let Some((jobs, thread)) = self.writer.take() {
            jobs.close();
            let _ = thread.join();
        }
    }

    pub fn changed(&mut self, now: Instant) {
        let retry = self.retry.get_mut();
        retry.due = None;
        retry.submission_failed = false;
        self.unwritten = Some(match self.unwritten {
            Some((first, _)) => (first, now),
            None => (now, now),
        });
    }

    #[must_use]
    pub fn due(&self, now: Instant) -> bool {
        self.wait(now).is_some_and(|wait| wait.is_zero())
    }

    /// How long until the latest edit or storage retry is due.
    #[must_use]
    pub fn wait(&self, now: Instant) -> Option<Duration> {
        self.drain(Some(now));
        self.directory.as_ref()?;
        let retry = self.retry.borrow();
        if !retry.submission_failed {
            if let Some((first, latest)) = self.unwritten {
                return Some(
                    (latest + QUIET)
                        .min(first + LONGEST)
                        .saturating_duration_since(now),
                );
            }
        }
        retry
            .due
            .flatten()
            .map(|due| due.saturating_duration_since(now))
    }

    fn drain(&self, now: Option<Instant>) {
        let mut retry = self.retry.borrow_mut();
        // Read before the answers: a writer that has ended sent them all.
        let ended = self
            .writer
            .as_ref()
            .is_some_and(|(jobs, _)| jobs.state.lock().unwrap().disconnected);
        if let Some(errors) = &self.errors {
            loop {
                match errors.try_recv() {
                    Ok(outcome) => {
                        retry.answer(&outcome);
                        retry.observe(outcome);
                    }
                    Err(mpsc::TryRecvError::Disconnected) if retry.in_flight => {
                        retry.writer_ended();
                        let number = retry.latest.expect("a submitted copy");
                        retry.observe(StoreOutcome {
                            number,
                            result: StoreResult::StorageFailed(
                                crate::localization::text(
                                    "The recovery writer stopped before it could finish the copy.",
                                )
                                .into(),
                            ),
                        });
                        break;
                    }
                    Err(mpsc::TryRecvError::Disconnected) => {
                        retry.writer_ended();
                        break;
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                }
            }
        }
        if ended {
            retry.writer_ended();
        }
        if let Some(now) = now {
            retry.stamp(now);
        }
    }

    pub fn store(&mut self, description: Description, bytes: Vec<u8>) {
        self.store_with(description, move || Some(bytes));
    }

    /// Hand the writer the work that makes a copy of the document as it
    /// stands — a picture to encode, say — to do on its own thread.
    pub fn store_with(
        &mut self,
        description: Description,
        encode: impl FnOnce() -> Option<Vec<u8>> + Send + 'static,
    ) {
        self.store_checked(description, move || {
            encode().ok_or_else(|| {
                crate::localization::text("The recovery copy could not be encoded.").to_owned()
            })
        });
    }

    /// Encode and write on the writer thread; a failure keeps the last copy
    /// and is reported through `take_error`. Storage failures re-arm a delayed
    /// fresh capture; encoding refusals wait for another edit.
    pub fn store_checked(
        &mut self,
        description: Description,
        encode: impl FnOnce() -> Result<Vec<u8>, String> + Send + 'static,
    ) {
        self.store_numbered(description, Box::new(encode), false);
    }

    /// [`Autosave::store_checked`], answering a ticket to ask after this exact
    /// copy with [`Autosave::receipt`]. Storing and its failures, coalescing
    /// and retries are exactly those of `store_checked`.
    pub fn store_ticketed(
        &mut self,
        description: Description,
        encode: impl FnOnce() -> Result<Vec<u8>, String> + Send + 'static,
    ) -> StoreTicket {
        static WRITERS: AtomicU64 = AtomicU64::new(0);
        if self.tickets_of == 0 {
            self.tickets_of = WRITERS.fetch_add(1, Ordering::Relaxed) + 1;
        }
        StoreTicket {
            autosave: self.tickets_of,
            number: self.store_numbered(description, Box::new(encode), true),
        }
    }

    /// What became of the ticketed copy. Only the writer's own answer for
    /// exactly this copy says [`Receipt::Stored`].
    #[must_use]
    pub fn receipt(&self, ticket: &StoreTicket) -> Receipt {
        self.drain(None);
        if ticket.autosave != self.tickets_of {
            return Receipt::Superseded;
        }
        self.retry
            .borrow()
            .tickets
            .get(&ticket.number)
            .cloned()
            .unwrap_or(Receipt::Superseded)
    }

    /// Call `wake` after every answer the writer sends, and when it ends,
    /// from the writer's thread: for a window loop that sleeps until then.
    pub fn wake_with(&mut self, wake: Arc<dyn Fn() + Send + Sync>) {
        let wake = Wake(wake);
        if let Some((jobs, _)) = &self.writer {
            *jobs
                .wake
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(wake.clone());
        }
        self.wake = Some(wake);
    }

    fn store_numbered(&mut self, description: Description, encode: Encode, ticketed: bool) -> u64 {
        self.drain(None);
        self.next_store = self
            .next_store
            .checked_add(1)
            .expect("recovery store number exhausted");
        let number = self.next_store;
        let retry = self.retry.get_mut();
        retry.latest = Some(number);
        if ticketed {
            retry.tickets.insert(number, Receipt::Pending);
        }
        match self.send(Job::Store(number, description, encode)) {
            Ok(()) => {
                self.unwritten = None;
                self.stored = true;
                let retry = self.retry.get_mut();
                retry.due = None;
                retry.submission_failed = false;
                retry.in_flight = true;
            }
            Err(words) => {
                let retry = self.retry.get_mut();
                retry.submission_failed = true;
                retry.settle(number, Receipt::Failed(words.clone()));
                retry.observe(StoreOutcome {
                    number,
                    result: StoreResult::StorageFailed(words),
                });
            }
        }
        number
    }

    pub fn take_error(&self) -> Option<String> {
        self.take_failure().map(|(_, words)| words)
    }

    /// The oldest failure not yet taken, with which part failed. Shares its
    /// queue with [`Autosave::take_error`].
    pub(super) fn take_failure(&self) -> Option<(CopyFailure, String)> {
        self.drain(None);
        self.retry.borrow_mut().notices.pop_front()
    }

    /// Whether the latest copy failed and nothing was stored or cleared since.
    pub(super) fn failing(&self) -> bool {
        self.drain(None);
        self.directory.is_some() && self.retry.borrow().failed
    }

    /// The person asked to retry a failed copy, which the window hands over
    /// afresh at once. Its outcome is reported even within a failing storage
    /// episode; the delayed storage retry keeps its backoff.
    pub(super) fn retry_now(&mut self) {
        self.drain(None);
        self.retry.get_mut().episode = false;
    }

    pub fn clear(&mut self) {
        self.drain(None);
        self.unwritten = None;
        let retry = self.retry.get_mut();
        retry.latest = None;
        retry.in_flight = false;
        retry.due = None;
        retry.delay = 30;
        retry.episode = false;
        retry.submission_failed = false;
        retry.failed = false;
        if self.stored {
            let _ = self.send(Job::Clear);
            self.stored = false;
        }
    }

    #[must_use]
    pub fn pending(&self) -> bool {
        self.drain(None);
        self.unwritten.is_some() || self.retry.borrow().due.is_some()
    }

    pub fn flush(&self) {
        if let Some((jobs, _)) = &self.writer {
            let (done, finished) = mpsc::channel();
            if jobs.send(Job::Flush(done)).is_some() {
                let _ = finished.recv();
            }
        }
    }

    fn send(&mut self, job: Job) -> Result<(), String> {
        if self
            .writer
            .as_ref()
            .is_some_and(|(jobs, _)| jobs.state.lock().unwrap().disconnected)
        {
            // Take the stopped writer's last answers before letting it go.
            self.drain(None);
            self.retry.get_mut().writer_ended();
            let (jobs, thread) = self.writer.take().expect("disconnected writer");
            jobs.close();
            retain_drain(thread);
            self.errors = None;
            return Err(crate::localization::text(
                "The recovery writer stopped before it could take the copy.",
            )
            .into());
        }
        if self.writer.is_none() {
            let Some(directory) = self.directory.clone() else {
                return Err(crate::localization::text(
                    "There is nowhere to keep the recovery copy.",
                )
                .into());
            };
            let adopted = self.adopted.take();
            let jobs = Arc::new(Mailbox::default());
            *jobs
                .wake
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = self.wake.clone();
            let received = Arc::clone(&jobs);
            let (problems, errors) = mpsc::channel();
            let thread = std::thread::Builder::new()
                .name("unsaved-copy".to_owned())
                .spawn(move || write_copies(&directory, adopted, received, &problems));
            match thread {
                Ok(thread) => {
                    self.writer = Some((jobs, thread));
                    self.errors = Some(errors);
                }
                Err(error) => {
                    return Err(crate::localization::format_with_detail(
                        "recovery.writer.failed",
                        &[("error", &error.to_string())],
                        "The recovery writer stopped before it could finish the copy.",
                        &error.to_string(),
                    ));
                }
            }
        }
        let sent = self.writer.as_ref().and_then(|(jobs, _)| jobs.send(job));
        if let Some(superseded) = sent {
            if let Some(number) = superseded {
                self.retry.get_mut().settle(number, Receipt::Superseded);
            }
            Ok(())
        } else {
            Err(crate::localization::text(
                "The recovery writer stopped before it could take the copy.",
            )
            .into())
        }
    }
}

impl Drop for Autosave {
    fn drop(&mut self) {
        self.stop_writing();
    }
}

/// The writer: Clear before the latest pending copy, with one place claimed at the first copy
/// and held until the document's window goes.
fn write_copies(
    directory: &Path,
    mut slot: Option<Slot>,
    jobs: Arc<Mailbox>,
    problems: &mpsc::Sender<StoreOutcome>,
) {
    let _ended = WriterEnded(Arc::clone(&jobs));
    loop {
        let (job, flushes) = {
            let mut state = jobs.state.lock().unwrap();
            loop {
                if state.clear {
                    state.clear = false;
                    break (Some(Job::Clear), Vec::new());
                }
                if let Some((number, description, encode)) = state.latest.take() {
                    break (Some(Job::Store(number, description, encode)), Vec::new());
                }
                if !state.flushes.is_empty() {
                    break (None, std::mem::take(&mut state.flushes));
                }
                if state.closing {
                    return;
                }
                state = jobs.changed.wait(state).unwrap();
            }
        };
        for done in flushes {
            let _ = done.send(());
        }
        let Some(job) = job else {
            continue;
        };
        match job {
            Job::Store(number, description, encode) => {
                let result = match encode() {
                    Err(words) => StoreResult::EncodingRefused(words),
                    Ok(bytes) => {
                        let stored = (|| {
                            if slot.is_none() {
                                slot = Some(
                                    Slot::claim(directory).map_err(|error| error.to_string())?,
                                );
                            }
                            slot.as_mut().expect("claimed").store(&description, &bytes)
                        })();
                        match stored {
                            Ok(()) => StoreResult::Stored,
                            Err(words) => StoreResult::StorageFailed(words),
                        }
                    }
                };
                let _ = problems.send(StoreOutcome { number, result });
                Wake::call(&jobs);
            }
            Job::Clear => {
                if let Some(slot) = &mut slot {
                    slot.clear();
                }
            }
            Job::Flush(done) => {
                let _ = done.send(());
            }
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
pub(crate) mod tests {
    #![allow(dead_code, unused_imports)]
    use super::{orphans, Autosave, Description, Job, Slot, DRAINS, LONGEST, QUIET};
    use crate::owned_work::{finish_retirements_for_test, retire};
    use crate::test_support::Directory;
    use std::path::PathBuf;
    use std::sync::{mpsc, Arc};
    use std::time::{Duration, Instant};

    struct HoldRetirements(mpsc::Sender<()>);

    impl HoldRetirements {
        fn new() -> Self {
            struct Held(mpsc::Sender<()>, mpsc::Receiver<()>);
            impl Drop for Held {
                fn drop(&mut self) {
                    let _ = self.0.send(());
                    let _ = self.1.recv();
                }
            }
            let (entered, running) = mpsc::channel();
            let (release, held) = mpsc::channel();
            retire(Held(entered, held));
            running.recv().unwrap();
            Self(release)
        }
    }

    impl Drop for HoldRetirements {
        fn drop(&mut self) {
            let _ = self.0.send(());
        }
    }

    fn orphan(directory: &std::path::Path) -> super::Orphan {
        let mut slot = Slot::claim(directory).unwrap();
        slot.store(&Description::default(), b"unsaved payload")
            .unwrap();
        super::Orphan {
            slot: super::Claim(Some(slot)),
            description: Description::default(),
            bytes: b"unsaved payload".to_vec(),
        }
    }

    fn lock_is_held(slot: &Slot) -> bool {
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(slot.file(super::LOCK))
            .unwrap();
        crate::lock::HeldLock::try_exclusive_for(file, super::PURPOSE)
            .unwrap()
            .is_err()
    }

    #[test]
    fn recovery_answers_return_while_retirement_is_held_and_later_preserves_the_copy() {
        for discard in [false, true] {
            let directory = Directory::new("retired-recovery-answer");
            let unsaved = directory.join("unsaved");
            let orphan = orphan(&unsaved);
            let copy = orphan.slot.0.as_ref().unwrap().file(super::COPY);
            let lock = orphan.slot.0.as_ref().unwrap().file(super::LOCK);
            let held = HoldRetirements::new();
            if discard {
                orphan.discard();
            } else {
                orphan.keep_for_later();
            }
            assert!(copy.exists(), "cleanup has not run on the caller");
            assert!(lock.exists());
            assert!(super::scan(&unsaved).orphans.is_empty(), "still claimed");
            drop(held);
            finish_retirements_for_test();
            assert_eq!(copy.exists(), !discard);
            assert_eq!(lock.exists(), !discard);
            if !discard {
                let copies = orphans(&unsaved, 0);
                assert_eq!(copies.len(), 1);
                assert_eq!(copies[0].bytes, b"unsaved payload");
                drop(copies);
                finish_retirements_for_test();
            }
        }
    }

    #[test]
    fn discard_clears_copy_before_releasing_its_lock_including_start_failure() {
        for failed_start in [false, true] {
            let directory = Directory::new("ordered-recovery-discard");
            let mut orphan = orphan(&directory.join("unsaved"));
            let slot = orphan.slot.take();
            let copy = slot.file(super::COPY);
            let lock = slot.file(super::LOCK);
            let (observed, result) = mpsc::channel();
            let mut cleanup = super::Discard::new(slot);
            cleanup.after_clear = Some(Box::new(move |slot| {
                observed
                    .send((
                        slot.file(super::COPY).exists(),
                        lock_is_held(slot),
                        std::thread::current().id(),
                    ))
                    .unwrap();
            }));
            if failed_start {
                crate::owned_work::retire_with_failed_start_for_test(cleanup);
            } else {
                retire(cleanup);
            }
            let (copy_exists, lock_held, thread) = result.recv().unwrap();
            assert!(!copy_exists, "COPY is cleared while LOCK is held");
            assert!(lock_held);
            assert_eq!(thread == std::thread::current().id(), failed_start);
            finish_retirements_for_test();
            assert!(!copy.exists());
            assert!(!lock.exists());
        }
    }

    #[test]
    fn superseded_candidate_collections_retire_claims_without_releasing_an_adopted_slot() {
        let directory = Directory::new("retired-recovery-candidates");
        let unsaved = directory.join("unsaved");
        for _ in 0..3 {
            drop(orphan(&unsaved).adopt().0);
        }
        let mut candidates = super::scan(&unsaved).orphans;
        assert_eq!(candidates.len(), 3);
        let (adopted, _, _) = candidates.pop().unwrap().load().unwrap().unwrap().adopt();
        let replacement = candidates.split_off(1);
        let held = HoldRetirements::new();
        // Replacement and clear both release storage ownership through Claim.
        drop(std::mem::replace(&mut candidates, replacement));
        candidates.clear();
        assert!(super::scan(&unsaved).orphans.is_empty());
        drop(held);
        finish_retirements_for_test();
        assert!(lock_is_held(&adopted));
        assert!(adopted.file(super::COPY).exists());
        let candidates = super::scan(&unsaved).orphans;
        assert_eq!(candidates.len(), 2);
        drop(candidates);
        finish_retirements_for_test();
    }

    #[test]
    fn registered_cleanup_finishes_after_windows_are_gone() {
        let (release, released) = mpsc::channel();
        let (effect, completed) = mpsc::channel();
        let task = crate::saved::ReadTask::start(move || {
            released.recv().unwrap();
            effect.send(()).unwrap();
            Ok(())
        })
        .unwrap();
        super::finish_after_windows(task);
        release.send(()).unwrap();
        super::finish_drains();
        assert_eq!(completed.try_recv(), Ok(()));
    }

    fn copies(directory: &Directory) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(directory.join("unsaved"))
            .map(|entries| {
                entries
                    .filter_map(Result::ok)
                    .map(|entry| entry.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        names.sort();
        names
    }

    #[test]
    fn discovery_keeps_only_descriptions_then_loads_exact_bytes_oldest_first() {
        let directory = Directory::new("header-only-discovery");
        let unsaved = directory.join("unsaved");
        let payload: Vec<_> = (0..(3 * 64 * 1024 + 17)).map(|n| (n % 251) as u8).collect();
        for written in [3, 1, 2] {
            let mut slot = Slot::claim(&unsaved).unwrap();
            slot.store(
                &Description {
                    name: "n".repeat(70 * 1024 + written as usize),
                    path: None,
                    written,
                },
                &payload,
            )
            .unwrap();
        }
        let found = super::scan(&unsaved);
        assert!(found.notices.is_empty());
        assert_eq!(
            found
                .orphans
                .iter()
                .map(|c| c.description.written)
                .collect::<Vec<_>>(),
            [1, 2, 3]
        );
        assert!(
            orphans(&unsaved, 1).is_empty(),
            "discovery holds the claims"
        );
        for candidate in found.orphans {
            let orphan = candidate.load().unwrap().unwrap();
            assert_eq!(orphan.bytes, payload);
            assert!(orphan.description.name.len() > 64 * 1024);
        }
        finish_retirements_for_test();
        assert_eq!(
            orphans(&unsaved, 1).len(),
            3,
            "the former limit does not reject payloads"
        );
    }

    #[test]
    fn closing_retains_a_finite_drain_without_waiting_on_its_held_writer() {
        let directory = Directory::new("closing-drain");
        let mut autosave = Autosave::in_directory(Some(directory.join("unsaved")));
        let (entered, running) = mpsc::channel();
        let (release, released) = mpsc::channel();
        autosave.store_checked(Description::default(), move || {
            entered.send(()).unwrap();
            released.recv().unwrap();
            Ok(vec![1])
        });
        running.recv().unwrap();
        let jobs = Arc::clone(&autosave.writer.as_ref().unwrap().0);
        let worker = autosave.writer.as_ref().unwrap().1.thread().id();
        // Returning from Drop before release proves closing did not join.
        drop(autosave);
        assert!(jobs.state.lock().unwrap().closing);
        let thread = {
            let mut drains = DRAINS.lock().unwrap();
            let own = drains
                .iter()
                .position(|thread| thread.thread().id() == worker)
                .unwrap();
            drains.swap_remove(own)
        };
        release.send(()).unwrap();
        thread.join().unwrap();
        let (done, completed) = mpsc::channel();
        assert!(
            jobs.send(Job::Flush(done)).is_none(),
            "closed mailboxes refuse new work"
        );
        drop(completed);
    }

    #[test]
    fn process_exit_executes_a_clear_issued_just_before_close() {
        process_exit_executes_a_clear_issued_just_before_close_case(|| {
            crate::document::recovery::finish_drains();
            std::process::exit(0)
        });
    }

    pub fn process_exit_executes_a_clear_issued_just_before_close_case(finish: fn() -> !) {
        const ENTERED: &str = "SEEDDESK_TEST_RECOVERY_EXIT_DRAIN";
        if let Some(directory) = std::env::var_os(ENTERED) {
            let mut autosave =
                Autosave::in_directory(Some(PathBuf::from(directory).join("unsaved")));
            let (entered, running) = mpsc::channel();
            let (release, released) = mpsc::channel();
            autosave.store_checked(Description::default(), move || {
                entered.send(()).unwrap();
                released.recv().unwrap();
                Ok(b"saved elsewhere".to_vec())
            });
            running.recv().unwrap();
            autosave.clear();
            drop(autosave);
            release.send(()).unwrap();
            // This is the same process-exit path every shell application uses.
            finish();
        }
        let directory = Directory::new("clear-at-exit");
        let name = std::thread::current().name().unwrap().to_owned();
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &name, "--test-threads=1"])
            .env(ENTERED, &directory.path)
            .spawn()
            .unwrap();
        let child = crate::child::ReapChild(&mut child);
        assert!(child.0.wait().unwrap().success());
        assert!(std::fs::read_dir(directory.join("unsaved"))
            .unwrap()
            .next()
            .is_none());
    }

    #[test]
    fn slow_writer_retains_and_executes_only_the_latest_pending_capture() {
        use std::sync::{mpsc, Arc, Mutex};
        let directory = Directory::new("coalescing-writer");
        let unsaved = directory.join("unsaved");
        let mut autosave = Autosave::in_directory(Some(unsaved.clone()));
        let (started, running) = mpsc::channel();
        let (release, released) = mpsc::channel();
        let executed = Arc::new(Mutex::new(Vec::new()));
        let ran = Arc::clone(&executed);
        autosave.store_checked(Description::default(), move || {
            started.send(()).unwrap();
            released.recv().unwrap();
            ran.lock().unwrap().push(0);
            Ok(vec![0])
        });
        running.recv().unwrap();
        let live = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        struct Capture(
            Arc<std::sync::atomic::AtomicUsize>,
            Arc<super::Mailbox>,
            std::thread::ThreadId,
        );
        impl Drop for Capture {
            fn drop(&mut self) {
                if std::thread::current().id() == self.2 {
                    assert!(
                        self.1.state.try_lock().is_ok(),
                        "capture destruction outside mailbox lock"
                    );
                }
                self.0.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
            }
        }
        for n in 1..=64 {
            live.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let capture = Capture(
                Arc::clone(&live),
                Arc::clone(&autosave.writer.as_ref().unwrap().0),
                std::thread::current().id(),
            );
            let ran = Arc::clone(&executed);
            autosave.store_checked(Description::default(), move || {
                drop(capture);
                ran.lock().unwrap().push(n);
                Ok(vec![n])
            });
            assert_eq!(live.load(std::sync::atomic::Ordering::SeqCst), 1);
        }
        release.send(()).unwrap();
        autosave.flush();
        assert_eq!(*executed.lock().unwrap(), [0, 64]);
        assert_eq!(live.load(std::sync::atomic::Ordering::SeqCst), 0);
        autosave.finish_for_test();
        drop(autosave);
        assert_eq!(orphans(&unsaved, 0)[0].bytes, [64]);
    }

    #[test]
    fn clear_discards_pending_store_and_precedes_a_later_store_even_on_drain() {
        use std::sync::mpsc;
        let directory = Directory::new("clear-coalesced");
        let unsaved = directory.join("unsaved");
        let mut autosave = Autosave::in_directory(Some(unsaved.clone()));
        let (started, running) = mpsc::channel();
        let (release, released) = mpsc::channel();
        autosave.store_checked(Description::default(), move || {
            started.send(()).unwrap();
            released.recv().unwrap();
            Ok(b"A".to_vec())
        });
        running.recv().unwrap();
        autosave.store_checked(Description::default(), || panic!("B must be discarded"));
        autosave.clear();
        autosave.clear();
        let path = unsaved.clone();
        autosave.store_checked(Description::default(), move || {
            assert!(!std::fs::read_dir(path)
                .unwrap()
                .filter_map(Result::ok)
                .any(|entry| entry.path().extension() == Some(std::ffi::OsStr::new("copy"))));
            Ok(b"C".to_vec())
        });
        release.send(()).unwrap();
        autosave.finish_for_test();
        drop(autosave);
        assert_eq!(orphans(&unsaved, 0)[0].bytes, b"C");
    }

    #[test]
    fn panicking_encoder_disconnects_flush_and_releases_pending_captures() {
        use std::sync::mpsc;
        let directory = Directory::new("panic-writer");
        let mut autosave = Autosave::in_directory(Some(directory.join("unsaved")));
        let (started, running) = mpsc::channel();
        let (release, released) = mpsc::channel();
        autosave.store_checked(Description::default(), move || {
            started.send(()).unwrap();
            released.recv().unwrap();
            panic!("injected encoding failure");
        });
        running.recv().unwrap();
        let (capture, dropped) = mpsc::channel::<()>();
        autosave.store_checked(Description::default(), move || {
            drop(capture);
            Ok(vec![])
        });
        release.send(()).unwrap();
        autosave.flush();
        autosave.finish_for_test();
        drop(autosave);
        assert!(dropped.recv().is_err());
    }

    #[test]
    fn unreadable_recovery_files_are_reported_and_preserved() {
        let directory = Directory::new("unreadable-recovery");
        let unsaved = directory.join("unsaved");
        let slot = Slot::claim(&unsaved).unwrap();
        let copy = slot.file(super::COPY);
        let mut slot = slot;
        slot.store(&Description::now("scene", None), b"data")
            .unwrap();
        drop(slot);
        std::fs::remove_file(&copy).unwrap();
        std::os::unix::fs::symlink("/dev/zero", &copy).unwrap();
        let found = super::scan(&unsaved);
        assert!(found.orphans.is_empty());
        assert_eq!(found.notices.len(), 1);
        assert!(found.notices[0].contains("regular file"));
        assert!(
            std::fs::symlink_metadata(&copy).is_ok(),
            "a refused source remains intact"
        );
        std::fs::remove_file(&copy).unwrap();
        seeddesk_atomic_file::write(&copy, b"damaged header").unwrap();
        let found = super::scan(&unsaved);
        assert_eq!(found.notices.len(), 1);
        assert_eq!(
            std::fs::read(copy.with_extension("copy.unreadable")).unwrap(),
            b"damaged header"
        );
        assert!(
            super::scan(&unsaved).notices.is_empty(),
            "a permanent format refusal is reported once"
        );
    }

    #[test]
    fn failed_checked_encoding_keeps_the_previous_copy_and_reports_once() {
        let directory = Directory::new("checked-recovery");
        let unsaved = directory.join("unsaved");
        let mut autosave = Autosave::in_directory(Some(unsaved.clone()));
        let description = Description::now("my flow", None);
        autosave.store(description.clone(), b"previous graph".to_vec());
        autosave.flush();
        autosave.changed(Instant::now());
        autosave.store_checked(description, || Err("encoding failed".to_owned()));
        autosave.flush();
        assert_eq!(autosave.take_error().as_deref(), Some("encoding failed"));
        assert_eq!(autosave.take_error(), None);
        assert!(
            !autosave.pending(),
            "only a further edit retries this graph"
        );
        autosave.finish_for_test();
        drop(autosave);
        let copies = orphans(&unsaved, 1);
        assert_eq!(copies.len(), 1);
        assert_eq!(copies[0].bytes, b"previous graph");
    }

    #[test]
    fn a_copy_is_due_after_a_pause_or_after_the_longest_wait() {
        let directory = Directory::new("recovery");
        let mut autosave = Autosave::in_directory(Some(directory.join("unsaved")));
        let start = Instant::now();
        assert!(!autosave.due(start), "nothing changed");
        assert_eq!(autosave.wait(start), None);
        autosave.changed(start);
        assert!(!autosave.due(start + QUIET - Duration::from_millis(1)));
        assert!(autosave.due(start + QUIET));
        assert_eq!(autosave.wait(start), Some(QUIET));
        let mut at = start;
        while at < start + LONGEST {
            autosave.changed(at);
            at += Duration::from_secs(1);
        }
        assert!(autosave.due(start + LONGEST));
    }

    #[test]
    fn a_window_with_nowhere_to_keep_copies_never_asks_for_one() {
        let mut autosave = Autosave::in_directory(None);
        let start = Instant::now();
        autosave.changed(start);
        assert!(!autosave.due(start + LONGEST));
        assert_eq!(autosave.wait(start), None);
    }

    /// A live window's copy is never offered to another window; once the
    /// window has gone without saving, the copy is offered exactly once.
    #[test]
    fn only_a_copy_whose_window_has_gone_is_offered_back() {
        let directory = Directory::new("recovery");
        let unsaved = directory.join("unsaved");
        let mut slot = Slot::claim(&unsaved).unwrap();
        slot.store(
            &Description::now("holiday.png", Some(&directory.join("holiday.png"))),
            b"the picture",
        )
        .unwrap();
        assert!(orphans(&unsaved, 1024).is_empty(), "its window is open");
        drop(slot);
        let mut found = orphans(&unsaved, 1024);
        assert_eq!(found.len(), 1);
        assert!(
            orphans(&unsaved, 1024).is_empty(),
            "a copy one window claimed is not offered to a second"
        );
        let orphan = found.remove(0);
        assert_eq!(orphan.description.name, "holiday.png");
        assert_eq!(
            orphan.description.path(),
            Some(directory.join("holiday.png"))
        );
        assert_eq!(orphan.bytes, b"the picture");
        orphan.keep_for_later();
        finish_retirements_for_test();
        let again = orphans(&unsaved, 1024);
        assert_eq!(
            again.len(),
            1,
            "kept for later is offered at the next start"
        );
        again.into_iter().for_each(super::Orphan::discard);
        finish_retirements_for_test();
        assert!(orphans(&unsaved, 1024).is_empty());
        assert!(copies(&directory).is_empty(), "{:?}", copies(&directory));
    }

    #[test]
    fn a_window_that_closes_with_nothing_unsaved_leaves_nothing_behind() {
        let directory = Directory::new("recovery");
        let unsaved = directory.join("unsaved");
        let mut slot = Slot::claim(&unsaved).unwrap();
        slot.store(&Description::now("notes", None), b"words")
            .unwrap();
        slot.clear();
        drop(slot);
        assert!(copies(&directory).is_empty(), "{:?}", copies(&directory));
    }

    #[test]
    fn the_writer_keeps_the_copy_until_the_document_is_saved() {
        let directory = Directory::new("recovery");
        let unsaved = directory.join("unsaved");
        let mut autosave = Autosave::in_directory(Some(unsaved.clone()));
        let start = Instant::now();
        autosave.changed(start);
        autosave.store(Description::now("scene", None), b"first".to_vec());
        autosave.store(Description::now("scene", None), b"second".to_vec());
        autosave.flush();
        assert!(!autosave.pending());
        assert_eq!(copies(&directory).len(), 2, "a lock and one copy");
        autosave.clear();
        autosave.flush();
        autosave.finish_for_test();
        drop(autosave);
        assert!(copies(&directory).is_empty(), "{:?}", copies(&directory));
    }

    #[test]
    fn a_window_that_goes_with_unsaved_changes_leaves_its_copy() {
        let directory = Directory::new("recovery");
        let unsaved = directory.join("unsaved");
        let mut autosave = Autosave::in_directory(Some(unsaved.clone()));
        autosave.store(Description::now("scene", None), b"latest".to_vec());
        autosave.finish_for_test();
        drop(autosave);
        let found = orphans(&unsaved, 1024);
        assert_eq!(found.len(), 1);
        let (slot, description, bytes) = found.into_iter().next().unwrap().adopt();
        assert_eq!(description.name, "scene");
        assert_eq!(bytes, b"latest");
        // The recovered document carries on in the same place, so a second
        // crash leaves the copy there again rather than losing it.
        let mut resumed = Autosave::in_directory(Some(unsaved.clone()));
        resumed.resume(slot);
        resumed.store(Description::now("scene", None), b"later still".to_vec());
        resumed.finish_for_test();
        drop(resumed);
        let again = orphans(&unsaved, 1024);
        assert_eq!(again.len(), 1);
        assert_eq!(again[0].bytes, b"later still");
    }

    #[test]
    fn a_copy_larger_than_the_former_limit_is_offered_whole() {
        let directory = Directory::new("recovery");
        let unsaved = directory.join("unsaved");
        let mut slot = Slot::claim(&unsaved).unwrap();
        let bytes = vec![7; 1024 * 1024];
        slot.store(&Description::now("big", None), &bytes).unwrap();
        drop(slot);
        let found = orphans(&unsaved, 16);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].bytes, bytes);
    }
    #[test]
    fn storage_failure_recaptures_without_a_further_edit() {
        let directory = Directory::new("retry-recovery");
        let unsaved = directory.join("blocked");
        directory.write("blocked", b"not a directory");
        let mut autosave = Autosave::in_directory(Some(unsaved.clone()));
        let now = Instant::now();
        autosave.changed(now);
        autosave.store(Description::default(), b"first capture".to_vec());
        autosave.flush();
        assert!(autosave.take_error().is_some());
        assert!(autosave.take_error().is_none());
        assert!(autosave.pending());
        assert_eq!(autosave.wait(now), Some(Duration::from_secs(30)));
        assert!(!autosave.due(now + Duration::from_secs(29)));
        assert!(autosave.due(now + Duration::from_secs(30)));
        std::fs::remove_file(&unsaved).unwrap();
        autosave.store(Description::default(), b"fresh capture".to_vec());
        autosave.flush();
        assert!(!autosave.pending());
        assert_eq!(autosave.wait(now + Duration::from_secs(30)), None);
        assert!(autosave.take_error().is_none());
        autosave.finish_for_test();
        drop(autosave);
        assert_eq!(orphans(&unsaved, 1)[0].bytes, b"fresh capture");
    }

    #[test]
    fn retry_backoff_caps_resets_and_keeps_ordinary_edit_timing() {
        use super::{StoreOutcome, StoreResult};
        let mut autosave = Autosave::in_directory(Some("unused".into()));
        let (outcomes, received) = std::sync::mpsc::channel();
        autosave.errors = Some(received);
        let now = Instant::now();
        for (number, seconds) in [30, 60, 120, 240, 300, 300].into_iter().enumerate() {
            autosave.retry.get_mut().latest = Some(number as u64);
            outcomes
                .send(StoreOutcome {
                    number: number as u64,
                    result: StoreResult::StorageFailed("full".into()),
                })
                .unwrap();
            assert_eq!(autosave.wait(now), Some(Duration::from_secs(seconds)));
            assert!(autosave.due(now + Duration::from_secs(seconds)));
            assert_eq!(
                autosave.take_error().as_deref(),
                (number == 0).then_some("full")
            );
        }
        autosave.changed(now);
        assert_eq!(autosave.wait(now), Some(QUIET));
        outcomes
            .send(StoreOutcome {
                number: 5,
                result: StoreResult::Stored,
            })
            .unwrap();
        autosave.drain(None);
        autosave.unwritten = None;
        outcomes
            .send(StoreOutcome {
                number: 5,
                result: StoreResult::StorageFailed("full again".into()),
            })
            .unwrap();
        assert_eq!(autosave.take_error().as_deref(), Some("full again"));
        assert_eq!(autosave.wait(now), Some(Duration::from_secs(30)));
    }

    #[test]
    fn stale_store_failures_and_cleared_copies_never_rearm() {
        use super::{StoreOutcome, StoreResult};
        let mut autosave = Autosave::in_directory(Some("unused".into()));
        let (outcomes, received) = std::sync::mpsc::channel();
        autosave.errors = Some(received);
        autosave.retry.get_mut().latest = Some(2);
        outcomes
            .send(StoreOutcome {
                number: 1,
                result: StoreResult::StorageFailed("old".into()),
            })
            .unwrap();
        assert_eq!(autosave.wait(Instant::now()), None);
        assert_eq!(autosave.take_error(), None);
        autosave.clear();
        outcomes
            .send(StoreOutcome {
                number: 2,
                result: StoreResult::StorageFailed("cleared".into()),
            })
            .unwrap();
        assert!(!autosave.pending());
        assert_eq!(autosave.take_error(), None);
    }

    #[test]
    fn a_stopped_writer_rearms_and_a_refused_submission_keeps_the_edit() {
        let directory = Directory::new("stopped-recovery-writer");
        let mut autosave = Autosave::in_directory(Some(directory.join("copies")));
        let now = Instant::now();
        autosave.changed(now);
        autosave.store_checked(Description::default(), || panic!("scripted writer stop"));
        let (_, thread) = autosave.writer.take().unwrap();
        assert!(thread.join().is_err());
        assert_eq!(autosave.wait(now), Some(Duration::from_secs(30)));
        assert!(autosave.take_error().unwrap().contains("stopped"));
        // A disconnected admission keeps the dirty state and schedules backoff.
        let mailbox = std::sync::Arc::new(super::Mailbox::default());
        mailbox.state.lock().unwrap().disconnected = true;
        let thread = std::thread::spawn(|| {});
        autosave.writer = Some((mailbox, thread));
        autosave.changed(now);
        autosave.store(Description::default(), b"retry".to_vec());
        assert!(autosave.unwritten.is_some());
        assert_eq!(autosave.wait(now), Some(Duration::from_secs(60)));
        assert!(autosave.writer.is_none());
        autosave.changed(now);
        assert_eq!(autosave.wait(now), Some(QUIET));
    }

    #[cfg(feature = "test-support")]
    #[test]
    fn a_synced_copy_reaches_the_disk_and_a_refused_sync_keeps_the_previous_copy() {
        use seeddesk_atomic_file::test_support::{with_sync, SyncKind};
        use std::cell::RefCell;
        use std::rc::Rc;
        let directory = Directory::new("synced-recovery");
        let unsaved = directory.join("unsaved");
        let mut slot = Slot::claim(&unsaved).unwrap();
        let own = std::fs::canonicalize(&unsaved).unwrap();
        let synced = Rc::new(RefCell::new(Vec::new()));
        let observed = Rc::clone(&synced);
        with_sync(
            move |kind, path| {
                let path = if kind == SyncKind::File {
                    std::fs::canonicalize(path.parent().unwrap())?
                } else {
                    path.to_owned()
                };
                observed.borrow_mut().push((kind, path));
                Ok(())
            },
            || {
                slot.store(&Description::now("ordinary", None), b"unsynced")
                    .unwrap();
                assert!(synced.borrow().is_empty(), "store keeps its old cost");
                slot.store_synced(&Description::now("kept", None), b"first")
                    .unwrap();
            },
        );
        assert_eq!(
            *synced.borrow(),
            [(SyncKind::File, own.clone()), (SyncKind::Directory, own)]
        );
        let refused = with_sync(
            |_, _| Err(std::io::Error::other("disk refused the sync")),
            || slot.store_synced(&Description::now("kept", None), b"second"),
        );
        assert!(refused.unwrap_err().contains("disk refused the sync"));
        assert!(slot.holds_copy());
        drop(slot);
        let found = super::orphans_with_notices(&unsaved);
        assert_eq!(found.orphans.len(), 1);
        assert_eq!(found.orphans[0].bytes, b"first");
        assert_eq!(found.orphans[0].description.name, "kept");
    }

    #[test]
    fn a_look_with_notices_returns_readable_copies_and_keeps_the_unreadable() {
        let directory = Directory::new("recovery-with-notices");
        let unsaved = directory.join("unsaved");
        assert!(super::orphans_with_notices(&unsaved).orphans.is_empty());
        assert!(super::orphans_with_notices(&unsaved).notices.is_empty());
        let mut good = Slot::claim(&unsaved).unwrap();
        good.store(&Description::now("good", None), b"readable")
            .unwrap();
        let mut bad = Slot::claim(&unsaved).unwrap();
        bad.store(&Description::now("bad", None), b"refused")
            .unwrap();
        let copy = bad.file(super::COPY);
        drop((good, bad));
        std::fs::remove_file(&copy).unwrap();
        std::os::unix::fs::symlink("/dev/zero", &copy).unwrap();
        let found = super::orphans_with_notices(&unsaved);
        assert_eq!(found.orphans.len(), 1);
        assert_eq!(found.orphans[0].bytes, b"readable");
        assert_eq!(found.notices.len(), 1);
        assert!(found.notices[0].contains("kept"));
        assert!(std::fs::symlink_metadata(&copy).is_ok());
        assert_eq!(
            orphans(&unsaved, 0).len(),
            0,
            "the readable copy stays claimed by the first look"
        );
    }
}
