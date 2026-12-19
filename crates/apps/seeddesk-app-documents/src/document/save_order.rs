//! Cross-process save ordering, from the person's intent to atomic publication.
//!
//! Open an [`Owner`] before a native window starts accepting saves, and retain
//! it for that window's lifetime. Capture an [`Intent`] when the person submits
//! a save, before dispatching any worker or filesystem work. Clone the owner
//! into every unresolved job and background cleanup. On the worker, admit the
//! destination, create a [`Replacing`] exactly at [`Admission::destination`]
//! with [`Replacing::create_exact`], write it, and publish it through the
//! admission. A superseded stage is discarded. Admission resolves the
//! destination once; publication follows no link put at it afterwards.
//!
//! All participating applications must use the same root. [`Owner::open`] takes
//! it explicitly; [`Service::session`] prepares the one shared session root in
//! the background. Opening an owner and admitting/publishing a save can wait on
//! storage or another process, so none belongs on the window's event thread.
//!
//! Each owner holds a kernel lease, including when it has no jobs. Admissions
//! retain that lease automatically. The first owner after all previous owners
//! and jobs have ended clears their old watermarks; a crashed process releases
//! its leases too. An owner created only for an individual job is insufficient:
//! it could disappear after a newer publication but before an older unresolved
//! intent reaches admission, allowing that old intent to replace newer data.

use crate::lock::{HeldLock, LockPurpose};
use seeddesk_atomic_file::{PinnedReplacing, ReplacementReceipt, Replacing};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    io,
    os::unix::{
        ffi::OsStrExt,
        fs::{DirBuilderExt, PermissionsExt},
    },
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex, OnceLock, PoisonError,
    },
};

/// Comparable within one running kernel session. Equal monotonic clock
/// readings use the process ID and a local sequence as a stable tie-break.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Intent {
    seconds: i64,
    nanos: i64,
    process: u32,
    sequence: u64,
}

impl Intent {
    /// Capture the submit order on the window thread, before any worker or I/O.
    #[must_use]
    pub fn capture() -> Self {
        static SEQUENCE: AtomicU64 = AtomicU64::new(0);
        let time = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
        Self {
            seconds: time.tv_sec,
            nanos: time.tv_nsec,
            process: std::process::id(),
            sequence: SEQUENCE.fetch_add(1, Ordering::Relaxed),
        }
    }
}

const REGISTRY: LockPurpose = LockPurpose::named("document_save_owner_registry");
const COHORT: LockPurpose = LockPurpose::named("document_save_owner_cohort");
const ADMISSION: LockPurpose = LockPurpose::named("document_save_admission");

/// A native window's participation in the current save-order cohort.
/// Clones share one lease, which outlives the window while jobs still need it.
#[derive(Clone, Debug)]
pub struct Owner(Arc<Lease>);

/// GUI save action prepared while its native owner is live; keep beside its destination and
/// immutable producer snapshot across deferrals.
/// Submitting later never captures a new intent, and clones retain the same intent and kernel owner
/// lease.
#[derive(Clone, Debug)]
pub struct PreparedSave(Prepared);

#[derive(Clone, Debug)]
enum Prepared {
    Native {
        owner: Owner,
        intent: Intent,
    },
    #[cfg(any(test, feature = "test-support"))]
    Scripted,
}

impl PreparedSave {
    pub fn admit(&self, path: &Path) -> io::Result<Admission> {
        match &self.0 {
            Prepared::Native { owner, intent } => owner.admit(path, *intent),
            #[cfg(any(test, feature = "test-support"))]
            Prepared::Scripted => Err(io::Error::other(
                "Controlled saves use their test executor.",
            )),
        }
    }

    pub(crate) fn intent(&self) -> Option<Intent> {
        match &self.0 {
            Prepared::Native { intent, .. } => Some(*intent),
            #[cfg(any(test, feature = "test-support"))]
            Prepared::Scripted => None,
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn scripted() -> Self {
        Self(Prepared::Scripted)
    }
}

#[derive(Debug)]
struct Lease {
    destinations: PathBuf,
    /// Whose symbolic links a destination may be resolved through.
    trusted: fn(u32) -> bool,
    _held: HeldLock,
}

/// The process's save-order startup, shared cheaply by every native window.
/// Construction, cloning, and [`Self::status`] do no filesystem work. The one
/// initialization worker holds no state mutex while it touches storage.
#[derive(Clone)]
pub struct Service(Arc<Startup>);

struct Startup {
    state: Mutex<Status>,
    root: Root,
    #[cfg(any(test, feature = "test-support"))]
    controlled: Mutex<Option<crate::saved::OperationTask<Owner>>>,
}

enum Root {
    Session,
    Explicit(PathBuf),
    #[cfg(any(test, feature = "test-support"))]
    Scripted(ServiceScript),
}

impl std::fmt::Debug for Service {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Service").finish_non_exhaustive()
    }
}

/// A snapshot of startup. Only `Ready` may capture new save intents; requests
/// made during preparation or after failure must never be retained for replay.
#[derive(Clone, Debug)]
pub enum Status {
    Preparing,
    Ready(Owner),
    Unavailable(String),
}

impl Service {
    /// Request the process's shared save-order startup once without touching storage on the caller
    /// thread; safe before window construction.
    /// The worker uses `Home::State.of_session()/seeddesk/document-save-order`.
    #[must_use]
    pub fn session() -> Self {
        static SESSION: OnceLock<Service> = OnceLock::new();
        SESSION
            .get_or_init(|| {
                let service = Self::new(Root::Session, Status::Preparing);
                service.start();
                service
            })
            .clone()
    }

