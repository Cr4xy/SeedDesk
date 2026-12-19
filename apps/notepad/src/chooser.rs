//! Open/Save-as questions delegated to File Explorer via seeddesk_app_services::file_question
//! instead of an in-window panel.
//! Notepad's own saved files live in its store without filesystem paths, so they are exposed as a
//! virtual place whose rows File Explorer returns by id.

use std::path::Path;
use std::sync::{Arc, Condvar, Mutex, PoisonError, Weak};
use std::time::Instant;

use seeddesk_app_documents::document::{self, Recent};
use seeddesk_app_services::file_chooser::{Item, Place, Purpose};
use seeddesk_app_services::file_question::{PlaceSource, PlaceUpdate, Question};
use seeddesk_app_services::regional::{self, Preferences};

use crate::store::{LibraryFailure, LibraryReader, Record};

pub const LIBRARY_LABEL: &str = "Notepad files";
/// And what it says when there are none yet. A place that is empty and says
/// nothing reads as a place that is broken.
pub const LIBRARY_WHEN_EMPTY: &str = "No saved Notepad files yet.";
/// What it says while it is being read. Until a read has finished, nobody
/// knows whether there are none.
pub const LIBRARY_CHECKING: &str = "Checking Notepad files…";

pub const LIBRARY_PLACE: usize = 0;
pub const RECENT_PLACE: usize = 1;

/// Builds an Open/Save-as Question; Open adds virtual places for Notepad's library and recent
/// files.
/// Save-as omits both places intentionally because it writes to a filesystem path, whereas
/// Notepad's own files are named rather than path-saved.
pub fn question(
    purpose: Purpose,
    start: &Path,
    suggestion: &str,
    library: &Library,
    recent: &Recent,
) -> Question {
    // Notepad opens whatever it is handed, so it offers everything and says
    // so, rather than hiding a file somebody meant to read.
    let question = document::file_question(purpose, start, Vec::new(), suggestion);
    if purpose.names_a_file() {
        return question;
    }
    question
        .with_place_source(library.source())
        .with_place_source(recent.source())
}

fn library_items(library: Vec<Record>) -> Vec<Item> {
    library
        .into_iter()
        .map(|record| Item {
            label: record.title(),
            detail: crate::messages::text("Notepad file").to_owned(),
            id: record.id,
        })
        .collect()
}

type Read = dyn Fn() -> Result<Vec<Record>, LibraryFailure> + Send + Sync;

/// Worker-backed File Explorer place for Notepad's saved files, supporting Retry and loading/error
/// states.
/// Preserves last-known rows on failure and never misreports a failed read as an empty library.
pub struct Library {
    work: Arc<Work>,
    source: PlaceSource,
    seen: u64,
    failures: u32,
    retry_at: Option<Instant>,
}

struct Work {
    mail: Mutex<Mail>,
    changed: Condvar,
    read: Box<Read>,
    /// The rows of the last read that succeeded, kept in view after a failure.
    rows: Mutex<Option<Vec<Item>>>,
    /// The revision of the last finished read, and whether it failed for a
    /// reason only time can change.
    outcome: Mutex<Option<(u64, Option<bool>)>>,
    source: PlaceSource,
}

struct Mail {
    revision: u64,
    pending: Option<(u64, Preferences)>,
    closing: bool,
    #[cfg(test)]
    immediate: bool,
}

impl Library {
    /// One window's library, read on its own sleeping worker. Asking for a
    /// refresh only leaves a note for it.
    pub fn new(reader: LibraryReader) -> Self {
        let library = Self::with_reader(move || reader.read());
        // Tests read where the refresh is asked for, in order, on no worker.
        #[cfg(test)]
        {
            library.work.lock_mail().immediate = true;
        }
        #[cfg(not(test))]
        library.start();
        library
    }

    #[cfg(not(test))]
    fn start(&self) {
        let work = self.work.clone();
        if let Err(error) = std::thread::Builder::new()
            .name("notepad-library".into())
            .spawn(move || work.run())
        {
            // No question can be bound yet, so this reaches no desktop.
            self.work.publish_failure(
                1,
                &LibraryFailure {
                    reason: error.into(),
                    lasting: false,
                },
            );
        }
    }

