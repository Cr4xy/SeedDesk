//! Unsaved printer choices stay in memory until window close, when one copy is written via Keeper
//! and the window closes only once it is on disk.
//! Restored choices reach the printing service only on an explicit Save; nothing here adds a
//! printer or saves a preference by itself.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use seeddesk_app_documents::document::recovery::{self, Description, Orphan, Slot};
use seeddesk_app_storage::homes::Home;
use seeddesk_app_storage::saved::{self, Format, OperationTask, Saved};
use seeddesk_printing::{Options, QueueIdentity};
use serde::{Deserialize, Serialize};

use crate::service_locale::DeferredText;

const DIRECTORY: &str = "printer-drafts";

/// The longest text a kept field may hold, as the Add printer fields allow.
const LONGEST_TEXT: usize = 1024;

#[derive(Clone, Debug, PartialEq)]
pub struct QueueDraft {
    /// Window-local queue sighting, or None when recovered from an earlier window or after the
    /// queue vanished.
    /// Unmatched choices are only shown with a warning to check them and are never sent unseen.
    pub seen: Option<u64>,
    /// Scheduler-reported queue occurrence; outlives the window so restored choices apply without
    /// warning only to that exact occurrence, never to another queue reusing its name.
    pub identity: Option<QueueIdentity>,
    /// The choices, the copies as last settled among them.
    pub options: Options,
    /// What the copies field holds, exactly as typed.
    pub copies: String,
    /// Whether the copies field held the keys, so what it holds is still to
    /// be settled into the number of copies.
    pub editing_copies: bool,
    /// The queue's own defaults when these choices were last looked at.
    pub reported: Options,
    pub failure: Option<DeferredText>,
}

impl QueueDraft {
    pub fn made_for(&self, identity: Option<&QueueIdentity>, seen: Option<u64>) -> bool {
        match (&self.identity, identity) {
            (Some(kept), Some(now)) => kept == now,
            _ => self.seen.is_some() && self.seen == seen,
        }
    }

    fn kept(&self) -> KeptQueue {
        KeptQueue {
            identity: self.identity.clone(),
            options: self.options.clone(),
            copies: self.copies.clone(),
            editing_copies: self.editing_copies,
            reported: self.reported.clone(),
            failure: self.failure.as_ref().map(ToString::to_string),
        }
    }

