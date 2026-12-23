//! No keyring call runs on the UI thread because slow or missing IPC would freeze the window.
//! Uses two threads and two bus connections because one connection cannot wait on signals and send
//! calls simultaneously.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::{Duration, Instant};

use seeddesk_app_services::dbus::{Connection, Message, Value, MESSAGE_TYPE_SIGNAL};
use seeddesk_app_storage::lock::{HeldLock, LockPurpose};
// Answers go back on the window's event loop rather than on an ordinary
// channel, because the loop is what wakes the window to draw them.
use seeddesk_app_window::shell::calloop::channel::Sender as Answers;

use crate::pages::keyrings::model::{Contents, Item, Keyring};
pub use crate::pages::keyrings::secrets::AttributeChange;
use crate::pages::keyrings::secrets::{self, Failure, Merged};

/// 20s call timeout: shorter than the shared client's multi-minute passphrase-prompt default
/// because this app never opens prompts or sends keyring passwords.
pub const CALL_TIMEOUT: Duration = Duration::from_secs(20);
/// How long the watching thread blocks on the bus between looks at whether it
/// is still wanted.
const WATCH_TICK: Duration = Duration::from_secs(2);
/// What the lock two Settings windows share while one of them reads, merges
/// and writes an item's attributes is held for.
const ATTRIBUTES: LockPurpose = LockPurpose::named("settings_keyring_attributes");
/// That lock's file, in Settings' own state directory.
const ATTRIBUTES_LOCK: &str = "keyring-attributes.lock";

/// A secret on its way between the window and the keyring, wiped wherever it ends: delivered,
/// refused, or left in a queue nobody reads any more.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Private(String);

impl Private {
    /// The text itself, for an owner that wipes it.
    pub fn into_text(mut self) -> String {
        std::mem::take(&mut self.0)
    }
}

impl From<String> for Private {
    fn from(text: String) -> Self {
        Self(text)
    }
}

impl std::ops::Deref for Private {
    type Target = str;
    fn deref(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Private {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Private(…)")
    }
}

impl Drop for Private {
    fn drop(&mut self) {
        secrets::wipe_text(&mut self.0);
        #[cfg(test)]
        tests::WIPED.with(|wiped| wiped.set(wiped.get() + 1));
    }
}

#[cfg(test)]
impl From<&str> for Private {
    fn from(text: &str) -> Self {
        Self(text.to_owned())
    }
}

#[cfg(test)]
impl PartialEq<str> for Private {
    fn eq(&self, other: &str) -> bool {
        self.0 == other
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LabelEdit {
    pub before: String,
    pub after: String,
}

/// `before` is the value when the form was filled (`None` if absent), used on retry to detect
/// whether another writer changed that attribute meanwhile.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttributeEdit {
    pub change: AttributeChange,
    pub before: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SaveFailure {
    /// The keyring said no. Nothing more is tried; the form keeps the edits.
    Failed(Failure),
    /// The keyring could not be reached, so nothing more was sent. The worker
    /// tries again once it answers, unless the window takes it back first.
    Waiting(Failure),
    /// The keyring stopped answering partway, so the edits may or may not be
    /// stored. The worker reads the item once it answers and reports again.
    Unsettled(Failure),
    /// While this save waited, a name or attribute it writes was changed
    /// elsewhere, so it was not written again. Part of it may already be
    /// stored from before it had to wait.
    Overtaken,
    /// The secret does not match what was written and prior secrets are never retained, so
    /// concurrent edits vs. unsent writes are indistinguishable; not retried, though part of the
    /// save may already be stored.
    Unconfirmed,
    /// An attribute this save adds is already stored under that name.
    Occupied,
}

impl SaveFailure {
    #[must_use]
    pub fn reason(self) -> crate::service_locale::DeferredText {
        match self {
            Self::Failed(failure) | Self::Waiting(failure) | Self::Unsettled(failure) => {
                failure.owned_message().into()
            }
            Self::Overtaken => crate::service_locale::deferred(
                "This item was changed elsewhere while the save waited, so the save was stopped \
                 and may be incomplete. Your changes are still here; press Save again to save \
                 them.",
                &[],
            ),
            Self::Unconfirmed => crate::service_locale::deferred(
                "The save could not be confirmed. Your changes are still here; press Save again \
                 to save them.",
                &[],
            ),
            Self::Occupied => crate::service_locale::deferred(
                "An attribute with that name is already stored. Choose a different name; no \
                 attribute has been removed.",
                &[],
            ),
        }
    }
}

/// Arbitrates cross-thread races between worker retries and window cancellations: both sides remove
/// the save ID under the mutex so at most one wins and a revoked save is never retried.
#[derive(Clone, Debug, Default)]
pub struct RetryGate(Arc<Mutex<BTreeSet<u64>>>);

impl RetryGate {
    fn waiting(&self) -> std::sync::MutexGuard<'_, BTreeSet<u64>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn wait(&self, id: u64) {
        self.waiting().insert(id);
    }

    pub(super) fn claim(&self, id: u64) -> bool {
        self.waiting().remove(&id)
    }

    /// Take back a save that is waiting to be tried again. True when it was
    /// still waiting, so it will never be written; false when the worker took
    /// it first, and its answer is on the way.
    pub fn revoke(&self, id: u64) -> bool {
        self.waiting().remove(&id)
    }
}

/// One item save asked of the worker: its changed label, its changed
/// attributes, and — when it was read and edited — its secret.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SaveRequest {
    pub id: u64,
    pub item: String,
    pub label: Option<LabelEdit>,
    pub attributes: Vec<AttributeEdit>,
    pub secret: Option<Private>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Retained {
    save: SaveRequest,
    /// Whether the keyring may have written it before it stopped answering.
    unsettled: bool,
}

#[derive(Default)]
struct HeldSaves(BTreeMap<String, Retained>);

impl HeldSaves {
    fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    fn hold(&mut self, gate: &RetryGate, retained: Retained) {
        if !retained.unsettled {
            gate.wait(retained.save.id);
        }
        self.0.insert(retained.save.item.clone(), retained);
    }

    /// Only another Save of the same item can supersede a held write.
    fn supersede(&mut self, gate: &RetryGate, item: &str, replacement: u64) -> Option<Update> {
        let old = self.0.remove(item)?;
        gate.claim(old.save.id);
        (old.save.id != replacement).then_some(Update::Superseded {
            id: old.save.id,
            item: old.save.item,
        })
    }