    /// Inject an owner prepared off-thread at an explicit root, including for
    /// deterministic fixtures. This handle is ready immediately and starts no
    /// worker. Keep it for the lifetime of the native flow.
    #[must_use]
    pub fn from_owner(owner: Owner) -> Self {
        Self::new(
            Root::Explicit(
                owner
                    .0
                    .destinations
                    .parent()
                    .expect("the owner's root")
                    .to_owned(),
            ),
            Status::Ready(owner),
        )
    }

    fn new(root: Root, state: Status) -> Self {
        Self(Arc::new(Startup {
            root,
            state: Mutex::new(state),
            #[cfg(any(test, feature = "test-support"))]
            controlled: Mutex::new(None),
        }))
    }

    /// Read the current state without waiting for startup or storage.
    #[must_use]
    pub fn status(&self) -> Status {
        #[cfg(any(test, feature = "test-support"))]
        {
            let mut controlled = self
                .0
                .controlled
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if let Some(result) = controlled.as_ref().and_then(|task| task.poll()) {
                *controlled = None;
                *self.0.state.lock().unwrap_or_else(PoisonError::into_inner) =
                    result.map_or_else(Status::Unavailable, Status::Ready);
            }
        }
        self.0
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Capture one GUI save action only once startup is ready; memory-only, and a refusal never
    /// stores an intent for later replay.
    pub fn prepare(&self) -> Result<PreparedSave, String> {
        match self.status() {
            Status::Ready(owner) => Ok(owner.prepare()),
            Status::Preparing => Err("Saving is getting ready. Try again shortly.".into()),
            Status::Unavailable(error) => Err(format!("Saving could not get ready: {error}")),
        }
    }

    pub fn retry(&self) -> bool {
        // Settle scripted test receivers via status() before checking retry eligibility.
        let _ = self.status();
        {
            let mut state = self.0.state.lock().unwrap_or_else(PoisonError::into_inner);
            if !matches!(*state, Status::Unavailable(_)) {
                return false;
            }
            *state = Status::Preparing;
        }
        self.start();
        true
    }

    fn start(&self) {
        #[cfg(any(test, feature = "test-support"))]
        if let Root::Scripted(script) = &self.0.root {
            let (reply, receive) = std::sync::mpsc::channel();
            *self
                .0
                .controlled
                .lock()
                .unwrap_or_else(PoisonError::into_inner) =
                Some(crate::saved::OperationTask::from_receiver(receive));
            script
                .preparations
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push_back(Preparation { reply });
            return;
        }
        use std::sync::atomic::AtomicBool;
        let startup = self.0.clone();
        let stopped = self.0.clone();
        let completed = Arc::new(AtomicBool::new(false));
        let finished = completed.clone();
        let task = crate::saved::OperationTask::start(
            move || {
                let result = match &startup.root {
                    Root::Session => crate::homes::Home::State
                        .of_session()
                        .ok_or_else(|| {
                            io::Error::other("This session has no state directory for saving.")
                        })
                        .and_then(|root| Owner::open(&root.join("seeddesk/document-save-order"))),
                    Root::Explicit(root) => Owner::open(root),
                    #[cfg(any(test, feature = "test-support"))]
                    Root::Scripted(_) => {
                        unreachable!("controlled initialization uses its receiver")
                    }
                };
                *startup.state.lock().unwrap_or_else(PoisonError::into_inner) = result.map_or_else(
                    |error| Status::Unavailable(error.to_string()),
                    Status::Ready,
                );
                // The wake must not overwrite a later explicit retry after
                // this attempt has already published its result.
                finished.store(true, Ordering::Release);
                Ok(())
            },
            move || {
                if !completed.load(Ordering::Acquire) {
                    *stopped.state.lock().unwrap_or_else(PoisonError::into_inner) =
                        Status::Unavailable(
                            "The worker stopped before preparing saving. Try again.".into(),
                        );
                }
            },
        );
        if let Err(error) = task {
            *self.0.state.lock().unwrap_or_else(PoisonError::into_inner) =
                Status::Unavailable(error);
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn script_for_test() -> (Self, ServiceScript) {
        let script = ServiceScript::default();
        let service = Self::new(Root::Scripted(script.clone()), Status::Preparing);
        service.start();
        (service, script)
    }
}

#[cfg(any(test, feature = "test-support"))]
#[derive(Clone, Default)]
pub struct ServiceScript {
    preparations: Arc<Mutex<std::collections::VecDeque<Preparation>>>,
}

#[cfg(any(test, feature = "test-support"))]
impl ServiceScript {
    pub fn take_preparation(&self) -> Option<Preparation> {
        self.preparations
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop_front()
    }
}

/// One controlled startup result. Dropping it reports a stopped initializer on
/// the next status read, just as a worker that disappears without an answer does.
#[cfg(any(test, feature = "test-support"))]
pub struct Preparation {
    reply: std::sync::mpsc::Sender<Result<Owner, String>>,
}

#[cfg(any(test, feature = "test-support"))]
impl Preparation {
    pub fn finish(self, result: Result<Owner, String>) {
        self.reply
            .send(result)
            .expect("the service still owns its initializer");
    }
}

impl Owner {
    /// Capture a save on the GUI thread before any producer deferral or I/O.
    #[must_use]
    pub fn prepare(&self) -> PreparedSave {
        PreparedSave(Prepared::Native {
            owner: self.clone(),
            intent: Intent::capture(),
        })
    }

    /// Hold registry lock until the shared cohort lease exists so empty cohorts are not seen as
    /// ended.
    pub fn open(root: &Path) -> io::Result<Self> {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(root)?;
        let root = fs::canonicalize(root)?;
        // Enforce 0700 even on existing dirs or permissive umasks because tickets store real paths.
        if fs::metadata(&root)?.permissions().mode() & 0o7777 != 0o700 {
            fs::set_permissions(&root, fs::Permissions::from_mode(0o700))?;
        }
        let _registry = HeldLock::exclusive_data_for(open(&root.join("registry"))?, REGISTRY)?;
        let destinations = root.join("destinations");
        let lease_file =
            match HeldLock::try_exclusive_data_for(open(&root.join("cohort"))?, COHORT)? {
                Ok(exclusive) => {
                    // No live owner can hold a destination lock while its cohort
                    // lease is absent. Removing these inodes is safe only here.
                    match fs::remove_dir_all(&destinations) {
                        Ok(()) => {}
                        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                        Err(error) => return Err(error),
                    }
                    fs::create_dir_all(&destinations)?;
                    let file = exclusive.file().try_clone()?;
                    drop(exclusive);
                    file
                }
                Err(file) => file,
            };
        let held = HeldLock::shared_read_for(lease_file, COHORT)?;
        Ok(Self(Arc::new(Lease {
            destinations,
            trusted: super::background::own_or_system,
            _held: held,
        })))
    }

    /// Like [`Self::open`], trusting symlinks only when `trusted` accepts their owner UID, for
    /// tests unable to create links owned by another account.
    #[cfg(any(test, feature = "test-support"))]
    pub fn open_trusting_for_test(root: &Path, trusted: fn(u32) -> bool) -> io::Result<Self> {
        let owner = Self::open(root)?;
        let lease = Arc::into_inner(owner.0).expect("a new owner is not shared");
        Ok(Self(Arc::new(Lease { trusted, ..lease })))
    }

    /// Resolve the real destination and record the greatest submitted intent before staging; a late
    /// older worker never lowers that mark.
    pub fn admit(&self, path: &Path, intent: Intent) -> io::Result<Admission> {
        let destination = super::background::resolve_destination_trusting(path, self.0.trusted)
            .map_err(io::Error::other)?;
        let key = destination_key(&destination);
        let admission = Admission {
            destination,
            lock: self.0.destinations.join(format!("{key}.lock")),
            state: self.0.destinations.join(format!("{key}.json")),
            intent,
            _owner: self.clone(),
        };
        let _held = admission.hold()?;
        let mut tickets = admission.read()?;
        let bytes = admission.destination.as_os_str().as_bytes();
        if let Some((_, newest)) = tickets.entries.iter_mut().find(|(path, _)| path == bytes) {
            if intent <= *newest {
                return Ok(admission);
            }
            *newest = intent;
        } else {
            tickets.entries.push((bytes.to_vec(), intent));
        }
        seeddesk_atomic_file::write(&admission.state, serde_json::to_vec(&tickets)?)?;
        Ok(admission)
    }

    /// Admit an in-place overwrite (required by remote session filesystems) under the same resolved
    /// destination key as [`Self::admit`] so both modes order together.
    /// Write only through [`Admission::write_in_place`].
    pub fn admit_in_place(&self, path: &Path, intent: Intent) -> io::Result<Admission> {
        self.admit(path, intent)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Publication {
    #[default]
    Replace,
    /// Create only if nothing exists at the chosen free path; leaves any file that appeared
    /// meanwhile intact and fails the save.
    New,
}

#[derive(Default, Serialize, Deserialize)]
struct Tickets {
    // Full path bytes distinguish destinations even if their keys collide,
    // and preserve non-UTF-8 names without lossy conversion.
    entries: Vec<(Vec<u8>, Intent)>,
}

/// Permission to conditionally publish one real destination for one intent.
/// Holds its owner alive even if the native window closes while staging.
#[derive(Debug)]
pub struct Admission {
    destination: PathBuf,
    lock: PathBuf,
    state: PathBuf,
    intent: Intent,
    _owner: Owner,
}

impl Admission {
    /// Create stage with Replacing::create_exact; re-resolving could follow a new symlink.
    #[must_use]
    pub fn destination(&self) -> &Path {
        &self.destination
    }

    /// Atomically publish `stage` only if this intent is still newest, holding the destination lock
    /// only for check+commit (never during staging; released on death).
    /// Syncs stage and destination directory via [`Replacing::commit_synced`]; sync or other errors
    /// never let an older intent publish instead.
    pub fn publish(&self, stage: Replacing) -> io::Result<bool> {
        self.publish_as(stage, Publication::Replace)
    }

    pub fn publish_as(&self, stage: Replacing, publication: Publication) -> io::Result<bool> {
        match publication {
            Publication::Replace => self.publish_with(stage, Replacing::commit_synced),
            Publication::New => self.publish_with(stage, Replacing::commit_new_synced),
        }
    }

    /// Publish a descriptor-authorized user-file replacement under this same
    /// destination's native save order. A superseded stage is discarded.
    /// The receipt describes the held payload, never a later pathname lookup.
    pub fn publish_pinned(
        &self,
        stage: PinnedReplacing,
        publication: Publication,
    ) -> io::Result<Option<ReplacementReceipt>> {
        if stage.target() != self.destination {
            return Err(io::Error::other(self.message("save.destination_changed")));
        }
        let _held = self.hold()?;
        if !self.is_newest()? {
            return Ok(None);
        }
        let result = match publication {
            Publication::Replace => stage.commit_synced(),
            Publication::New => stage.commit_new_synced(),
        };
        result.map(Some).map_err(|error| {
            if error.kind() == io::ErrorKind::AlreadyExists {
                io::Error::new(error.kind(), self.message("save.name_taken"))
            } else {
                error
            }
        })
    }

    fn publish_with(
        &self,
        stage: Replacing,
        commit: fn(Replacing) -> io::Result<()>,
    ) -> io::Result<bool> {
        // A stage made with the link-following constructor resolved the name
        // again; one that reached somewhere else is never published there.
        if stage.target() != self.destination {
            return Err(io::Error::other(self.message("save.destination_changed")));
        }
        let _held = self.hold()?;
        if !self.is_newest()? {
            return Ok(false);
        }
        commit(stage).map_err(|error| {
            if error.kind() == io::ErrorKind::AlreadyExists {
                io::Error::new(error.kind(), self.message("save.name_taken"))
            } else {
                error
            }
        })?;
        Ok(true)
    }

    fn message(&self, key: &str) -> String {
        crate::localization::format(
            key,
            &[("name", &crate::files::display_name(&self.destination))],
        )
    }

    /// Caller's write holds the destination lock and must not re-enter admit or publish for it.
    pub fn write_in_place<T>(
        &self,
        write: impl FnOnce(&Path) -> io::Result<T>,
    ) -> io::Result<Option<T>> {
        let _held = self.hold()?;
        if !self.is_newest()? {
            return Ok(None);
        }
        write(&self.destination).map(Some)
    }

    fn is_newest(&self) -> io::Result<bool> {
        Ok(self.read()?.entries.iter().any(|(path, intent)| {
            path == self.destination.as_os_str().as_bytes() && *intent == self.intent
        }))
    }

    fn hold(&self) -> io::Result<HeldLock> {
        HeldLock::exclusive_data_for(open(&self.lock)?, ADMISSION)
    }

    fn read(&self) -> io::Result<Tickets> {
        match crate::saved::open_regular(&self.state)
            .map_err(|why| io::Error::other(why.to_string()))?
        {
            None => Ok(Tickets::default()),
            Some(file) => {
                let bytes = crate::saved::read_regular_file(file)
                    .map_err(|why| io::Error::other(why.to_string()))?;
                serde_json::from_slice(&bytes).map_err(io::Error::other)
            }
        }
    }
}

fn open(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)
}

fn destination_key(path: &Path) -> String {
    // FNV-1a makes a bounded filename, not an identity: Tickets retains the
    // entire path, so a collision only shares a short publication lock.
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for byte in path.as_os_str().as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::Directory;
    use std::io::Write;

    fn intent(sequence: u64) -> Intent {
        Intent {
            seconds: 1,
            nanos: 0,
            process: 1,
            sequence,
        }
    }

    fn stage(admission: &Admission, content: &[u8]) -> Replacing {
        let mut stage = Replacing::create(admission.destination()).unwrap();
        stage.write_all(content).unwrap();
        stage
    }

    #[test]
    fn pinned_publication_keeps_the_existing_native_save_order_and_receipt() {
        use std::os::unix::fs::MetadataExt;
        let scratch = Directory::new("document-pinned-save-order");
        let owner = Owner::open(&scratch.join("order")).unwrap();
        let path = scratch.join("note");
        seeddesk_atomic_file::write(&path, b"original").unwrap();
        let early = owner.admit(&path, intent(1)).unwrap();
        let mut old_stage = PinnedReplacing::create_exact(early.destination()).unwrap();
        old_stage.write_all(b"older").unwrap();
        let later = owner.admit(&path, intent(2)).unwrap();
        assert!(early
            .publish_pinned(old_stage, Publication::Replace)
            .unwrap()
            .is_none());
        assert_eq!(fs::read(&path).unwrap(), b"original");
        let mut stage = PinnedReplacing::create_exact(later.destination()).unwrap();
        stage.write_all(b"latest").unwrap();
        let inode = stage.file().metadata().unwrap().ino();
        let receipt = later
            .publish_pinned(stage, Publication::Replace)
            .unwrap()
            .unwrap();
        assert_eq!(receipt.metadata.ino(), inode);
        assert_eq!(fs::read(&path).unwrap(), b"latest");
    }

    #[test]
    fn pinned_new_publication_never_replaces_an_entry_that_appeared() {
        let scratch = Directory::new("document-pinned-save-new");
        let owner = Owner::open(&scratch.join("order")).unwrap();
        let path = scratch.join("note");
        let admission = owner.admit(&path, intent(1)).unwrap();
        let mut stage = PinnedReplacing::create_exact(admission.destination()).unwrap();
        stage.write_all(b"ours").unwrap();
        seeddesk_atomic_file::write(&path, b"outside").unwrap();
        assert_eq!(
            admission
                .publish_pinned(stage, Publication::New)
                .unwrap_err()
                .kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read(path).unwrap(), b"outside");
    }

    #[test]
    fn later_publication_supersedes_an_overlapping_older_stage() {
        let scratch = Directory::new("document-save-overlap");
        let owner = Owner::open(&scratch.join("order")).unwrap();
        let path = scratch.join("note");
        let earlier = owner.admit(&path, intent(1)).unwrap();
        let earlier_stage = stage(&earlier, b"earlier");
        let abandoned_stage = earlier_stage.staged_path().to_owned();
        let later = owner.admit(&path, intent(2)).unwrap();
        assert!(later.publish(stage(&later, b"later")).unwrap());
        assert!(!earlier.publish(earlier_stage).unwrap());
        assert_eq!(fs::read(path).unwrap(), b"later");
        assert!(!abandoned_stage.exists());
    }

    #[test]
    fn an_earlier_intent_resolving_after_later_publication_is_refused() {
        let scratch = Directory::new("document-save-reverse");
        let owner = Owner::open(&scratch.join("order")).unwrap();
        let path = scratch.join("note");
        let later = owner.admit(&path, intent(2)).unwrap();
        assert!(later.publish(stage(&later, b"later")).unwrap());
        drop(later);
        let earlier = owner.admit(&path, intent(1)).unwrap();
        assert!(!earlier.publish(stage(&earlier, b"earlier")).unwrap());
        assert_eq!(fs::read(path).unwrap(), b"later");
    }

    #[test]
    fn a_later_failed_save_still_supersedes_an_older_stage() {
        let scratch = Directory::new("document-save-abandoned");
        let owner = Owner::open(&scratch.join("order")).unwrap();
        let path = scratch.join("note");
        seeddesk_atomic_file::write(&path, b"original").unwrap();
        let earlier = owner.admit(&path, intent(1)).unwrap();
        let earlier_stage = stage(&earlier, b"earlier");
        let later = owner.admit(&path, intent(2)).unwrap();
        drop(stage(&later, b"incomplete later save"));
        drop(later);
        assert!(!earlier.publish(earlier_stage).unwrap());
        assert_eq!(fs::read(path).unwrap(), b"original");
    }

    #[test]
    fn symlink_parent_aliases_share_the_real_destination() {
        let scratch = Directory::new("document-save-alias");
        let real = scratch.join("real");
        fs::create_dir(&real).unwrap();
        let alias = scratch.join("alias");
        std::os::unix::fs::symlink(&real, &alias).unwrap();
        let owner = Owner::open(&scratch.join("order")).unwrap();
        let earlier = owner.admit(&real.join("note"), intent(1)).unwrap();
        let earlier_stage = stage(&earlier, b"earlier");
        let later = owner.admit(&alias.join("note"), intent(2)).unwrap();
        assert_eq!(earlier.destination(), later.destination());
        assert!(later.publish(stage(&later, b"later")).unwrap());
        assert!(!earlier.publish(earlier_stage).unwrap());
        assert_eq!(fs::read(real.join("note")).unwrap(), b"later");
    }

    fn exact_stage(admission: &Admission, content: &[u8]) -> Replacing {
        let mut stage = Replacing::create_exact(admission.destination()).unwrap();
        stage.write_all(content).unwrap();
        stage
    }

    fn message(key: &str, name: &str) -> String {
        crate::localization::format(key, &[("name", name)])
    }

    #[test]
    fn a_link_put_at_the_name_after_admission_is_replaced_not_followed() {
        let scratch = Directory::new("document-save-swapped-link");
        let elsewhere = scratch.join("bashrc");
        seeddesk_atomic_file::write(&elsewhere, b"the person's own file").unwrap();
        let path = scratch.join("pic.png");
        seeddesk_atomic_file::write(&path, b"old picture").unwrap();
        let owner = Owner::open(&scratch.join("order")).unwrap();
        let admission = owner.admit(&path, intent(1)).unwrap();
        let pending = exact_stage(&admission, b"new picture");
        // Another account swaps the picture for a link while it is encoded.
        fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &path).unwrap();

        assert!(admission.publish(pending).unwrap());

        assert!(fs::symlink_metadata(&path).unwrap().file_type().is_file());
        assert_eq!(fs::read(&path).unwrap(), b"new picture");
        assert_eq!(fs::read(&elsewhere).unwrap(), b"the person's own file");
    }

    #[test]
    fn a_stage_that_followed_a_link_put_there_after_admission_is_never_published() {
        let scratch = Directory::new("document-save-followed-link");
        let elsewhere = scratch.join("bashrc");
        seeddesk_atomic_file::write(&elsewhere, b"the person's own file").unwrap();
        let path = scratch.join("pic.png");
        let owner = Owner::open(&scratch.join("order")).unwrap();
        let admission = owner.admit(&path, intent(1)).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &path).unwrap();
        // An app still staging with the link-following constructor.
        let pending = stage(&admission, b"new picture");

        let error = admission.publish(pending).unwrap_err();

        assert_eq!(
            error.to_string(),
            message("save.destination_changed", "pic.png")
        );
        assert_eq!(fs::read(&elsewhere).unwrap(), b"the person's own file");
        assert_eq!(fs::read_dir(&scratch.path).unwrap().count(), 3);
    }

    #[test]
    fn a_name_chosen_free_is_created_and_what_appeared_there_is_left_alone() {
        let scratch = Directory::new("document-save-free-name");
        let owner = Owner::open(&scratch.join("order")).unwrap();
        let free = scratch.join("free.png");
        let admission = owner.admit(&free, intent(1)).unwrap();
        assert!(admission
            .publish_as(exact_stage(&admission, b"mine"), Publication::New)
            .unwrap());
        assert_eq!(fs::read(&free).unwrap(), b"mine");

        let taken = scratch.join("taken.png");
        let admission = owner.admit(&taken, intent(2)).unwrap();
        let pending = exact_stage(&admission, b"mine");
        seeddesk_atomic_file::write(&taken, b"theirs").unwrap();

        let error = admission.publish_as(pending, Publication::New).unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(error.to_string(), message("save.name_taken", "taken.png"));
        assert_eq!(fs::read(&taken).unwrap(), b"theirs");
    }

    #[test]
    fn the_persons_own_link_still_writes_the_file_it_names_and_stays_a_link() {
        let scratch = Directory::new("document-save-own-link");
        let real = scratch.join("real.png");
        seeddesk_atomic_file::write(&real, b"old").unwrap();
        let link = scratch.join("link.png");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let owner = Owner::open(&scratch.join("order")).unwrap();
        let admission = owner.admit(&link, intent(1)).unwrap();
        assert_eq!(admission.destination(), fs::canonicalize(&real).unwrap());

        assert!(admission.publish(exact_stage(&admission, b"new")).unwrap());

        assert_eq!(fs::read(&real).unwrap(), b"new");
        assert!(fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink());
    }

    #[test]
    fn a_link_another_account_made_is_refused_at_admission() {
        let scratch = Directory::new("document-save-foreign-link");
        // The scratch folder's own path may pass through links of the machine.
        let base = fs::canonicalize(&scratch.path).unwrap();
        let elsewhere = base.join("bashrc");
        seeddesk_atomic_file::write(&elsewhere, b"the person's own file").unwrap();
        let shared = base.join("shared");
        fs::create_dir(&shared).unwrap();
        let planted = shared.join("pic.png");
        std::os::unix::fs::symlink(&elsewhere, &planted).unwrap();
        // A test cannot make a link another account owns; trust no owner.
        let owner = Owner::open_trusting_for_test(&scratch.join("order"), |_| false).unwrap();

        let error = owner.admit(&planted, intent(1)).unwrap_err();

        assert_eq!(
            error.to_string(),
            message("save.link_of_another_account", "pic.png")
        );
        assert_eq!(fs::read(&elsewhere).unwrap(), b"the person's own file");
        let plain = owner.admit(&shared.join("new.png"), intent(2)).unwrap();
        assert!(plain.publish(exact_stage(&plain, b"new")).unwrap());
    }

    #[test]
    fn another_destination_finishes_while_one_stage_is_pending() {
        let scratch = Directory::new("document-save-independent");
        let owner = Owner::open(&scratch.join("order")).unwrap();
        let first = owner.admit(&scratch.join("first"), intent(1)).unwrap();
        let pending = stage(&first, b"first");
        let second = owner.admit(&scratch.join("second"), intent(2)).unwrap();
        assert!(second.publish(stage(&second, b"second")).unwrap());
        assert_eq!(fs::read(second.destination()).unwrap(), b"second");
        assert!(first.publish(pending).unwrap());
        assert_eq!(fs::read(first.destination()).unwrap(), b"first");
    }

    #[test]
    fn an_empty_native_owner_keeps_the_cohort_watermarks() {
        let scratch = Directory::new("document-save-empty-owners");
        let root = scratch.join("order");
        let idle = Owner::open(&root).unwrap();
        let active = Owner::open(&root).unwrap();
        let path = scratch.join("note");
        let later = active.admit(&path, intent(2)).unwrap();
        assert!(later.publish(stage(&later, b"later")).unwrap());
        drop(later);
        drop(active);
        let next = Owner::open(&root).unwrap();
        let earlier = next.admit(&path, intent(1)).unwrap();
        assert!(!earlier.publish(stage(&earlier, b"earlier")).unwrap());
        assert_eq!(fs::read(path).unwrap(), b"later");
        drop(idle);
    }

    #[test]
    fn a_retained_admission_keeps_the_cohort_after_its_native_owner_closes() {
        let scratch = Directory::new("document-save-admission-lease");
        let root = scratch.join("order");
        let owner = Owner::open(&root).unwrap();
        let path = scratch.join("note");
        let later = owner.admit(&path, intent(2)).unwrap();
        assert!(later.publish(stage(&later, b"later")).unwrap());
        drop(owner);
        let next = Owner::open(&root).unwrap();
        let earlier = next.admit(&path, intent(1)).unwrap();
        assert!(!earlier.publish(stage(&earlier, b"earlier")).unwrap());
        assert_eq!(fs::read(path).unwrap(), b"later");
        drop(later);
    }

    #[test]
    fn an_unresolved_jobs_owner_clone_keeps_the_cohort() {
        let scratch = Directory::new("document-save-job-lease");
        let root = scratch.join("order");
        let owner = Owner::open(&root).unwrap();
        let unresolved_job = owner.clone();
        let path = scratch.join("note");
        let later = owner.admit(&path, intent(2)).unwrap();
        assert!(later.publish(stage(&later, b"later")).unwrap());
        drop(later);
        drop(owner);
        let next = Owner::open(&root).unwrap();
        let earlier = unresolved_job.admit(&path, intent(1)).unwrap();
        assert!(!earlier.publish(stage(&earlier, b"earlier")).unwrap());
        assert_eq!(fs::read(path).unwrap(), b"later");
        drop(next);
    }

    #[test]
    fn a_new_cohort_reclaims_stale_metadata_without_changing_saved_content() {
        let scratch = Directory::new("document-save-cohort-reclaim");
        let root = scratch.join("order");
        let path = scratch.join("note");
        let previous = Owner::open(&root).unwrap();
        let later = previous.admit(&path, intent(9)).unwrap();
        assert!(later.publish(stage(&later, b"previous cohort")).unwrap());
        drop(later);
        drop(previous);
        // A killed process leaves precisely these unlocked files. Also leave
        // an incomplete metadata stage, as death during atomic writing can.
        let stale = root.join("destinations/crash-leftover");
        seeddesk_atomic_file::write(&stale, b"partial old metadata").unwrap();
        let next = Owner::open(&root).unwrap();
        assert!(!stale.exists());
        assert_eq!(fs::read(&path).unwrap(), b"previous cohort");
        let fresh = next.admit(&path, intent(1)).unwrap();
        assert!(fresh.publish(stage(&fresh, b"new cohort")).unwrap());
        assert_eq!(fs::read(path).unwrap(), b"new cohort");
    }

    #[test]
    fn equal_clock_readings_use_process_then_sequence_as_the_tie_break() {
        let first = intent(1);
        let next_sequence = intent(2);
        let next_process = Intent {
            process: 2,
            ..first
        };
        let next_nanos = Intent { nanos: 1, ..first };
        let next_second = Intent {
            seconds: 2,
            ..first
        };
        assert!(first < next_sequence);
        assert!(next_sequence < next_process);
        assert!(next_process < next_nanos);
        assert!(next_nanos < next_second);
    }

    #[test]
    fn the_metadata_root_is_private_including_when_it_already_exists() {
        let scratch = Directory::new("document-save-private");
        let root = scratch.join("new-order");
        let owner = Owner::open(&root).unwrap();
        assert_eq!(
            fs::metadata(&root).unwrap().permissions().mode() & 0o777,
            0o700
        );
        drop(owner);
        fs::set_permissions(&root, fs::Permissions::from_mode(0o755)).unwrap();
        let _owner = Owner::open(&root).unwrap();
        assert_eq!(
            fs::metadata(root).unwrap().permissions().mode() & 0o777,
            0o700
        );
    }

    #[test]
    fn a_ready_service_retains_its_native_owner_without_an_initialization_worker() {
        let scratch = Directory::new("document-save-service");
        let root = scratch.join("order");
        let owner = Owner::open(&root).unwrap();
        let path = scratch.join("note");
        let later = owner.admit(&path, intent(2)).unwrap();
        assert!(later.publish(stage(&later, b"later")).unwrap());
        let service = Service::from_owner(owner);
        let clone = service.clone();
        drop(service);
        drop(later);
        assert!(!clone.retry(), "ready services never start another worker");
        let Status::Ready(owner) = clone.status() else {
            panic!("the explicitly injected owner is ready immediately")
        };
        let earlier = owner.admit(&path, intent(1)).unwrap();
        assert!(!earlier.publish(stage(&earlier, b"earlier")).unwrap());
        assert_eq!(fs::read(path).unwrap(), b"later");
    }

    #[test]
    fn controlled_startup_stays_unavailable_until_an_explicit_retry_settles() {
        let (service, script) = Service::script_for_test();
        let first = script.take_preparation().unwrap();
        assert!(matches!(service.status(), Status::Preparing));
        assert!(!service.retry());
        assert!(script.take_preparation().is_none());
        first.finish(Err("state directory is unavailable".into()));
        assert!(
            matches!(service.status(), Status::Unavailable(error) if error == "state directory is unavailable")
        );
        assert!(matches!(service.status(), Status::Unavailable(_)));
        assert!(script.take_preparation().is_none(), "polling never retries");
        assert!(service.retry());
        let second = script.take_preparation().unwrap();
        assert!(matches!(service.status(), Status::Preparing));
        second.finish(Err("still unavailable".into()));
        assert!(
            matches!(service.status(), Status::Unavailable(error) if error == "still unavailable")
        );
        assert!(service.retry());
        let third = script.take_preparation().unwrap();
        let directory = Directory::new("document-service-retry");
        third.finish(Ok(Owner::open(&directory.join("order")).unwrap()));
        assert!(matches!(service.status(), Status::Ready(_)));
        assert!(!service.retry());
        assert!(script.take_preparation().is_none());
    }

    #[test]
    fn a_stopped_controlled_initializer_reports_failure_without_retrying() {
        let (service, script) = Service::script_for_test();
        drop(script.take_preparation().unwrap());
        assert!(matches!(service.status(), Status::Unavailable(_)));
        assert!(matches!(service.status(), Status::Unavailable(_)));
        assert!(script.take_preparation().is_none());
    }

    #[test]
    fn synced_publication_uses_the_same_ticket_and_discards_a_superseded_stage() {
        let directory = Directory::new("document-save-synced");
        let owner = Owner::open(&directory.join("order")).unwrap();
        let path = directory.join("note");
        seeddesk_atomic_file::write(&path, b"original").unwrap();
        let earlier = owner.admit(&path, intent(1)).unwrap();
        let pending = stage(&earlier, b"earlier");
        let abandoned = pending.staged_path().to_owned();
        let later = owner.admit(&path, intent(2)).unwrap();
        assert!(!earlier.publish(pending).unwrap());
        assert!(!abandoned.exists());
        assert_eq!(fs::read(&path).unwrap(), b"original");
        assert!(later.publish(stage(&later, b"durable later")).unwrap());
        assert_eq!(fs::read(path).unwrap(), b"durable later");
    }

    fn overwrite(destination: &Path, content: &[u8]) -> io::Result<usize> {
        #[allow(clippy::disallowed_methods)]
        // atomic-write: exempt the in-place writes these tests order
        fs::write(destination, content)?;
        Ok(content.len())
    }

    #[test]
    fn an_older_in_place_write_after_a_newer_admission_never_runs() {
        let scratch = Directory::new("document-save-in-place-superseded");
        let owner = Owner::open(&scratch.join("order")).unwrap();
        let path = scratch.join("note");
        seeddesk_atomic_file::write(&path, b"original").unwrap();
        let earlier = owner.admit_in_place(&path, intent(1)).unwrap();
        let later = owner.admit_in_place(&path, intent(2)).unwrap();
        let mut ran = false;
        let refused = earlier
            .write_in_place(|destination| {
                ran = true;
                overwrite(destination, b"earlier")
            })
            .unwrap();
        assert_eq!(refused, None);
        assert!(!ran, "a superseded in-place write never touches the file");
        assert_eq!(fs::read(&path).unwrap(), b"original");
        let written = later
            .write_in_place(|destination| overwrite(destination, b"later"))
            .unwrap();
        assert_eq!(written, Some(5));
        assert_eq!(fs::read(path).unwrap(), b"later");
    }

    #[test]
    fn an_earlier_in_place_intent_resolving_after_a_later_write_is_refused() {
        let scratch = Directory::new("document-save-in-place-reverse");
        let owner = Owner::open(&scratch.join("order")).unwrap();
        let path = scratch.join("note");
        let later = owner.admit_in_place(&path, intent(2)).unwrap();
        assert!(later
            .write_in_place(|destination| overwrite(destination, b"later"))
            .unwrap()
            .is_some());
        drop(later);
        let earlier = owner.admit_in_place(&path, intent(1)).unwrap();
        assert!(earlier
            .write_in_place(|_| -> io::Result<()> { panic!("superseded write ran") })
            .unwrap()
            .is_none());
        assert_eq!(fs::read(path).unwrap(), b"later");
    }

    #[test]
    fn in_place_and_staged_saves_of_one_destination_share_its_order() {
        let scratch = Directory::new("document-save-in-place-mixed");
        let real = scratch.join("real");
        fs::create_dir(&real).unwrap();
        let alias = scratch.join("alias");
        std::os::unix::fs::symlink(&real, &alias).unwrap();
        let owner = Owner::open(&scratch.join("order")).unwrap();
        let staged = owner.admit(&real.join("note"), intent(1)).unwrap();
        let pending = stage(&staged, b"staged earlier");
        let in_place = owner
            .admit_in_place(&alias.join("note"), intent(2))
            .unwrap();
        assert_eq!(staged.destination(), in_place.destination());
        assert!(in_place
            .write_in_place(|destination| overwrite(destination, b"in place later"))
            .unwrap()
            .is_some());
        assert!(!staged.publish(pending).unwrap());
        let newest = owner.admit(&real.join("note"), intent(3)).unwrap();
        assert!(newest.publish(stage(&newest, b"staged newest")).unwrap());
        assert!(in_place
            .write_in_place(|_| -> io::Result<()> { panic!("superseded write ran") })
            .unwrap()
            .is_none());
        assert_eq!(fs::read(real.join("note")).unwrap(), b"staged newest");
    }

    #[test]
    fn an_in_place_write_holds_only_its_own_destination_lock() {
        const PROBE: LockPurpose = LockPurpose::named("document_save_admission_probe");
        let scratch = Directory::new("document-save-in-place-independent");
        let owner = Owner::open(&scratch.join("order")).unwrap();
        let first = owner
            .admit_in_place(&scratch.join("first"), intent(1))
            .unwrap();
        let second = owner
            .admit_in_place(&scratch.join("second"), intent(2))
            .unwrap();
        let nested = first
            .write_in_place(|destination| {
                assert!(
                    HeldLock::is_held_elsewhere_for(open(&first.lock)?, PROBE)?,
                    "the whole write runs under its destination lock"
                );
                assert!(!HeldLock::is_held_elsewhere_for(
                    open(&second.lock)?,
                    PROBE
                )?);
                let other = second.write_in_place(|other| overwrite(other, b"second"))?;
                overwrite(destination, b"first")?;
                Ok(other)
            })
            .unwrap();
        assert_eq!(nested, Some(Some(6)));
        assert_eq!(fs::read(first.destination()).unwrap(), b"first");
        assert_eq!(fs::read(second.destination()).unwrap(), b"second");
        assert!(!HeldLock::is_held_elsewhere_for(open(&first.lock).unwrap(), PROBE).unwrap());
    }

    #[test]
    fn a_prepared_producer_keeps_its_original_intent_and_owner_through_delay() {
        let directory = Directory::new("document-save-prepared");
        let root = directory.join("order");
        let path = directory.join("note");
        let owner = Owner::open(&root).unwrap();
        let earlier = owner.prepare();
        let later = owner.prepare();
        let admission = later.admit(&path).unwrap();
        assert!(admission
            .publish(stage(&admission, b"later action"))
            .unwrap());
        drop(admission);
        drop(later);
        drop(owner);
        let _new_native_owner = Owner::open(&root).unwrap();
        let delayed = earlier.admit(&path).unwrap();
        assert!(!delayed
            .publish(stage(&delayed, b"old producer resumed"))
            .unwrap());
        assert_eq!(fs::read(path).unwrap(), b"later action");
    }
}