    pub fn recovered(kept: KeptQueue) -> Self {
        Self {
            seen: None,
            identity: kept.identity,
            options: kept.options,
            copies: kept.copies,
            editing_copies: kept.editing_copies,
            reported: kept.reported,
            failure: kept.failure.map(DeferredText::from),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Kept {
    #[serde(default)]
    pub queues: BTreeMap<String, KeptQueue>,
    #[serde(default)]
    pub setup: Setup,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeptQueue {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity: Option<QueueIdentity>,
    pub options: Options,
    pub copies: String,
    #[serde(default)]
    pub editing_copies: bool,
    pub reported: Options,
    #[serde(default)]
    pub failure: Option<String>,
}

/// What was typed on the Add printer tab: never a printer, only its setup.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Setup {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub address: String,
}

impl Setup {
    pub fn is_empty(&self) -> bool {
        self.name.is_empty() && self.address.is_empty()
    }
}

impl Kept {
    pub fn is_empty(&self) -> bool {
        self.queues.is_empty() && self.setup.is_empty()
    }

    /// Whether this copy and `other` both hold choices for one queue, or
    /// both hold typed setup: taking both into one window would lose one.
    fn overlaps(&self, other: &Self) -> bool {
        (!self.setup.is_empty() && !other.setup.is_empty())
            || self
                .queues
                .keys()
                .any(|name| other.queues.contains_key(name))
    }

    pub fn insert(&mut self, queue: &str, draft: &QueueDraft) {
        self.queues.insert(queue.to_owned(), draft.kept());
    }
}

impl Saved for Kept {
    const FORMAT: Format = Format::versioned("schema", 1, 0).compact();

    fn settled(self) -> Result<Self, String> {
        let long = |text: &str| text.len() > LONGEST_TEXT;
        if self
            .queues
            .keys()
            .any(|name| !seeddesk_printing::valid_name(name))
            || self
                .queues
                .values()
                .any(|queue| long(&queue.copies) || queue.failure.as_deref().is_some_and(long))
            || long(&self.setup.name)
            || long(&self.setup.address)
        {
            return Err("it names a queue that cannot exist or holds overlong text".into());
        }
        Ok(self)
    }
}

/// What looking for an earlier window's copies found: each readable copy
/// with its choices, claimed by this window, and words for the unreadable.
pub struct Looked {
    pub found: Vec<(Orphan, Kept)>,
    pub notices: Vec<String>,
}

/// Look for the copies earlier windows left in `directory`. Off the window's
/// thread: it reads every copy whole.
fn look(directory: &Path) -> Looked {
    let recovery::Found {
        orphans,
        mut notices,
    } = recovery::orphans_with_notices(directory);
    let mut found = Vec::new();
    for orphan in orphans {
        match saved::from_bytes::<Kept>(&orphan.bytes) {
            Ok(kept) => found.push((orphan, kept)),
            Err(why) => {
                notices.push(format!(
                    "A copy of unsaved printer choices could not be read: {why}. It is kept."
                ));
                orphan.keep_for_later();
            }
        }
    }
    Looked { found, notices }
}

/// One write of this window's copy, carried by its worker with everything it
/// owns, and carried back.
struct Publication {
    directory: Option<PathBuf>,
    slot: Option<Slot>,
    adopted: Vec<Orphan>,
    kept: Kept,
    result: Result<(), String>,
}

impl Publication {
    /// Writes (or removes, if empty) this window's copy first, and removes adopted earlier-window
    /// copies only after that succeeds.
    fn run(mut self) -> Self {
        self.result = self.write();
        if self.result.is_ok() {
            for orphan in self.adopted.drain(..) {
                orphan.discard();
            }
        }
        self
    }

    fn write(&mut self) -> Result<(), String> {
        if self.kept.is_empty() {
            if let Some(slot) = &mut self.slot {
                slot.clear();
            }
            return Ok(());
        }
        let slot = match self.slot.take() {
            Some(slot) => slot,
            None => {
                let directory = self
                    .directory
                    .as_deref()
                    .ok_or_else(|| "This session has no place to keep them.".to_owned())?;
                Slot::claim(directory).map_err(|error| error.to_string())?
            }
        };
        let slot = self.slot.insert(slot);
        let bytes = saved::to_bytes(&self.kept)?;
        slot.store_synced(&Description::now("Printers", None), &bytes)
    }
}

#[cfg(test)]
type HeldWork = std::rc::Rc<std::cell::RefCell<Vec<Box<dyn FnOnce()>>>>;

#[derive(Default)]
enum Executor {
    #[default]
    Background,
    #[cfg(test)]
    Held(HeldWork),
}

impl Executor {
    fn start<T: Send + 'static>(
        &self,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> OperationTask<T> {
        match self {
            Self::Background => OperationTask::start(move || Ok(work()), crate::wake::ring)
                .unwrap_or_else(|refused| OperationTask::ready(Err(refused))),
            #[cfg(test)]
            Self::Held(queue) => {
                let (send, receive) = std::sync::mpsc::channel();
                queue.borrow_mut().push(Box::new(move || {
                    let _ = send.send(Ok(work()));
                }));
                OperationTask::from_receiver(receive)
            }
        }
    }
}

#[derive(Default)]
pub struct Keeper {
    directory: Option<PathBuf>,
    executor: Executor,
    /// This window's own recovery place, once it has one, unless a write
    /// holds it.
    slot: Option<Slot>,
    /// Earlier windows' copies whose choices this window shows, held so no
    /// other window takes them too, until this window's copy replaces them.
    adopted: Vec<Orphan>,
    /// What the disk holds for this window: its own copy and the copies it
    /// took in, together.
    persisted: Kept,
    writing: Option<(Kept, OperationTask<Publication>)>,
    failure: Option<String>,
    looking: Option<OperationTask<Looked>>,
    /// Why earlier copies could not be read, until a look succeeds.
    notices: Vec<String>,
    /// A copy that could not be taken in beside the others stays on the disk
    /// for the next window.
    left_for_later: bool,
    /// Choices an earlier window kept are shown again, and the person has not
    /// yet done anything since.
    restored: bool,
    closing: bool,
}

impl Keeper {
    pub fn of_settings() -> Self {
        Self::in_directory(
            Home::State
                .app_directory("seeddesk-settings")
                .map(|directory| directory.join(DIRECTORY)),
        )
    }

    pub fn in_directory(directory: Option<PathBuf>) -> Self {
        Self {
            directory,
            ..Self::default()
        }
    }

    #[cfg(test)]
    pub fn held_for_test(directory: Option<PathBuf>) -> Self {
        Self {
            executor: Executor::Held(Default::default()),
            ..Self::in_directory(directory)
        }
    }

    #[cfg(test)]
    pub fn run_held_for_test(&self) -> usize {
        let Executor::Held(queue) = &self.executor else {
            return 0;
        };
        let held = std::mem::take(&mut *queue.borrow_mut());
        let count = held.len();
        for work in held {
            work();
        }
        count
    }

    pub fn look(&mut self) {
        if self.looking.is_some() {
            return;
        }
        if let Some(directory) = self.directory.clone() {
            self.looking = Some(self.executor.start(move || look(&directory)));
        }
    }

    pub fn look_failed(&self) -> bool {
        !self.notices.is_empty() && self.looking.is_none()
    }

    /// What the last look found, once it is back: each copy, to be taken in
    /// with [`Keeper::adopt`] or left with [`Orphan::keep_for_later`].
    pub fn take_look(&mut self) -> Option<Vec<(Orphan, Kept)>> {
        let answer = self.looking.as_ref()?.poll()?;
        self.looking = None;
        match answer {
            Ok(looked) => {
                self.notices = looked.notices;
                Some(looked.found)
            }
            Err(stopped) => {
                self.notices = vec![stopped];
                Some(Vec::new())
            }
        }
    }

    /// Take in an earlier window's copy whose choices this window now shows.
    /// The disk holds them already.
    pub fn adopt(&mut self, orphan: Orphan, kept: &Kept) {
        for (name, queue) in &kept.queues {
            self.persisted.queues.insert(name.clone(), queue.clone());
        }
        if !kept.setup.is_empty() {
            self.persisted.setup = kept.setup.clone();
        }
        self.adopted.push(orphan);
        self.restored = true;
    }

    pub fn acknowledge(&mut self) {
        self.restored = false;
        self.left_for_later = false;
    }

    pub fn fits(current: &Kept, kept: &Kept) -> bool {
        !current.overlaps(kept)
    }

    pub fn leave_for_later(&mut self, orphan: Orphan) {
        self.left_for_later = true;
        orphan.keep_for_later();
    }

    /// The words to show about kept copies, if any, and whether they tell of
    /// a failure.
    pub fn notice(&self) -> Option<(DeferredText, bool)> {
        let d = |key| crate::service_locale::deferred(key, &[]);
        if let Some(failure) = &self.failure {
            return Some((
                d("Your unsaved printer choices could not be kept for the next time Settings opens.")
                    .with_raw_detail(failure.clone()),
                true,
            ));
        }
        if !self.notices.is_empty() {
            return Some((
                d("Unsaved printer choices kept from an earlier window could not be read. They stay on this computer; press Refresh to try again."),
                true,
            ));
        }
        if self.left_for_later {
            return Some((
                d("More unsaved printer choices are kept for the next time Settings opens."),
                false,
            ));
        }
        self.restored.then(|| {
            (
                d("Unsaved printer choices from the last time Settings was open are shown again. They are not saved yet."),
                false,
            )
        })
    }

    /// Starts writing unsaved changes on window close; after a failed write it does not auto-retry,
    /// letting the close prompt offer retry, discard, or stay.
    pub fn prepare_close(&mut self, current: Kept) {
        self.closing = true;
        if self.failure.is_none() && current != self.persisted {
            self.publish(current);
        }
    }

    /// The close was withdrawn. A write already on its way still finishes.
    pub fn cancel_close(&mut self) {
        self.closing = false;
    }

    pub fn retry(&mut self, current: Kept) {
        self.closing = true;
        self.failure = None;
        self.publish(current);
    }

    pub fn poll(&mut self) -> bool {
        let mut changed = false;
        if let Some(answer) = self.writing.as_ref().and_then(|(_, task)| task.poll()) {
            let (kept, _) = self.writing.take().expect("a write was collected");
            changed = true;
            match answer {
                Ok(publication) => {
                    self.slot = publication.slot;
                    self.adopted = publication.adopted;
                    match publication.result {
                        Ok(()) => self.persisted = kept,
                        Err(failure) => self.failure = Some(failure),
                    }
                }
                Err(stopped) => self.failure = Some(stopped),
            }
        }
        changed
    }

    pub fn wants_current(&self) -> bool {
        self.closing && self.writing.is_none() && self.failure.is_none()
    }

    pub fn publish_if_changed(&mut self, current: Kept) {
        if current != self.persisted {
            self.publish(current);
        }
    }

    fn publish(&mut self, kept: Kept) {
        if self.writing.is_some() {
            return;
        }
        let publication = Publication {
            directory: self.directory.clone(),
            slot: self.slot.take(),
            adopted: std::mem::take(&mut self.adopted),
            kept: kept.clone(),
            result: Ok(()),
        };
        self.writing = Some((kept, self.executor.start(move || publication.run())));
    }

    pub fn close_state(&self, current: &Kept) -> CloseState {
        if *current == self.persisted
            && self
                .writing
                .as_ref()
                .is_none_or(|(writing, _)| writing == current)
        {
            return CloseState::Kept;
        }
        if self.failure.is_some() || !self.closing {
            CloseState::Unsaved
        } else {
            CloseState::Keeping
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloseState {
    Kept,
    Keeping,
    Unsaved,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn queue(copies: &str, failure: Option<&str>) -> KeptQueue {
        KeptQueue {
            identity: None,
            options: Options {
                media: "na_letter_8.5x11in".into(),
                sides: "two-sided-long-edge".into(),
                color: "monochrome".into(),
                copies: 3,
            },
            copies: copies.into(),
            editing_copies: true,
            reported: Options {
                copies: 1,
                ..Options::default()
            },
            failure: failure.map(str::to_owned),
        }
    }

    #[test]
    fn a_kept_copy_holds_every_queue_raw_copies_failures_and_partial_setup() {
        let mut kept = Kept::default();
        kept.queues.insert("Alpha".into(), queue("0 ", None));
        kept.queues
            .insert("Beta".into(), queue("1 2", Some("Disk full.")));
        kept.setup = Setup {
            name: "Office".into(),
            address: "ipps://".into(),
        };
        kept.queues.get_mut("Beta").unwrap().identity = Some(QueueIdentity {
            scheduler: seeddesk_printing::SchedulerIdentity {
                boot: "boot".into(),
                pid: 631,
                start: 7,
                socket_device: 1,
                socket_inode: 2,
            },
            printer_id: 1,
        });
        let bytes = saved::to_bytes(&kept).unwrap();
        assert_eq!(saved::from_bytes::<Kept>(&bytes).unwrap(), kept);
        let draft = QueueDraft::recovered(kept.queues["Beta"].clone());
        assert_eq!(draft.seen, None, "recovered choices are never confirmed");
        let mut again = Kept::default();
        again.insert("Beta", &draft);
        assert_eq!(again.queues["Beta"], kept.queues["Beta"]);
    }

    #[test]
    fn a_future_or_impossible_copy_is_refused_rather_than_misread() {
        assert!(saved::from_bytes::<Kept>(br#"{"schema":2,"queues":{}}"#).is_err());
        let mut kept = Kept::default();
        kept.queues
            .insert("not a queue/name".into(), queue("1", None));
        let bytes = saved::to_bytes(&kept);
        assert!(bytes.is_err() || saved::from_bytes::<Kept>(&bytes.unwrap()).is_err());
        let long = Kept {
            setup: Setup {
                name: "x".repeat(LONGEST_TEXT + 1),
                address: String::new(),
            },
            ..Kept::default()
        };
        let bytes = saved::to_bytes(&long);
        assert!(bytes.is_err() || saved::from_bytes::<Kept>(&bytes.unwrap()).is_err());
    }

    #[test]
    fn copies_overlap_only_on_a_shared_queue_or_both_holding_setup() {
        let mut first = Kept::default();
        first.queues.insert("Alpha".into(), queue("1", None));
        let mut second = Kept::default();
        second.queues.insert("Beta".into(), queue("1", None));
        assert!(Keeper::fits(&first, &second));
        second.queues.insert("Alpha".into(), queue("2", None));
        assert!(!Keeper::fits(&first, &second));
        let mut third = Kept::default();
        third.setup.name = "Office".into();
        assert!(Keeper::fits(&first, &third));
        first.setup.address = "ipp://".into();
        assert!(!Keeper::fits(&first, &third));
    }
}