    fn fail_all(&mut self, gate: &RetryGate, failure: Failure) -> Vec<Update> {
        std::mem::take(&mut self.0)
            .into_values()
            .map(|retained| {
                gate.claim(retained.save.id);
                Update::Saved {
                    id: retained.save.id,
                    item: retained.save.item,
                    result: Err(SaveFailure::Failed(failure)),
                }
            })
            .collect()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    /// `selected: None` re-reads the previously selected keyring; the bus-watching thread sends
    /// `None` because it does not know which keyring is open, and omitting items would clear the
    /// open column.
    Read {
        user_action: bool,
        selected: Option<String>,
    },
    /// Read one item's secret, which is the only call that ever fetches one.
    Reveal {
        id: u64,
        item: String,
    },
    Save(SaveRequest),
    NewItem {
        id: u64,
        collection: String,
        label: String,
        attributes: Vec<(String, String)>,
        secret: Private,
    },
    DeleteItem {
        item: String,
    },
    DeleteKeyring {
        collection: String,
    },
    Lock {
        collection: String,
    },
    MakeDefault {
        collection: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Update {
    Contents(Box<Contents>, bool),
    Secret {
        id: u64,
        item: String,
        result: Result<Private, Failure>,
    },
    Superseded {
        id: u64,
        item: String,
    },
    Saved {
        id: u64,
        item: String,
        result: Result<(), SaveFailure>,
    },
    /// A read failed; the previous contents remain visible as unreadable.
    ReadFailed(Failure),
    Done(crate::service_locale::DeferredText),
    Failed(crate::service_locale::DeferredText),
    NoService,
    /// One item was made, and it is the one to select.
    Made {
        id: u64,
        result: Result<String, Failure>,
    },
}

/// Headless keyring state machine owning the D-Bus session without any window dependency so tests
/// can drive it directly.
pub struct Worker {
    connection: Connection,
    session: String,
    selected: Option<String>,
    retry_read: bool,
    reading_from_input: bool,
    read_failure: Option<Failure>,
    retry_save: HeldSaves,
    gate: RetryGate,
    /// The lock file Settings windows share while changing attributes; none
    /// when this session has no home to keep one in.
    attribute_lock: Option<PathBuf>,
}

impl Worker {
    /// Opens a keyring session; returns `Failure::NoService` when nothing answers as a keyring and
    /// `Failure::Unreachable` when it starts but never finishes.
    pub fn open(mut connection: Connection, timeout: Duration) -> Result<Self, Failure> {
        connection
            .set_read_timeout(timeout)
            .map_err(|_| Failure::Unreachable)?;
        let session = secrets::open_session(&mut connection)?;
        Ok(Self {
            connection,
            session,
            selected: None,
            retry_read: false,
            reading_from_input: false,
            read_failure: None,
            retry_save: HeldSaves::default(),
            gate: RetryGate::default(),
            attribute_lock: None,
        })
    }

    #[must_use]
    pub fn with_gate(mut self, gate: RetryGate) -> Self {
        self.gate = gate;
        self
    }

    #[must_use]
    pub fn with_attribute_lock(mut self, path: PathBuf) -> Self {
        self.attribute_lock = Some(path);
        self
    }

    /// Executes one command; mutating commands end with a fresh read so the window never has to
    /// guess at what its action did.
    #[must_use]
    pub fn run(&mut self, command: Command) -> Vec<Update> {
        // Mutation commands are the person's explicit actions; only Read can
        // originate from observation. Recovery overrides this for its turn.
        self.reading_from_input = !matches!(
            &command,
            Command::Read {
                user_action: false,
                ..
            }
        );
        self.run_inner(command)
    }

    fn run_background(&mut self, command: Command) -> Vec<Update> {
        self.reading_from_input = false;
        self.run_inner(command)
    }

    fn run_inner(&mut self, command: Command) -> Vec<Update> {
        match command {
            Command::Read { selected, .. } => {
                let selected = selected.or_else(|| self.selected.clone());
                self.read(selected.as_deref())
            }
            Command::Reveal { id, item } => {
                let result = secrets::secret(&mut self.connection, &self.session.clone(), &item)
                    .map(Private::from);
                vec![Update::Secret { id, item, result }]
            }
            Command::Save(request) => {
                let mut updates: Vec<_> = self
                    .retry_save
                    .supersede(&self.gate, &request.item, request.id)
                    .into_iter()
                    .collect();
                updates.extend(self.save(request));
                updates
            }
            Command::NewItem {
                id,
                collection,
                label,
                attributes,
                secret,
            } => {
                let session = self.session.clone();
                match secrets::create_item(
                    &mut self.connection,
                    &collection,
                    &session,
                    &label,
                    &attributes,
                    &secret,
                ) {
                    Ok(made) => {
                        vec![
                            Update::Made {
                                id,
                                result: Ok(made),
                            },
                            Update::Done(crate::service_locale::deferred(
                                "The new item is in the keyring.",
                                &[],
                            )),
                        ]
                    }
                    Err(failure) => {
                        let mut updates = vec![Update::Made {
                            id,
                            result: Err(failure),
                        }];
                        updates.extend(self.complain(failure, "add that item"));
                        updates
                    }
                }
            }
            Command::DeleteItem { item } => {
                let collection = collection_of(&item);
                match secrets::delete_item(&mut self.connection, &item) {
                    Ok(()) => {
                        self.and_read("That item is out of the keyring.", collection.as_deref())
                    }
                    Err(failure) => {
                        let mut updates = self.complain(failure, "delete that item");
                        updates.extend(self.read(collection.as_deref()));
                        updates
                    }
                }
            }
            Command::DeleteKeyring { collection } => {
                match secrets::delete_collection(&mut self.connection, &collection) {
                    Ok(()) => self.and_read("That keyring is gone.", None),
                    Err(failure) => self.complain(failure, "delete that keyring"),
                }
            }
            Command::Lock { collection } => {
                match secrets::lock(&mut self.connection, &collection) {
                    Ok(()) => self.and_read("That keyring is locked.", Some(&collection)),
                    Err(failure) => self.complain(failure, "lock that keyring"),
                }
            }
            Command::MakeDefault { collection } => {
                match secrets::set_default(&mut self.connection, &collection) {
                    Ok(()) => self.and_read(
                        "That keyring is the one this machine opens by default now.",
                        Some(&collection),
                    ),
                    Err(failure) => self.complain(failure, "make that keyring the default one"),
                }
            }
        }
    }

    /// Secrets are written only if previously revealed so unread secrets are never silently
    /// emptied.
    /// Attributes are merged into current item state rather than replaced to preserve unrelated
    /// concurrent edits.
    fn save(&mut self, request: SaveRequest) -> Vec<Update> {
        let (id, item) = (request.id, request.item.clone());
        let result = match self.write(&request) {
            Ok(()) => Ok(()),
            Err(Stop::Occupied) => Err(SaveFailure::Occupied),
            Err(Stop::Failure(failure)) if !temporary(failure) => Err(SaveFailure::Failed(failure)),
            Err(Stop::Failure(failure)) => {
                // The service had no owner for the call: nothing more of this
                // save reached it. Anything else may have been written before
                // the answer was lost.
                let unsettled = failure != Failure::NoService;
                self.hold(Retained {
                    save: request,
                    unsettled,
                });
                return self.finish_save(
                    id,
                    item,
                    Err(deferred_save_failure(failure, unsettled)),
                    false,
                );
            }
        };
        self.finish_save(id, item, result, true)
    }

    fn finish_save(
        &mut self,
        id: u64,
        item: String,
        result: Result<(), SaveFailure>,
        read: bool,
    ) -> Vec<Update> {
        let collection = read.then(|| collection_of(&item)).flatten();
        let mut updates = vec![Update::Saved { id, item, result }];
        if read {
            updates.extend(self.read(collection.as_deref()));
        }
        updates
    }

    fn write(&mut self, request: &SaveRequest) -> Result<(), Stop> {
        if let Some(label) = &request.label {
            secrets::set_item_label(&mut self.connection, &request.item, &label.after)?;
        }
        if !request.attributes.is_empty() {
            let changes: Vec<_> = request
                .attributes
                .iter()
                .map(|edit| edit.change.clone())
                .collect();
            let _held = self.lock_attributes();
            if let Merged::Occupied(_) =
                secrets::patch_item_attributes(&mut self.connection, &request.item, &changes)?
            {
                return Err(Stop::Occupied);
            }
        }
        if let Some(secret) = &request.secret {
            let session = self.session.clone();
            secrets::set_secret(&mut self.connection, &session, &request.item, secret)?;
        }
        Ok(())
    }

    /// Take the lock Settings windows share while one of them reads, merges
    /// and writes attributes, so two never merge into the same old reading.
    /// Without it the merge still happens, just not serialized.
    fn lock_attributes(&self) -> Option<HeldLock> {
        let path = self.attribute_lock.as_ref()?;
        if let Some(directory) = path.parent() {
            std::fs::create_dir_all(directory).ok()?;
        }
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(path)
            .ok()?;
        HeldLock::exclusive_for(file, ATTRIBUTES).ok()
    }

    fn hold(&mut self, retained: Retained) {
        self.retry_save.hold(&self.gate, retained);
    }

    /// Re-reads each held item before retrying: already-applied saves succeed, untouched items
    /// rewrite, label/attribute conflicts report Overtaken, and secret mismatches report
    /// Unconfirmed.
    /// Read-then-write is non-atomic, so concurrent writes in between are not detected.
    fn retry(&mut self) -> Vec<Update> {
        self.reading_from_input = false;
        let mut updates = Vec::new();
        for retained in std::mem::take(&mut self.retry_save.0).into_values() {
            if !retained.unsettled && !self.gate.claim(retained.save.id) {
                continue;
            }
            updates.extend(self.reconcile(retained));
        }
        updates
    }

    fn reconcile(&mut self, retained: Retained) -> Vec<Update> {
        let id = retained.save.id;
        let item = retained.save.item.clone();
        let facts = secrets::item_facts(&mut self.connection, &item);
        let session = self.session.clone();
        let stored_secret = match (&facts, &retained.save.secret) {
            (Ok(_), Some(_)) => {
                Some(secrets::secret(&mut self.connection, &session, &item).map(Private::from))
            }
            _ => None,
        };
        let (facts, stored_secret) = match (facts, stored_secret) {
            (Ok(facts), stored) => match stored.transpose() {
                Ok(secret) => (facts, secret),
                Err(failure) => return self.reconcile_failed(retained, failure),
            },
            (Err(failure), _) => return self.reconcile_failed(retained, failure),
        };
        let state = Reconciled::of(
            &facts,
            retained.save.label.as_ref(),
            &retained.save.attributes,
            retained.save.secret.as_deref(),
            stored_secret.as_deref(),
        );
        drop(stored_secret);
        match state {
            Reconciled::Applied => self.finish_save(id, item, Ok(()), true),
            Reconciled::Untouched => self.save(retained.save),
            Reconciled::Overtaken => self.finish_save(id, item, Err(SaveFailure::Overtaken), true),
            Reconciled::Unconfirmed => {
                self.finish_save(id, item, Err(SaveFailure::Unconfirmed), true)
            }
        }
    }

    fn reconcile_failed(&mut self, retained: Retained, failure: Failure) -> Vec<Update> {
        let (id, item, unsettled) = (
            retained.save.id,
            retained.save.item.clone(),
            retained.unsettled,
        );
        if temporary(failure) {
            // Still unreachable: hold it as it was, and say so again,
            // because the window may have stopped counting on it
            // being tried again once it lost its claim.
            self.hold(retained);
            self.finish_save(
                id,
                item,
                Err(deferred_save_failure(failure, unsettled)),
                false,
            )
        } else {
            self.finish_save(id, item, Err(SaveFailure::Failed(failure)), true)
        }
    }

    fn and_read(&mut self, said: &'static str, selected: Option<&str>) -> Vec<Update> {
        let mut updates = vec![Update::Done(crate::service_locale::deferred(said, &[]))];
        updates.extend(self.read(selected));
        updates
    }

    /// Reads all keyring headers but only the selected keyring's items to avoid fetching every item
    /// across all keyrings on each refresh.
    fn read(&mut self, selected: Option<&str>) -> Vec<Update> {
        if selected.is_some() {
            self.selected = selected.map(str::to_owned);
        }
        match read_contents(&mut self.connection, selected) {
            Ok(contents) => {
                self.retry_read = false;
                self.read_failure = None;
                vec![Update::Contents(
                    Box::new(contents),
                    self.reading_from_input,
                )]
            }
            Err(failure) => {
                self.retry_read = temporary(failure);
                if self.read_failure == Some(failure) {
                    return Vec::new();
                }
                self.read_failure = Some(failure);
                vec![Update::ReadFailed(failure)]
            }
        }
    }

    fn complain(&mut self, failure: Failure, _attempt: &str) -> Vec<Update> {
        if failure == Failure::NoService {
            return vec![Update::NoService];
        }
        vec![Update::Failed(failure.owned_message().into())]
    }
}

fn temporary(failure: Failure) -> bool {
    matches!(failure, Failure::NoService | Failure::Unreachable)
}

fn deferred_save_failure(failure: Failure, unsettled: bool) -> SaveFailure {
    if unsettled {
        SaveFailure::Unsettled(failure)
    } else {
        SaveFailure::Waiting(failure)
    }
}

fn send_all(updates: &Answers<Update>, list: impl IntoIterator<Item = Update>) -> bool {
    list.into_iter().all(|update| updates.send(update).is_ok())
}

fn recv_next(incoming: &Receiver<Command>, wait: Option<Duration>) -> Option<Option<Command>> {
    match wait {
        Some(timeout) => match incoming.recv_timeout(timeout) {
            Ok(command) => Some(Some(command)),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Some(None),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => None,
        },
        None => incoming.recv().ok().map(Some),
    }
}

enum Stop {
    Failure(Failure),
    Occupied,
}

impl From<Failure> for Stop {
    fn from(failure: Failure) -> Self {
        Self::Failure(failure)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Reconciled {
    /// Every field it writes already holds what it writes.
    Applied,
    /// Every field it writes holds either what the form found or what it
    /// writes, so writing it again overwrites nobody.
    Untouched,
    /// The name or an attribute it writes holds something else: somebody
    /// changed it meanwhile.
    Overtaken,
    /// Only the secret it writes holds something else. What the secret held
    /// before is never kept, so this save never having reached it and
    /// somebody else having changed it look the same.
    Unconfirmed,
}

impl Reconciled {
    /// Sort order must match secrets::merge_attributes (removals, sets, adds) so multi-edit net
    /// state is accurate.
    fn by_key(attributes: &[AttributeEdit]) -> Vec<(&str, Option<&str>, Option<&str>)> {
        let mut ordered: Vec<_> = attributes.iter().collect();
        ordered.sort_by_key(|edit| match edit.change {
            AttributeChange::Remove { .. } => 0,
            AttributeChange::Set { .. } => 1,
            AttributeChange::Add { .. } => 2,
        });
        let mut keys: Vec<(&str, Option<&str>, Option<&str>)> = Vec::new();
        for edit in ordered {
            let after = match &edit.change {
                AttributeChange::Set { value, .. } | AttributeChange::Add { value, .. } => {
                    Some(value.as_str())
                }
                AttributeChange::Remove { .. } => None,
            };
            let key = edit.change.key();
            match keys.iter_mut().find(|(held, ..)| *held == key) {
                Some(found) => found.2 = after,
                None => keys.push((key, edit.before.as_deref(), after)),
            }
        }
        keys
    }

    fn of(
        facts: &secrets::ItemFacts,
        label: Option<&LabelEdit>,
        attributes: &[AttributeEdit],
        secret: Option<&str>,
        stored_secret: Option<&str>,
    ) -> Self {
        let stored = |key: &str| {
            facts
                .attributes
                .iter()
                .find(|(held, _)| held == key)
                .map(|(_, value)| value.as_str())
        };
        let mut applied = true;
        let mut untouched = true;
        let mut elsewhere = false;
        let mut field = |now: Option<&str>, after: Option<&str>, before: Option<&str>| {
            let done = now == after;
            applied &= done;
            untouched &= done || now == before;
            !done && now != before
        };
        if let Some(label) = label {
            elsewhere |= field(Some(&facts.label), Some(&label.after), Some(&label.before));
        }
        for (key, before, after) in Self::by_key(attributes) {
            elsewhere |= field(stored(key), after, before);
        }
        // Old secret is not retained, so pass Some(secret) for before too: only an already-written
        // secret counts as applied.
        if let Some(secret) = secret {
            field(stored_secret, Some(secret), Some(secret));
        }
        if applied {
            Self::Applied
        } else if untouched {
            Self::Untouched
        } else if elsewhere {
            Self::Overtaken
        } else {
            Self::Unconfirmed
        }
    }
}

/// An injectable read boundary. A failed property read must never become
/// evidence that a keyring or item was deleted.
trait Reading {
    fn collections(&mut self) -> Result<Vec<String>, Failure>;
    fn default_collection(&mut self) -> Result<Option<String>, Failure>;
    fn collection(&mut self, path: &str) -> Result<secrets::CollectionFacts, Failure>;
    fn items(&mut self, path: &str) -> Result<Vec<String>, Failure>;
    fn item(&mut self, path: &str) -> Result<secrets::ItemFacts, Failure>;
}
impl Reading for Connection {
    fn collections(&mut self) -> Result<Vec<String>, Failure> {
        secrets::collections(self)
    }
    fn default_collection(&mut self) -> Result<Option<String>, Failure> {
        secrets::default_collection(self)
    }
    fn collection(&mut self, path: &str) -> Result<secrets::CollectionFacts, Failure> {
        secrets::collection_facts(self, path)
    }
    fn items(&mut self, path: &str) -> Result<Vec<String>, Failure> {
        secrets::items(self, path)
    }
    fn item(&mut self, path: &str) -> Result<secrets::ItemFacts, Failure> {
        secrets::item_facts(self, path)
    }
}

fn read_contents(reader: &mut impl Reading, selected: Option<&str>) -> Result<Contents, Failure> {
    let paths = reader.collections()?;
    let default = reader.default_collection()?;
    let mut keyrings = Vec::new();
    for path in paths {
        let facts = match reader.collection(&path) {
            Ok(facts) => facts,
            Err(Failure::Missing) => continue,
            Err(failure) => return Err(failure),
        };
        let wanted = selected == Some(path.as_str()) && !facts.locked;
        let mut items = Vec::new();
        if wanted {
            for path in reader.items(&path)? {
                let facts = match reader.item(&path) {
                    Ok(facts) => facts,
                    Err(Failure::Missing) => continue,
                    Err(failure) => return Err(failure),
                };
                items.push(Item {
                    path: facts.path,
                    label: facts.label,
                    attributes: facts.attributes,
                    created: facts.created,
                    modified: facts.modified,
                });
            }
        }
        keyrings.push(Keyring {
            path: facts.path,
            label: facts.label,
            locked: facts.locked,
            items,
            items_read: wanted,
        });
    }
    Ok(Contents { keyrings, default })
}

/// Extracts the parent keyring path from an item's D-Bus object path so callers with only an item
/// path know which collection to re-read.
#[must_use]
pub fn collection_of(item: &str) -> Option<String> {
    let (collection, rest) = item.rsplit_once('/')?;
    (!rest.is_empty() && collection.len() > 1).then(|| collection.to_owned())
}

/// The window's end of the keyring's threads, and the only thing that keeps them going.
pub type Commands = Arc<Sender<Command>>;

/// Spawns worker and signal-watcher threads immediately without blocking window startup on D-Bus
/// activation; dropping the returned `Commands` ends the worker and stops the watcher on its next
/// tick.
#[must_use]
pub fn start(updates: Answers<Update>, gate: RetryGate) -> Commands {
    let (commands, incoming) = std::sync::mpsc::channel();
    let commands = Arc::new(commands);
    // The watcher only borrows the way to the worker: a sender of its own would keep the worker
    // waiting for commands, and so both threads and their connections, after the page is gone.
    let watching = Arc::downgrade(&commands);
    let started = std::thread::Builder::new()
        .name("keyring-calls".to_owned())
        .spawn(move || match open(&gate) {
            Ok(worker) => answer_commands(worker, &incoming, &updates),
            Err(failure) => refuse_everything(failure, &gate, &incoming, &updates),
        });
    if started.is_err() {
        return commands;
    }
    // A second connection listening for the keyring's own signals. Failing to
    // make one costs live updates and nothing else, so the window opens
    // without it rather than not at all.
    let _ = std::thread::Builder::new()
        .name("keyring-signals".to_owned())
        .spawn(move || {
            if let Ok(connection) = Connection::session() {
                watch_for_changes(connection, &watching);
            }
        });
    commands
}

fn open(gate: &RetryGate) -> Result<Worker, Failure> {
    let connection = Connection::session().map_err(|_| Failure::NoService)?;
    let worker = Worker::open(connection, CALL_TIMEOUT)?.with_gate(gate.clone());
    Ok(
        match seeddesk_app_storage::homes::session_home().map(|home| {
            seeddesk_app_storage::homes::Home::State
                .below(&home)
                .join(crate::STATE_DIRECTORY)
                .join(ATTRIBUTES_LOCK)
        }) {
            Some(path) => worker.with_attribute_lock(path),
            None => worker,
        },
    )
}

fn answer_commands(mut worker: Worker, incoming: &Receiver<Command>, updates: &Answers<Update>) {
    let mut retry_at = None;
    loop {
        let wait = if worker.retry_read || !worker.retry_save.is_empty() {
            let deadline = *retry_at.get_or_insert_with(|| Instant::now() + Duration::from_secs(3));
            Some(deadline.saturating_duration_since(Instant::now()))
        } else {
            retry_at = None;
            None
        };
        let Some(received) = recv_next(incoming, wait) else {
            return;
        };
        let Some(command) = received else {
            retry_at = None;
            // A transport failure may have left this connection or
            // session unusable. Reopen before reading or retrying.
            match open(&worker.gate) {
                Ok(mut reopened) => {
                    reopened.selected = worker.selected.clone();
                    reopened.read_failure = worker.read_failure;
                    reopened.retry_read = worker.retry_read;
                    reopened.retry_save = std::mem::take(&mut worker.retry_save);
                    worker = reopened;
                }
                Err(failure) => {
                    if worker.read_failure != Some(failure) {
                        worker.read_failure = Some(failure);
                        if updates.send(Update::ReadFailed(failure)).is_err() {
                            return;
                        }
                    }
                    if !temporary(failure) {
                        worker.retry_read = false;
                        if !send_all(updates, worker.retry_save.fail_all(&worker.gate, failure)) {
                            return;
                        }
                    }
                    continue;
                }
            }
            // Take a whole turn before running it: a failed attempt
            // goes back to be held for the next turn, never this one.
            if !send_all(updates, worker.recover(None)) {
                return;
            }
            continue;
        };
        if !send_all(updates, worker.run(command)) {
            return;
        }
    }
}

impl Worker {
    /// One recovery turn on a freshly opened worker: the held saves, then the
    /// command that arrived with it, then a read unless one was already made.
    fn recover(&mut self, incoming: Option<Command>) -> Vec<Update> {
        // A save asked for now replaces an older one of the same item before
        // that older one could be tried again.
        let mut updates = Vec::new();
        if let Some(Command::Save(request)) = &incoming {
            updates.extend(
                self.retry_save
                    .supersede(&self.gate, &request.item, request.id),
            );
        }
        updates.extend(self.retry());
        let read_wanted = self.retry_read;
        match incoming {
            Some(command) => updates.extend(self.run(command)),
            None => {
                let read = updates
                    .iter()
                    .any(|update| matches!(update, Update::Contents(..)));
                if read_wanted || !read {
                    updates.extend(self.run_background(Command::Read {
                        user_action: false,
                        selected: None,
                    }));
                }
            }
        }
        updates
    }
}

/// Reports `NoService` once, suppresses repeated `Read` errors so the UI does not re-emit banners
/// on focus/refresh, and holds incoming `Save`s for retry once the keyring responds.
fn refuse_everything(
    mut failure: Failure,
    gate: &RetryGate,
    incoming: &Receiver<Command>,
    updates: &Answers<Update>,
) {
    let mut held = HeldSaves::default();
    let first = if failure == Failure::NoService {
        Update::NoService
    } else {
        Update::ReadFailed(failure)
    };
    if updates.send(first).is_err() {
        return;
    }
    loop {
        let Some(command) = recv_next(
            incoming,
            temporary(failure).then_some(Duration::from_secs(3)),
        ) else {
            return;
        };
        match open(gate) {
            Ok(mut worker) => {
                worker.retry_save = std::mem::take(&mut held);
                if !send_all(updates, worker.recover(command)) {
                    return;
                }
                answer_commands(worker, incoming, updates);
                return;
            }
            Err(next) => failure = next,
        }
        if !temporary(failure) && !send_all(updates, held.fail_all(gate, failure)) {
            return;
        }
        let Some(command) = command else {
            continue;
        };
        let update = match command {
            Command::Read { .. } => Update::ReadFailed(failure),
            Command::Reveal { id, item } => Update::Secret {
                id,
                item,
                result: Err(failure),
            },
            Command::Save(request) => {
                let (id, item) = (request.id, request.item.clone());
                if !send_all(updates, held.supersede(gate, &item, id)) {
                    return;
                }
                let result = if temporary(failure) {
                    // Nothing was sent anywhere, so nothing is on its way.
                    held.hold(
                        gate,
                        Retained {
                            save: request,
                            unsettled: false,
                        },
                    );
                    Err(SaveFailure::Waiting(failure))
                } else {
                    Err(SaveFailure::Failed(failure))
                };
                Update::Saved { id, item, result }
            }
            Command::NewItem { id, .. } => Update::Made {
                id,
                result: Err(failure),
            },
            _ => Update::Failed(failure.owned_message().into()),
        };
        if updates.send(update).is_err() {
            return;
        }
    }
}

fn watch_for_changes(mut connection: Connection, commands: &Weak<Sender<Command>>) {
    for rule in secrets::change_signal_matches() {
        let asked = connection.call(
            Message::call(
                "org.freedesktop.DBus",
                "/org/freedesktop/DBus",
                "org.freedesktop.DBus",
                "AddMatch",
                vec![Value::Str(rule)],
            ),
            &mut seeddesk_app_services::dbus::NoCalls,
        );
        if asked.is_err() {
            return;
        }
    }
    relay_changes(commands, || {
        connection
            .wait_for_message(WATCH_TICK)
            .ok()
            .map(|message| message.is_some_and(|message| is_change(&message)))
    });
}

/// Asks for a read whenever `changed` answers that something changed, until it has no more
/// answers or the page let go of `commands`.
fn relay_changes(commands: &Weak<Sender<Command>>, mut changed: impl FnMut() -> Option<bool>) {
    while let Some(changed) = changed() {
        let Some(commands) = commands.upgrade() else {
            return;
        };
        let read = Command::Read {
            user_action: false,
            selected: None,
        };
        if changed && commands.send(read).is_err() {
            return;
        }
    }
}

fn is_change(message: &Message) -> bool {
    if message.kind != MESSAGE_TYPE_SIGNAL {
        return false;
    }
    let (interface, member) = message.addressed();
    secrets::is_change_signal(interface, member)
}

#[cfg(test)]
mod tests {
    std::thread_local! {
        pub(super) static WIPED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }

    #[test]
    fn letting_go_of_the_keyring_ends_both_of_its_threads() {
        use super::{relay_changes, Command};
        let (commands, incoming) = std::sync::mpsc::channel();
        let commands = std::sync::Arc::new(commands);
        let watching = std::sync::Arc::downgrade(&commands);
        let mut page = Some(commands);
        let mut looks = 0;
        relay_changes(&watching, || {
            looks += 1;
            match looks {
                1 => Some(true),
                2 => Some(false),
                3 => {
                    page = None;
                    // The worker waiting for a command is told at once, while the watcher still
                    // waits on the bus.
                    assert!(matches!(incoming.recv(), Ok(Command::Read { .. })));
                    assert!(incoming.recv().is_err());
                    Some(true)
                }
                _ => panic!("the watcher went on without a page"),
            }
        });
        assert_eq!(looks, 3);
    }

    #[test]
    fn a_secret_is_wiped_wherever_its_command_or_answer_ends() {
        use super::{Command, Private, SaveRequest, Update};
        let wiped = |ends: &dyn Fn()| {
            let before = WIPED.with(std::cell::Cell::get);
            ends();
            WIPED.with(std::cell::Cell::get) - before
        };
        let secret = || Private::from("synthetic");
        assert_eq!(wiped(&|| drop(new_item("", "", &[], "synthetic"))), 1);
        assert_eq!(
            wiped(&|| drop(Command::Save(SaveRequest {
                id: 0,
                item: String::new(),
                label: None,
                attributes: Vec::new(),
                secret: Some(secret()),
            }))),
            1
        );
        let answer = Update::Secret {
            id: 0,
            item: String::new(),
            result: Ok(secret()),
        };
        assert!(!format!("{answer:?}").contains("synthetic"));
        assert_eq!(wiped(&|| drop(answer.clone())), 1);
        assert_eq!(secret().into_text(), "synthetic");
    }

    fn held(id: u64, item: &str, label: (&str, &str), unsettled: bool) -> super::Retained {
        super::Retained {
            save: super::SaveRequest {
                id,
                item: item.into(),
                label: Some(LabelEdit {
                    before: label.0.into(),
                    after: label.1.into(),
                }),
                attributes: Vec::new(),
                secret: None,
            },
            unsettled,
        }
    }

    fn label_save(id: u64, item: &str, before: &str, after: &str) -> Command {
        Command::Save(held(id, item, (before, after), false).save)
    }

    fn saved(updates: &[Update]) -> Vec<(u64, Result<(), SaveFailure>)> {
        updates
            .iter()
            .filter_map(|update| match update {
                Update::Saved { id, result, .. } => Some((*id, *result)),
                _ => None,
            })
            .collect()
    }

    fn elsewhere(keyring: &FakeKeyring) -> seeddesk_app_services::dbus::Connection {
        keyring.connect()
    }

    #[track_caller]
    fn read_selected(worker: &mut Worker, selected: Option<&str>) -> Contents {
        contents(
            worker,
            Command::Read {
                user_action: false,
                selected: selected.map(str::to_owned),
            },
        )
    }

    #[track_caller]
    fn read_login(worker: &mut Worker) -> Contents {
        read_selected(worker, Some(LOGIN))
    }

    fn new_item(
        collection: &str,
        label: &str,
        attributes: &[(&str, &str)],
        secret: &str,
    ) -> Command {
        Command::NewItem {
            id: 0,
            collection: collection.to_owned(),
            label: label.to_owned(),
            attributes: pairs(attributes),
            secret: secret.into(),
        }
    }

    fn stored_mail(worker: &mut Worker) -> crate::pages::keyrings::model::Item {
        read_login(worker).keyrings[0].items[0].clone()
    }

    #[test]
    fn a_save_asked_for_during_recovery_replaces_the_held_one_before_it_is_tried() {
        let keyring = FakeKeyring::start(Behaviour::Ordinary);
        let mut running = worker(&keyring);
        running.hold(held(7, MAIL, ("Mail", "edit"), false));
        let updates = running.recover(Some(label_save(8, MAIL, "Mail", "later")));
        assert_eq!(
            updates[0],
            Update::Superseded {
                id: 7,
                item: MAIL.into()
            }
        );
        assert_eq!(saved(&updates), [(8, Ok(()))]);
        assert!(!running.gate.revoke(7), "the replaced save waits no more");
        assert_eq!(stored_mail(&mut running).label, "later");
    }

    #[test]
    fn saving_another_item_keeps_the_workers_waiting_save() {
        let keyring = FakeKeyring::start(Behaviour::Ordinary);
        let mut running = worker(&keyring);
        let waiting = held(1, MAIL, ("Mail", "waiting A"), false);
        running.hold(waiting.clone());
        let updates = running.run(label_save(2, &format!("{LOGIN}/2"), "Router", "new B"));
        assert_eq!(running.retry_save.0.get(MAIL), Some(&waiting));
        assert!(!updates
            .iter()
            .any(|update| matches!(update, Update::Superseded { .. })));
        assert_eq!(saved(&updates), [(2, Ok(()))]);
        let updates = running.run(label_save(3, MAIL, "Mail", "new A"));
        assert!(updates.contains(&Update::Superseded {
            id: 1,
            item: MAIL.into()
        }));
        assert!(!running.retry_save.0.contains_key(MAIL));
        assert!(!running.gate.revoke(1));
        assert_eq!(saved(&updates), [(3, Ok(()))]);
    }

    #[test]
    fn held_saves_are_tried_once_each_in_item_order_and_fail_together() {
        let keyring = FakeKeyring::start(Behaviour::Ordinary);
        let mut reopened = worker(&keyring);
        let router = format!("{LOGIN}/2");
        reopened.hold(held(1, MAIL, ("Mail", "old A"), false));
        reopened.hold(held(2, &router, ("Router", "B edit"), true));
        let updates = reopened.recover(Some(label_save(3, MAIL, "Mail", "A edit")));
        assert_eq!(saved(&updates), [(2, Ok(())), (3, Ok(()))]);
        let tried_again = updates
            .iter()
            .position(|update| matches!(update, Update::Saved { id: 3, .. }))
            .unwrap();
        assert!(
            updates[..tried_again]
                .iter()
                .all(|update| !matches!(update, Update::Contents(_, true))),
            "what a held save reads is a background observation"
        );
        assert!(reopened.retry_save.is_empty());
        let read = stored_mail(&mut reopened);
        assert_eq!(read.label, "A edit");

        let gate = super::RetryGate::default();
        let mut pending = super::HeldSaves::default();
        pending.hold(&gate, held(4, MAIL, ("Mail", "x"), false));
        pending.hold(&gate, held(5, &router, ("Router", "y"), true));
        assert_eq!(
            pending.fail_all(&gate, Failure::Unsupported),
            [
                Update::Saved {
                    id: 4,
                    item: MAIL.into(),
                    result: Err(SaveFailure::Failed(Failure::Unsupported))
                },
                Update::Saved {
                    id: 5,
                    item: router,
                    result: Err(SaveFailure::Failed(Failure::Unsupported))
                }
            ]
        );
        assert!(!gate.revoke(4));
        assert!(pending.fail_all(&gate, Failure::Unsupported).is_empty());
    }

    #[test]
    fn a_held_save_is_never_written_over_a_newer_edit_from_elsewhere() {
        for unsettled in [false, true] {
            let keyring = FakeKeyring::start(Behaviour::Ordinary);
            let mut running = worker(&keyring);
            running.hold(held(1, MAIL, ("Mail", "older"), unsettled));
            secrets::set_item_label(&mut elsewhere(&keyring), MAIL, "newer").unwrap();
            let updates = running.retry();
            assert_eq!(saved(&updates), [(1, Err(SaveFailure::Overtaken))]);
            assert!(updates
                .iter()
                .any(|update| matches!(update, Update::Contents(..))));
            assert_eq!(stored_mail(&mut running).label, "newer");
            assert!(running.retry_save.is_empty());
        }
    }

    #[test]
    fn a_held_save_is_written_again_only_over_what_the_form_found() {
        let keyring = FakeKeyring::start(Behaviour::Ordinary);
        let mut running = worker(&keyring);
        running.hold(held(1, MAIL, ("Mail", "mine"), false));
        assert_eq!(saved(&running.retry()), [(1, Ok(()))]);
        assert_eq!(stored_mail(&mut running).label, "mine");
        running.hold(held(2, MAIL, ("Mail", "mine"), true));
        assert_eq!(saved(&running.retry()), [(2, Ok(()))]);

        let service = set("service", "imap.example.com", Some("mail.example.com"));
        secrets::patch_item_attributes(
            &mut elsewhere(&keyring),
            MAIL,
            &[AttributeChange::Set {
                key: "username".into(),
                value: "newer".into(),
            }],
        )
        .unwrap();
        running.hold(super::Retained {
            save: attribute_request(3, vec![service]),
            unsettled: false,
        });
        assert_eq!(saved(&running.retry()), [(3, Ok(()))]);
        assert_eq!(
            stored_mail(&mut running).attributes,
            pairs(&[("service", "imap.example.com"), ("username", "newer")])
        );

        secrets::patch_item_attributes(
            &mut elsewhere(&keyring),
            MAIL,
            &[AttributeChange::Set {
                key: "service".into(),
                value: "pop.example.com".into(),
            }],
        )
        .unwrap();
        running.hold(super::Retained {
            save: attribute_request(
                4,
                vec![set("service", "smtp.example.com", Some("imap.example.com"))],
            ),
            unsettled: false,
        });
        assert_eq!(saved(&running.retry()), [(4, Err(SaveFailure::Overtaken))]);
        assert_eq!(stored_mail(&mut running).attributes[0].1, "pop.example.com");
    }

    #[test]
    fn a_held_secret_is_only_reported_saved_never_written_again() {
        let keyring = FakeKeyring::start(Behaviour::Ordinary);
        let mut running = worker(&keyring);
        let secret_save = |id, secret: &str| super::Retained {
            save: super::SaveRequest {
                id,
                item: MAIL.into(),
                label: None,
                attributes: Vec::new(),
                secret: Some(secret.into()),
            },
            unsettled: true,
        };
        let mut other = elsewhere(&keyring);
        let session = secrets::open_session(&mut other).unwrap();
        secrets::set_secret(&mut other, &session, MAIL, "written before the loss").unwrap();
        running.hold(secret_save(1, "written before the loss"));
        assert_eq!(saved(&running.retry()), [(1, Ok(()))]);
        // What the secret held before is not kept, so a different secret may
        // be somebody else's and stays. Nothing shows it was, so the save is
        // reported unconfirmed rather than overtaken.
        secrets::set_secret(&mut other, &session, MAIL, "newer elsewhere").unwrap();
        running.hold(secret_save(2, "older"));
        assert_eq!(
            saved(&running.retry()),
            [(2, Err(SaveFailure::Unconfirmed))]
        );
        assert_eq!(
            running.run(Command::Reveal {
                id: 3,
                item: MAIL.into()
            }),
            [Update::Secret {
                id: 3,
                item: MAIL.into(),
                result: Ok("newer elsewhere".into()),
            }]
        );
    }

    #[test]
    fn a_held_save_whose_secret_was_never_written_is_unconfirmed_not_overtaken() {
        let keyring = FakeKeyring::start(Behaviour::Ordinary);
        let mut running = worker(&keyring);
        let save = |id, label: (&str, &str)| super::Retained {
            save: super::SaveRequest {
                id,
                item: MAIL.into(),
                label: Some(LabelEdit {
                    before: label.0.into(),
                    after: label.1.into(),
                }),
                attributes: Vec::new(),
                secret: Some("never written".into()),
            },
            unsettled: true,
        };
        // The first try's name reached the keyring, its secret did not.
        secrets::set_item_label(&mut elsewhere(&keyring), MAIL, "mine").unwrap();
        running.hold(save(1, ("Mail", "mine")));
        let updates = running.retry();
        assert_eq!(saved(&updates), [(1, Err(SaveFailure::Unconfirmed))]);
        assert!(updates
            .iter()
            .any(|update| matches!(update, Update::Contents(..))));
        assert_eq!(stored_mail(&mut running).label, "mine");
        assert!(running.retry_save.is_empty());

        secrets::set_item_label(&mut elsewhere(&keyring), MAIL, "newer").unwrap();
        running.hold(save(2, ("Mail", "mine")));
        assert_eq!(saved(&running.retry()), [(2, Err(SaveFailure::Overtaken))]);
        assert_eq!(stored_mail(&mut running).label, "newer");
        for failure in [SaveFailure::Overtaken, SaveFailure::Unconfirmed] {
            assert!(failure
                .reason()
                .to_string()
                .contains("Your changes are still here; press Save again"));
        }
    }

    #[test]
    fn a_held_save_with_two_edits_of_one_name_is_measured_by_their_result() {
        let edits = || {
            vec![
                remove_attr("service", "mail.example.com"),
                add_attr("service", "seeddesk"),
            ]
        };
        let facts = |service: &str| secrets::ItemFacts {
            path: MAIL.into(),
            label: "Mail".into(),
            attributes: vec![("service".into(), service.into())],
            locked: false,
            created: 0,
            modified: 0,
        };
        for (service, expected) in [
            ("seeddesk", super::Reconciled::Applied),
            ("mail.example.com", super::Reconciled::Untouched),
            ("pop.example.com", super::Reconciled::Overtaken),
        ] {
            assert_eq!(
                super::Reconciled::of(&facts(service), None, &edits(), None, None),
                expected,
                "{service}"
            );
        }

        let save = |id, unsettled| super::Retained {
            save: attribute_request(id, edits()),
            unsettled,
        };
        let service = |running: &mut Worker| {
            stored_mail(running)
                .attributes
                .into_iter()
                .find(|(key, _)| key == "service")
                .map(|(_, value)| value)
        };
        let keyring = FakeKeyring::start(Behaviour::Ordinary);
        let mut running = worker(&keyring);
        running.hold(save(1, false));
        assert_eq!(saved(&running.retry()), [(1, Ok(()))]);
        assert_eq!(service(&mut running).as_deref(), Some("seeddesk"));

        // Written before its answer was lost: reported saved, not written
        // again, which would find the added name taken.
        running.hold(save(2, true));
        assert_eq!(saved(&running.retry()), [(2, Ok(()))]);
        assert_eq!(service(&mut running).as_deref(), Some("seeddesk"));

        secrets::patch_item_attributes(
            &mut elsewhere(&keyring),
            MAIL,
            &[AttributeChange::Set {
                key: "service".into(),
                value: "pop.example.com".into(),
            }],
        )
        .unwrap();
        running.hold(save(3, false));
        assert_eq!(saved(&running.retry()), [(3, Err(SaveFailure::Overtaken))]);
        assert_eq!(service(&mut running).as_deref(), Some("pop.example.com"));
    }

    #[test]
    fn a_waiting_save_is_either_taken_back_or_tried_never_both() {
        let keyring = FakeKeyring::start(Behaviour::Ordinary);
        let gate = super::RetryGate::default();
        let mut running = worker(&keyring).with_gate(gate.clone());
        running.hold(held(1, MAIL, ("Mail", "discarded"), false));
        assert!(gate.revoke(1));
        assert!(saved(&running.retry()).is_empty());
        assert_eq!(stored_mail(&mut running).label, "Mail");

        running.hold(held(2, MAIL, ("Mail", "tried"), false));
        assert!(gate.claim(2), "the worker takes it first");
        assert!(!gate.revoke(2), "so the window cannot");
        gate.wait(2);
        assert_eq!(saved(&running.retry()), [(2, Ok(()))]);

        // A save that may already be written is never offered back.
        running.hold(held(3, MAIL, ("tried", "maybe"), true));
        assert!(!gate.revoke(3));
        assert_eq!(saved(&running.retry()), [(3, Ok(()))]);
    }

    fn set(key: &str, value: &str, before: Option<&str>) -> AttributeEdit {
        AttributeEdit {
            change: AttributeChange::Set {
                key: key.into(),
                value: value.into(),
            },
            before: before.map(str::to_owned),
        }
    }

    fn remove_attr(key: &str, before: &str) -> AttributeEdit {
        AttributeEdit {
            change: AttributeChange::Remove { key: key.into() },
            before: Some(before.into()),
        }
    }

    fn add_attr(key: &str, value: &str) -> AttributeEdit {
        AttributeEdit {
            change: AttributeChange::Add {
                key: key.into(),
                value: value.into(),
            },
            before: None,
        }
    }

    fn attribute_request(id: u64, attributes: Vec<AttributeEdit>) -> super::SaveRequest {
        super::SaveRequest {
            id,
            item: MAIL.into(),
            label: None,
            attributes,
            secret: None,
        }
    }

    fn attribute_save(id: u64, attributes: Vec<AttributeEdit>) -> Command {
        Command::Save(attribute_request(id, attributes))
    }

    fn pairs(list: &[(&str, &str)]) -> Vec<(String, String)> {
        list.iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect()
    }

    #[test]
    fn saving_one_attribute_keeps_every_attribute_another_editor_changed() {
        let keyring = FakeKeyring::start(Behaviour::Ordinary);
        let mut running = worker(&keyring);
        secrets::set_item_attributes(
            &mut elsewhere(&keyring),
            MAIL,
            &pairs(&[
                ("service", "mail.example.com"),
                ("username", "newer"),
                ("port", "993"),
            ]),
        )
        .unwrap();
        let updates = running.run(attribute_save(
            1,
            vec![set("service", "imap.example.com", Some("mail.example.com"))],
        ));
        assert_eq!(saved(&updates), [(1, Ok(()))]);
        assert_eq!(
            stored_mail(&mut running).attributes,
            pairs(&[
                ("service", "imap.example.com"),
                ("username", "newer"),
                ("port", "993"),
            ])
        );
        // The other order: a stale second editor's own deliberate changes
        // win for the names it names, and leave this one's change alone.
        let mut second = worker(&keyring);
        let updates = second.run(attribute_save(
            2,
            vec![
                remove_attr("username", "seeddesk"),
                set("port", "143", Some("993")),
            ],
        ));
        assert_eq!(saved(&updates), [(2, Ok(()))]);
        assert_eq!(
            stored_mail(&mut running).attributes,
            pairs(&[("service", "imap.example.com"), ("port", "143")])
        );
    }

    #[test]
    fn a_new_name_another_editor_already_stored_is_refused_and_nothing_written() {
        let keyring = FakeKeyring::start(Behaviour::Ordinary);
        let mut running = worker(&keyring);
        secrets::patch_item_attributes(
            &mut elsewhere(&keyring),
            MAIL,
            &[AttributeChange::Add {
                key: "port".into(),
                value: "993".into(),
            }],
        )
        .unwrap();
        let updates = running.run(attribute_save(
            1,
            vec![
                remove_attr("username", "seeddesk"),
                add_attr("port", "seeddesk"),
            ],
        ));
        assert_eq!(saved(&updates), [(1, Err(SaveFailure::Occupied))]);
        assert!(running.retry_save.is_empty(), "nothing is tried again");
        assert_eq!(
            stored_mail(&mut running).attributes,
            pairs(&[
                ("service", "mail.example.com"),
                ("username", "seeddesk"),
                ("port", "993"),
            ])
        );
    }

    #[test]
    fn attributes_are_merged_under_the_lock_settings_windows_share() {
        use seeddesk_app_storage::lock::{Acquisition, HeldLock};
        let directory = seeddesk_app_storage::test_support::Directory::new("seeddesk-keyring-lock");
        let path = directory.path.join(super::ATTRIBUTES_LOCK);
        let keyring = FakeKeyring::start(Behaviour::Ordinary);
        let mut running = worker(&keyring).with_attribute_lock(path.clone());
        let updates = running.run(attribute_save(
            1,
            vec![set("service", "imap.example.com", Some("mail.example.com"))],
        ));
        assert_eq!(saved(&updates), [(1, Ok(()))]);
        assert_eq!(
            Acquisition::published(&path).map(|record| record.purpose),
            Some("settings_keyring_attributes".to_owned())
        );
        let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        assert!(
            !HeldLock::is_held_elsewhere_for(file, super::ATTRIBUTES).unwrap(),
            "let go once the attributes are written"
        );
    }

    struct Reader {
        failure_at: usize,
        failure: Failure,
    }
    impl super::Reading for Reader {
        fn collections(&mut self) -> Result<Vec<String>, Failure> {
            Ok(vec![LOGIN.into()])
        }
        fn default_collection(&mut self) -> Result<Option<String>, Failure> {
            if self.failure_at == 0 {
                Err(self.failure)
            } else {
                Ok(Some(LOGIN.into()))
            }
        }
        fn collection(&mut self, path: &str) -> Result<super::secrets::CollectionFacts, Failure> {
            if self.failure_at == 1 {
                Err(self.failure)
            } else {
                Ok(super::secrets::CollectionFacts {
                    path: path.into(),
                    label: "Login".into(),
                    ..Default::default()
                })
            }
        }
        fn items(&mut self, _: &str) -> Result<Vec<String>, Failure> {
            if self.failure_at == 2 {
                Err(self.failure)
            } else {
                Ok(vec![MAIL.into(), "/second".into()])
            }
        }
        fn item(&mut self, path: &str) -> Result<super::secrets::ItemFacts, Failure> {
            if self.failure_at == 3 && path == "/second" {
                Err(self.failure)
            } else {
                Ok(super::secrets::ItemFacts {
                    path: path.into(),
                    label: path.into(),
                    ..Default::default()
                })
            }
        }
    }

    #[test]
    fn unreadable_default_collection_item_list_or_item_is_never_successful_empty_contents() {
        for failure_at in 0..=3 {
            for failure in [Failure::Unreachable, Failure::Refused, Failure::Locked] {
                let mut reader = Reader {
                    failure_at,
                    failure,
                };
                assert_eq!(
                    super::read_contents(&mut reader, Some(LOGIN)),
                    Err(failure),
                    "read stage {failure_at}"
                );
            }
        }
        let mut reader = Reader {
            failure_at: 3,
            failure: Failure::Missing,
        };
        let contents = super::read_contents(&mut reader, Some(LOGIN)).unwrap();
        assert_eq!(
            contents.keyrings[0].items.len(),
            1,
            "only a confirmed missing item may disappear"
        );
        reader.failure_at = 1;
        assert!(super::read_contents(&mut reader, Some(LOGIN))
            .unwrap()
            .keyrings
            .is_empty());
    }

    use super::{
        collection_of, is_change, secrets, AttributeChange, AttributeEdit, Command, LabelEdit,
        SaveFailure, Update, Worker, CALL_TIMEOUT,
    };
    use crate::pages::keyrings::fake_service::{Behaviour, FakeKeyring, A_REAL_PROMPT};
    use crate::pages::keyrings::model::Contents;
    use crate::pages::keyrings::secrets::{Failure, NO_SERVICE_LINE};
    use seeddesk_app_services::dbus::{Message, Value, MESSAGE_TYPE_SIGNAL};
    use std::time::Duration;

    const LOGIN: &str = "/org/freedesktop/secrets/collection/login";
    const BACKUPS: &str = "/org/freedesktop/secrets/collection/backups";
    const MAIL: &str = "/org/freedesktop/secrets/collection/login/1";

    fn worker(keyring: &FakeKeyring) -> Worker {
        Worker::open(keyring.connect(), CALL_TIMEOUT).expect("the fake keyring opened a session")
    }

    fn contents(worker: &mut Worker, command: Command) -> Contents {
        worker
            .run(command)
            .into_iter()
            .find_map(|update| match update {
                Update::Contents(contents, _) => Some(*contents),
                _ => None,
            })
            .expect("the command read the keyrings")
    }

    fn said(updates: &[Update]) -> Vec<String> {
        updates
            .iter()
            .filter_map(|update| match update {
                Update::Done(text) | Update::Failed(text) => Some(text.to_string()),
                Update::Saved { result: Ok(()), .. } => Some("Saved.".to_owned()),
                Update::Saved {
                    result: Err(failure),
                    ..
                } => Some(failure.reason().to_string()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn the_keyrings_and_the_selected_ones_items_are_read_off_the_service() {
        let keyring = FakeKeyring::start(Behaviour::Ordinary);
        let mut worker = worker(&keyring);
        let read = read_login(&mut worker);

        assert_eq!(
            read.keyrings
                .iter()
                .map(|one| (one.label.as_str(), one.locked))
                .collect::<Vec<_>>(),
            [("Login", false), ("Backups", true)]
        );
        assert_eq!(read.default.as_deref(), Some(LOGIN));

        let login = &read.keyrings[0];
        assert!(login.items_read);
        assert_eq!(
            login
                .items
                .iter()
                .map(|item| item.label.as_str())
                .collect::<Vec<_>>(),
            ["Mail", "Router"]
        );
        assert_eq!(
            login.items[0].attributes,
            pairs(&[("service", "mail.example.com"), ("username", "seeddesk")])
        );
        assert_eq!(login.items[0].created, 1_700_000_200);
        assert_eq!(login.items[0].modified, 1_700_000_300);

        assert!(read.keyrings[1].items.is_empty());
        assert!(!read.keyrings[1].items_read);
    }

    /// A read the bus asked for names no keyring, and reads the same one the
    /// window last named. A refresh that answered with no items would empty
    /// the column under the keyring somebody is looking at.
    #[test]
    fn a_read_that_names_no_keyring_reads_the_one_named_last() {
        let keyring = FakeKeyring::start(Behaviour::Ordinary);
        let mut worker = worker(&keyring);

        let first = read_selected(&mut worker, None);
        assert!(first.keyrings.iter().all(|one| !one.items_read));

        let named = read_login(&mut worker);
        assert_eq!(named.keyrings[0].items.len(), 2);

        let again = read_selected(&mut worker, None);
        assert!(again.keyrings[0].items_read);
        assert_eq!(again.keyrings[0].items.len(), 2);

        let moved = read_selected(&mut worker, Some(BACKUPS));
        assert!(!moved.keyrings[0].items_read);
        let after = read_selected(&mut worker, None);
        assert!(!after.keyrings[0].items_read);
    }

    #[test]
    fn a_secret_is_read_only_when_it_is_asked_for() {
        let keyring = FakeKeyring::start(Behaviour::Ordinary);
        let mut worker = worker(&keyring);
        let read = read_login(&mut worker);
        assert_eq!(read.keyrings[0].items.len(), 2);

        let updates = worker.run(Command::Reveal {
            id: 1,
            item: MAIL.to_owned(),
        });
        assert_eq!(
            updates,
            [Update::Secret {
                id: 1,
                item: MAIL.to_owned(),
                result: Ok("correct horse".into()),
            }]
        );
    }

    #[test]
    fn an_item_is_made_changed_and_deleted_through_the_service() {
        let keyring = FakeKeyring::start(Behaviour::Ordinary);
        let mut worker = worker(&keyring);

        let updates = worker.run(new_item(
            LOGIN,
            "Bank",
            &[("service", "bank.example.com")],
            "opensesame",
        ));
        let made = updates
            .iter()
            .find_map(|update| match update {
                Update::Made {
                    result: Ok(item), ..
                } => Some(item.clone()),
                _ => None,
            })
            .expect("the new item was named");
        assert!(said(&updates)[0].contains("new item"));

        let read = read_login(&mut worker);
        assert_eq!(read.keyrings[0].items.len(), 3);
        assert_eq!(read.keyrings[0].items[2].label, "Bank");

        let updates = worker.run(Command::Save(super::SaveRequest {
            id: 0,
            item: made.clone(),
            label: Some(LabelEdit {
                before: "Bank".to_owned(),
                after: "Bank account".to_owned(),
            }),
            attributes: vec![set("service", "bank.example.org", Some("bank.example.com"))],
            secret: Some("open sesame".into()),
        }));
        assert_eq!(said(&updates), ["Saved."]);
        let read = read_login(&mut worker);
        assert_eq!(read.keyrings[0].items[2].label, "Bank account");
        assert_eq!(
            read.keyrings[0].items[2].attributes,
            pairs(&[("service", "bank.example.org")])
        );
        assert_eq!(
            worker.run(Command::Reveal {
                id: 1,
                item: made.clone()
            }),
            [Update::Secret {
                id: 1,
                item: made.clone(),
                result: Ok("open sesame".into()),
            }]
        );

        // Saving without ever having read the secret leaves the secret alone.
        let updates = worker.run(label_save(0, &made, "Bank account", "Bank"));
        assert_eq!(said(&updates), ["Saved."]);
        assert_eq!(
            worker.run(Command::Reveal {
                id: 1,
                item: made.clone()
            }),
            [Update::Secret {
                id: 1,
                item: made.clone(),
                result: Ok("open sesame".into()),
            }],
            "an item saved without its secret kept the secret it had"
        );

        let updates = worker.run(Command::DeleteItem { item: made });
        assert!(said(&updates)[0].contains("out of the keyring"));
        let read = read_login(&mut worker);
        assert_eq!(read.keyrings[0].items.len(), 2);
    }

    /// A keyring is locked, stays listed as locked, is made the default, and
    /// finally deleted. Nothing here opens one again: that needs its password,
    /// and this window never sends one.
    #[test]
    fn a_keyring_is_locked_made_the_default_and_deleted() {
        let keyring = FakeKeyring::start(Behaviour::Ordinary);
        let mut worker = worker(&keyring);

        let updates = worker.run(Command::Lock {
            collection: LOGIN.to_owned(),
        });
        assert!(said(&updates)[0].contains("locked"));
        let read = read_login(&mut worker);
        let login = read
            .keyrings
            .iter()
            .find(|one| one.path == LOGIN)
            .expect("the locked keyring is still listed");
        assert!(login.locked);
        assert!(!login.items_read);

        let updates = worker.run(Command::MakeDefault {
            collection: BACKUPS.to_owned(),
        });
        assert!(said(&updates)[0].contains("default"));
        let read = read_selected(&mut worker, None);
        assert_eq!(read.default.as_deref(), Some(BACKUPS));

        let updates = worker.run(Command::DeleteKeyring {
            collection: BACKUPS.to_owned(),
        });
        assert!(said(&updates)[0].contains("gone"));
        let read = read_selected(&mut worker, None);
        assert!(!read.keyrings.iter().any(|one| one.path == BACKUPS));
        assert_eq!(read.default, None);
    }

    #[test]
    fn a_locked_keyring_says_it_is_locked_rather_than_looking_empty() {
        let keyring = FakeKeyring::start(Behaviour::Ordinary);
        let mut worker = worker(&keyring);
        let read = read_selected(&mut worker, Some(BACKUPS));
        let backups = read
            .keyrings
            .iter()
            .find(|one| one.path == BACKUPS)
            .expect("the shut keyring is still listed");
        assert!(backups.locked);
        assert!(backups.items.is_empty());
        assert!(
            !backups.items_read,
            "an empty list and an unread one are not the same thing"
        );

        let updates = worker.run(new_item(BACKUPS, "Anything", &[], "x"));
        assert_eq!(
            said(&updates),
            ["The keyring is locked. Log out and log in again to open it."]
        );
    }

    /// A service that wants a prompt opened is refused it: the prompt is
    /// dismissed, and the window is told the keyring has to be unlocked. The
    /// prompt itself would be drawn where this person cannot see it.
    #[test]
    fn a_service_that_asks_for_a_prompt_is_dismissed_rather_than_obeyed() {
        let keyring = FakeKeyring::start(Behaviour::AlwaysPrompts);
        let mut worker = worker(&keyring);

        for (command, attempt) in [
            (
                Command::DeleteItem {
                    item: MAIL.to_owned(),
                },
                "delete that item",
            ),
            (new_item(LOGIN, "Anything", &[], "x"), "add that item"),
            (
                Command::Lock {
                    collection: LOGIN.to_owned(),
                },
                "lock that keyring",
            ),
            (
                Command::DeleteKeyring {
                    collection: LOGIN.to_owned(),
                },
                "delete that keyring",
            ),
        ] {
            let updates = worker.run(command);
            assert!(
                said(&updates)
                    .iter()
                    .any(|text| text
                        == "The keyring is locked. Log out and log in again to open it."),
                "{attempt} did not report the keyring as locked: {updates:?}"
            );
        }

        // The fake service asserts that the only prompt ever dismissed is the
        // one it handed out, so reaching here at all is the proof that each
        // of those four dismissed it.
        assert!(A_REAL_PROMPT.starts_with("/org/"));
    }

    #[test]
    fn a_machine_with_no_keyring_says_so() {
        let keyring = FakeKeyring::without_service();
        assert_eq!(
            Worker::open(keyring.connect(), CALL_TIMEOUT).err(),
            Some(Failure::NoService)
        );
        assert_eq!(Failure::NoService.sentence("do anything"), NO_SERVICE_LINE);
        assert!(NO_SERVICE_LINE.contains("No keyring"));
    }

    #[test]
    fn a_keyring_that_never_answers_is_given_up_on() {
        let keyring = FakeKeyring::silent();
        // The name remains owned by a service that never replies. Returning
        // Unreachable therefore proves the read deadline; how soon this test
        // gets scheduled again is not another limit on the window's call.
        assert_eq!(
            Worker::open(keyring.connect_impatiently(), Duration::from_millis(250)).err(),
            Some(Failure::Unreachable)
        );
    }

    #[test]
    fn an_items_path_names_the_keyring_it_is_in() {
        assert_eq!(collection_of(MAIL).as_deref(), Some(LOGIN));
        assert_eq!(collection_of("/one").as_deref(), None);
        assert_eq!(collection_of("/a/").as_deref(), None);
        assert_eq!(collection_of("").as_deref(), None);
    }

    #[test]
    fn only_the_keyrings_own_signals_ask_for_a_read() {
        let mut signal = Message::call(
            "",
            "/org/freedesktop/secrets",
            "org.freedesktop.Secret.Service",
            "CollectionCreated",
            vec![Value::ObjectPath(LOGIN.to_owned())],
        );
        signal.kind = MESSAGE_TYPE_SIGNAL;
        assert!(is_change(&signal));

        signal.member = Some("Nothing".to_owned());
        assert!(!is_change(&signal));

        let mut a_reply = signal.clone();
        a_reply.member = Some("CollectionCreated".to_owned());
        a_reply.kind = seeddesk_app_services::dbus::MESSAGE_TYPE_METHOD_RETURN;
        assert!(!is_change(&a_reply), "a reply is not a change");
    }

    #[test]
    fn a_change_on_the_bus_asks_for_a_read_without_anybody_pressing_anything() {
        let keyring = FakeKeyring::start(Behaviour::Ordinary);
        let mut listening = keyring.connect();
        for rule in crate::pages::keyrings::secrets::change_signal_matches() {
            listening
                .call(
                    Message::call(
                        "org.freedesktop.DBus",
                        "/org/freedesktop/DBus",
                        "org.freedesktop.DBus",
                        "AddMatch",
                        vec![Value::Str(rule)],
                    ),
                    &mut seeddesk_app_services::dbus::NoCalls,
                )
                .expect("ask the bus for the keyring's signals");
        }

        let mut other = worker(&keyring);
        let updates = other.run(new_item(LOGIN, "Bank", &[], "opensesame"));
        assert!(said(&updates)[0].contains("new item"));

        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        let mut heard = None;
        while std::time::Instant::now() < deadline && heard.is_none() {
            let arrived = listening
                .wait_for_message(Duration::from_millis(50))
                .expect("read the bus");
            if let Some(message) = arrived {
                if is_change(&message) {
                    heard = Some(message);
                }
            }
        }
        let heard = heard.expect("the keyring never said that anything changed");
        assert_eq!(heard.addressed().1, "ItemCreated");
    }

    #[test]
    fn the_test_bus_is_named_the_way_a_real_one_is() {
        let keyring = FakeKeyring::start(Behaviour::Ordinary);
        let address = keyring.address();
        assert!(address.starts_with("unix:path=/"));
        assert!(seeddesk_app_services::dbus::socket_of(&address).is_some());
    }
}