    fn with_reader(
        read: impl Fn() -> Result<Vec<Record>, LibraryFailure> + Send + Sync + 'static,
    ) -> Self {
        let work = Arc::new_cyclic(|work: &Weak<Work>| {
            let refresh = work.clone();
            let initial = PlaceUpdate {
                place: Place {
                    label: crate::messages::text(LIBRARY_LABEL).to_owned(),
                    when_empty: crate::messages::text(LIBRARY_CHECKING).to_owned(),
                    items: Vec::new(),
                },
                status: Some(crate::messages::text(LIBRARY_CHECKING).to_owned()),
                retry: false,
                busy: true,
                revision: 1,
            };
            let source = PlaceSource::new(initial, move || {
                if let Some(work) = refresh.upgrade() {
                    work.request();
                }
            });
            Work {
                mail: Mutex::new(Mail {
                    revision: 1,
                    pending: None,
                    closing: false,
                    #[cfg(test)]
                    immediate: false,
                }),
                changed: Condvar::new(),
                read: Box::new(read),
                rows: Mutex::new(None),
                outcome: Mutex::new(None),
                source,
            }
        });
        let source = work.source.clone();
        Self {
            work,
            source,
            seen: 0,
            failures: 0,
            retry_at: None,
        }
    }

    /// The place to hand File Explorer. Clones share this one reader.
    pub fn source(&self) -> PlaceSource {
        self.source.clone()
    }

    pub fn refresh(&self) {
        self.source.refresh();
    }

    /// Follow finished reads on the window's clock. A read that failed for a
    /// passing reason is tried again at the shared retry pace while File
    /// Explorer is `asking`; a lasting refusal waits for the person's Retry.
    pub fn tick(&mut self, now: Instant, asking: bool) {
        let outcome = *self.work.lock_outcome();
        if let Some((revision, failure)) = outcome.filter(|(revision, _)| *revision > self.seen) {
            self.seen = revision;
            match failure {
                Some(false) => {
                    self.failures = self.failures.saturating_add(1);
                    self.retry_at = Some(now + retry_cadence().retry_after(self.failures));
                }
                Some(true) => self.retry_at = None,
                None => {
                    self.failures = 0;
                    self.retry_at = None;
                }
            }
        }
        if asking && self.retry_at.is_some_and(|due| now >= due) {
            self.retry_at = None;
            self.refresh();
        }
    }

    #[cfg(test)]
    pub fn retry_at(&self) -> Option<Instant> {
        self.retry_at
    }

    /// A library read by `read` on no worker at all: each requested read
    /// runs when the test calls [`Self::step_for_test`].
    #[cfg(test)]
    pub fn manual(
        read: impl Fn() -> Result<Vec<Record>, LibraryFailure> + Send + Sync + 'static,
    ) -> Self {
        Self::with_reader(read)
    }

    #[cfg(test)]
    pub fn step_for_test(&self) -> bool {
        let pending = self.work.lock_mail().pending.take();
        pending.is_some_and(|(revision, preferences)| {
            self.work.step(revision, &preferences);
            true
        })
    }
}

impl Drop for Library {
    fn drop(&mut self) {
        // The worker ends after any read it is in; the window never waits.
        self.work.lock_mail().closing = true;
        self.work.changed.notify_one();
    }
}

fn retry_cadence() -> seeddesk_app_services::refresh::Cadence {
    seeddesk_app_services::refresh::Cadence::every(std::time::Duration::from_secs(30)).retrying(
        std::time::Duration::from_secs(1),
        std::time::Duration::from_secs(30),
    )
}

impl Work {
    fn lock_mail(&self) -> std::sync::MutexGuard<'_, Mail> {
        self.mail.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn lock_rows(&self) -> std::sync::MutexGuard<'_, Option<Vec<Item>>> {
        self.rows.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn lock_outcome(&self) -> std::sync::MutexGuard<'_, Option<(u64, Option<bool>)>> {
        self.outcome.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Called from the place's refresh, possibly on the window: memory only.
    fn request(&self) {
        let mut mail = self.lock_mail();
        if mail.closing {
            return;
        }
        mail.revision = mail.revision.saturating_add(1);
        // Capture regional preferences on the caller thread before dispatching to the worker.
        mail.pending = Some((mail.revision, regional::preferences()));
        #[cfg(test)]
        if mail.immediate {
            let (revision, preferences) = mail.pending.take().expect("the request just made");
            drop(mail);
            self.step(revision, &preferences);
            return;
        }
        drop(mail);
        self.changed.notify_one();
    }

    #[cfg_attr(test, allow(dead_code))]
    fn run(&self) {
        loop {
            let (revision, preferences) = {
                let mut mail = self.lock_mail();
                loop {
                    if let Some(pending) = mail.pending.take() {
                        break pending;
                    }
                    if mail.closing {
                        return;
                    }
                    mail = self
                        .changed
                        .wait(mail)
                        .unwrap_or_else(PoisonError::into_inner);
                }
            };
            self.step(revision, &preferences);
        }
    }

    fn step(&self, revision: u64, preferences: &Preferences) {
        regional::with_preferences(preferences, || {
            let source = &self.source;
            let mut checking = source.cached();
            checking.revision = revision;
            checking.busy = true;
            checking.retry = false;
            checking.status = Some(crate::messages::text(LIBRARY_CHECKING).to_owned());
            if self.lock_rows().is_none() {
                checking.place.when_empty = crate::messages::text(LIBRARY_CHECKING).to_owned();
            }
            source.publish(checking);
            match (self.read)() {
                Ok(records) => {
                    let items = library_items(records);
                    *self.lock_rows() = Some(items.clone());
                    *self.lock_outcome() = Some((revision, None));
                    source.publish(PlaceUpdate {
                        place: Place {
                            label: crate::messages::text(LIBRARY_LABEL).to_owned(),
                            when_empty: crate::messages::text(LIBRARY_WHEN_EMPTY).to_owned(),
                            items,
                        },
                        status: None,
                        retry: false,
                        busy: false,
                        revision,
                    });
                }
                Err(failure) => self.publish_failure(revision, &failure),
            }
        });
    }

    fn publish_failure(&self, revision: u64, failure: &LibraryFailure) {
        let rows = self.lock_rows().clone();
        let (key, heading) = if rows.is_some() {
            (
                "Notepad files could not be read again: {reason}. The list shows them as they were last read.",
                "Notepad files could not be read again. The list shows them as they were last read.",
            )
        } else {
            (
                "Notepad files could not be read: {reason}",
                "Notepad files could not be read.",
            )
        };
        let status =
            crate::messages::context(key, &[], "reason", failure.reason.clone(), heading).render();
        *self.lock_outcome() = Some((revision, Some(failure.lasting)));
        self.source.publish(PlaceUpdate {
            place: Place {
                label: crate::messages::text(LIBRARY_LABEL).to_owned(),
                when_empty: status.clone(),
                items: rows.unwrap_or_default(),
            },
            status: Some(status),
            retry: true,
            busy: false,
            revision,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::{
        question, Library, LIBRARY_CHECKING, LIBRARY_PLACE, LIBRARY_WHEN_EMPTY, RECENT_PLACE,
    };
    use crate::store::{Backing, LibraryFailure, Record};
    use seeddesk_app_documents::document::Recent;
    use seeddesk_app_services::file_chooser::Purpose;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    fn saved(id: &str, name: &str) -> Record {
        Record {
            id: id.to_owned(),
            sequence: 0,
            open: false,
            backing: Backing::Local {
                name: Some(name.to_owned()),
                saved: true,
            },
            modified: false,
            line_ending: crate::store::StoredLineEnding::default(),
            disk: None,
            encoding: Default::default(),
            recovered: false,
        }
    }

    type Reads = Arc<Mutex<Vec<Result<Vec<Record>, LibraryFailure>>>>;

    fn scripted() -> (Library, Reads) {
        let reads: Reads = Arc::default();
        let next = reads.clone();
        let library = Library::manual(move || next.lock().unwrap().remove(0));
        (library, reads)
    }

    fn failure(reason: &str, lasting: bool) -> LibraryFailure {
        LibraryFailure {
            reason: reason.into(),
            lasting,
        }
    }

    #[test]
    fn notepads_own_files_are_offered_as_a_place_of_their_own() {
        let (library, reads) = scripted();
        reads
            .lock()
            .unwrap()
            .push(Ok(vec![saved("a1", "Shopping"), saved("b2", "Ideas")]));
        library.refresh();
        assert!(library.step_for_test());
        let update = library.source().cached();
        assert_eq!(update.place.items.len(), 2);
        assert_eq!(update.place.items[0].label, "Shopping");
        assert_eq!(update.place.items[0].id, "a1");
        assert_eq!(update.place.when_empty, LIBRARY_WHEN_EMPTY);
        assert!(!update.busy && !update.retry && update.status.is_none());
    }

    #[test]
    fn an_unread_library_is_checking_and_only_a_finished_read_says_it_is_empty() {
        let (library, reads) = scripted();
        let update = library.source().cached();
        assert!(update.busy);
        assert_eq!(update.place.when_empty, LIBRARY_CHECKING);
        assert_eq!(update.status.as_deref(), Some(LIBRARY_CHECKING));
        reads.lock().unwrap().push(Ok(Vec::new()));
        library.refresh();
        assert!(library.step_for_test());
        let update = library.source().cached();
        assert!(!update.busy);
        assert!(update.place.items.is_empty());
        assert_eq!(update.place.when_empty, LIBRARY_WHEN_EMPTY);
    }

    #[test]
    fn a_library_that_cannot_be_read_says_why_and_never_that_it_is_empty() {
        let (library, reads) = scripted();
        reads
            .lock()
            .unwrap()
            .push(Err(failure("the disk went away", false)));
        library.refresh();
        assert!(library.step_for_test());
        let update = library.source().cached();
        assert!(update.retry && !update.busy);
        assert!(update.place.items.is_empty());
        assert_ne!(update.place.when_empty, LIBRARY_WHEN_EMPTY);
        assert!(update.place.when_empty.contains("the disk went away"));
        assert!(update.status.unwrap().contains("the disk went away"));

        reads
            .lock()
            .unwrap()
            .push(Ok(vec![saved("a1", "Shopping")]));
        library.refresh();
        assert!(library.step_for_test());
        let update = library.source().cached();
        assert!(!update.retry && update.status.is_none());
        assert_eq!(update.place.items[0].id, "a1");
    }

    #[test]
    fn a_failed_read_after_a_good_one_keeps_the_rows_last_read() {
        let (library, reads) = scripted();
        reads
            .lock()
            .unwrap()
            .push(Ok(vec![saved("a1", "Shopping")]));
        reads
            .lock()
            .unwrap()
            .push(Err(failure("locked away", true)));
        library.refresh();
        library.step_for_test();
        library.refresh();
        let checking = library.source().cached();
        assert_eq!(
            checking.place.items.len(),
            1,
            "a refresh keeps the rows in view"
        );
        library.step_for_test();
        let update = library.source().cached();
        assert_eq!(update.place.items[0].id, "a1");
        assert!(update.retry);
        let status = update.status.unwrap();
        assert!(status.contains("locked away") && status.contains("last read"));
        assert_ne!(update.place.when_empty, LIBRARY_WHEN_EMPTY);
    }

    #[test]
    fn refreshes_waiting_together_are_read_once() {
        let (library, reads) = scripted();
        reads
            .lock()
            .unwrap()
            .push(Ok(vec![saved("a1", "Shopping")]));
        library.refresh();
        library.refresh();
        library.refresh();
        assert!(library.step_for_test());
        assert!(!library.step_for_test());
        assert!(reads.lock().unwrap().is_empty());
        assert_eq!(library.source().cached().place.items.len(), 1);
    }

    #[test]
    fn only_a_passing_failure_is_retried_and_only_while_asked() {
        for lasting in [false, true] {
            let (mut library, reads) = scripted();
            reads.lock().unwrap().push(Err(failure("busy", lasting)));
            library.refresh();
            library.step_for_test();
            let start = Instant::now();
            library.tick(start, true);
            assert_eq!(library.retry_at().is_some(), !lasting);
            let later = start + Duration::from_secs(60);
            library.tick(later, false);
            assert!(
                !library.step_for_test(),
                "nothing is read while nobody asks"
            );
            reads.lock().unwrap().push(Ok(Vec::new()));
            library.tick(later, true);
            assert_eq!(library.step_for_test(), !lasting);
            if !lasting {
                library.tick(later, true);
                assert!(library.retry_at().is_none(), "a good read ends the retries");
            }
        }
    }

    #[test]
    fn an_open_offers_the_library_and_the_recent_files_and_a_save_does_not() {
        let (library, reads) = scripted();
        reads
            .lock()
            .unwrap()
            .push(Ok(vec![saved("a1", "Shopping")]));
        let recent = Recent::unkept();
        let opening = question(Purpose::Open, &PathBuf::from("/tmp"), "", &library, &recent);
        assert_eq!(opening.places().len(), 2);
        assert_eq!(opening.places()[LIBRARY_PLACE].label, "Notepad files");
        assert_eq!(opening.places()[RECENT_PLACE].label, "Recent files");
        assert!(opening.filters().is_empty(), "Notepad opens every file");
        assert!(library.step_for_test(), "asking requested a fresh read");

        let saving = question(
            Purpose::Save,
            &PathBuf::from("/tmp"),
            "notes.txt",
            &library,
            &recent,
        );
        assert!(
            saving.places().is_empty(),
            "a Save as writes to the filesystem; Notepad's own files are named, not saved somewhere"
        );
        assert_eq!(saving.name(), "notes.txt");
        assert_eq!(saving.folder(), Some(PathBuf::from("/tmp").as_path()));
        assert!(!library.step_for_test(), "a Save as reads no library");
    }
}
