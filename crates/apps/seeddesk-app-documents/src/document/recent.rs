//! Newest-first recent-files list merged on disk via `saved::Document::update` (non-UTF-8 paths
//! skipped; missing files hidden but kept until an explicit open fails in case media remounts). Two
//! lanes (coalesced history + 1 active / 1 replaceable pending stat) keep stalled stats from
//! blocking writes; close cancels metadata without joining and drains only history writes.

use crate::file_question::{PlaceSource, PlaceUpdate};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, PoisonError};

use serde::{Deserialize, Serialize};

use crate::homes::Home;
use crate::saved::{self, Format, Saved};
use seeddesk_app_services::file_chooser::{Item, Place};

pub const LIMIT: usize = 12;

pub const FILE: &str = "recent-files.json";

pub const PLACE_LABEL: &str = "Recent files";

pub const PLACE_WHEN_EMPTY: &str = "Nothing has been opened or saved here yet.";

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Written {
    /// Newest first.
    #[serde(default)]
    files: Vec<String>,
}

impl Saved for Written {
    const FORMAT: Format = Format::versioned("schema", 1, 256 * 1024)
        .ending_with_newline()
        .owner_only();

    fn settled(mut self) -> Result<Self, String> {
        // A list a person edited by hand may name one file twice or say more
        // than the list keeps; the first mention is the newest.
        let mut seen = std::collections::HashSet::new();
        self.files.retain(|file| {
            !file.is_empty() && Path::new(file).is_absolute() && seen.insert(file.clone())
        });
        self.files.truncate(LIMIT);
        Ok(self)
    }
}

#[derive(Debug)]
pub struct Recent {
    store: Option<saved::Document<Written>>,
    files: Vec<PathBuf>,
    unreadable: Option<saved::Unreadable>,
    unwritable: Option<saved::Unwritable>,
    existed: bool,
    pending: Vec<Change>,
    notice: Option<String>,
    owner: Option<Arc<Owner>>,
    reader: std::sync::OnceLock<Arc<std::sync::OnceLock<Arc<Owner>>>>,
    lookup_failures: Mutex<Vec<String>>,
}

impl Clone for Recent {
    fn clone(&self) -> Self {
        let reader = std::sync::OnceLock::new();
        let _ = reader.set(self.reader_cell().clone());
        Self {
            store: self.store.clone(),
            files: self.files.clone(),
            unreadable: self.unreadable.clone(),
            unwritable: self.unwritable.clone(),
            existed: self.existed,
            pending: self.pending.clone(),
            notice: self.notice.clone(),
            owner: self.owner.clone(),
            reader,
            lookup_failures: Mutex::new(
                self.lookup_failures
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .clone(),
            ),
        }
    }
}

#[derive(Clone, Debug)]
enum Change {
    Note(String),
    Forget(String),
    Clear,
}

struct Mail {
    version: u64,
    requested: bool,
    presentation_requested: bool,
    changes: Vec<Change>,
    closing: bool,
    ready: Option<(u64, Recent)>,
}
struct Work {
    mail: Mutex<Mail>,
    changed: Condvar,
    source: PlaceSource,
    dirty: std::sync::atomic::AtomicBool,
    metadata: Mutex<Option<Arc<Metadata>>>,
    presentation: Mutex<(crate::regional::Language, Recent)>,
    worker_failure: Mutex<Option<String>>,
}
impl Work {
    fn project_words(recent: &Recent, update: &mut PlaceUpdate, worker_failure: Option<&str>) {
        update.place.label = crate::localization::text(PLACE_LABEL).into();
        update.place.when_empty = recent.unreadable.as_ref().map_or_else(
            || {
                if update.busy && update.place.items.is_empty() {
                    crate::localization::text("Checking recent files…").into()
                } else {
                    crate::localization::text(PLACE_WHEN_EMPTY).into()
                }
            },
            |reason| recent_reason(reason.why()),
        );
        let failures = recent
            .lookup_failures
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let history = recent.status();
        update.status = if update.busy {
            Some(history.map_or_else(
                || crate::localization::text("Checking recent files…").into(),
                |status| crate::localization::with_detail("Checking recent files…", &status),
            ))
        } else {
            compose_status(&failures, history)
        };
        if let Some(detail) = worker_failure {
            update.status = Some(crate::localization::with_detail(
                "recent.read.failed",
                detail,
            ));
        }
    }
    fn refresh_language(&self) {
        let mut presentation = self
            .presentation
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let preferences = crate::regional::preferences();
        if presentation.0 == preferences.language {
            return;
        }
        let failure = self
            .worker_failure
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        crate::regional::with_preferences(&preferences, || {
            self.source.reword_cached(|update, shown| {
                Self::project_words(&presentation.1, update, failure.as_deref());
                shown.label.clone_from(&update.place.label);
                shown.when_empty.clone_from(&update.place.when_empty);
            })
        });
        presentation.0 = preferences.language;
        drop(presentation);
        let mut mail = self.mail.lock().unwrap_or_else(PoisonError::into_inner);
        mail.presentation_requested = true;
        self.changed.notify_one();
    }
    /// The typed snapshot and its current-language projection become visible
    /// together. Only short memory locks are held; service delivery happens later.
    fn cache_completion(
        &self,
        version: u64,
        recent: &mut Recent,
        mut update: PlaceUpdate,
        failure: Option<String>,
    ) -> bool {
        let mut mail = self.mail.lock().unwrap_or_else(PoisonError::into_inner);
        if version != mail.version || mail.closing {
            return false;
        }
        let mut ready = recent.clone();
        let waiting_notice = mail
            .ready
            .as_mut()
            .and_then(|(_, ready)| ready.notice.take());
        ready.notice = recent.notice.take().or(waiting_notice);
        mail.ready = Some((version, ready));
        let mut display = recent.clone();
        display.owner = None;
        display.reader = std::sync::OnceLock::new();
        let mut presentation = self
            .presentation
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let preferences = crate::regional::preferences();
        crate::regional::with_preferences(&preferences, || {
            Self::project_words(&display, &mut update, failure.as_deref())
        });
        if self.source.cache_publication(update) {
            *self
                .worker_failure
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = failure;
            *presentation = (preferences.language, display);
        }
        true
    }
    fn complete(&self, version: u64, recent: &mut Recent, update: PlaceUpdate) -> bool {
        self.complete_with_failure(version, recent, update, None)
    }
    fn complete_with_failure(
        &self,
        version: u64,
        recent: &mut Recent,
        update: PlaceUpdate,
        failure: Option<String>,
    ) -> bool {
        self.complete_between(version, recent, update, failure, || {})
    }
    fn complete_between(
        &self,
        version: u64,
        recent: &mut Recent,
        update: PlaceUpdate,
        failure: Option<String>,
        between: impl FnOnce(),
    ) -> bool {
        if !self.cache_completion(version, recent, update, failure) {
            return false;
        }
        // The deterministic hook sits at the real publication boundary, after
        // every model lock is released and before the reader delivers its cache.
        between();
        self.source.publish_cached();
        true
    }
}

struct Owner {
    work: Arc<Work>,
    task: Mutex<Option<saved::ReadTask<()>>>,
    base: Recent,
}

// A question's service thread may still hold its source after the last window
// has gone. Exit must drain its changes without waiting for that lease to drop.
static READERS: Mutex<Vec<std::sync::Weak<Owner>>> = Mutex::new(Vec::new());

pub(super) fn finish_readers() {
    let readers = std::mem::take(&mut *READERS.lock().unwrap_or_else(PoisonError::into_inner));
    for reader in readers.into_iter().filter_map(|reader| reader.upgrade()) {
        if let Some(task) = reader.close_and_drain() {
            if reader.work.dirty.load(std::sync::atomic::Ordering::Relaxed) {
                let _ = task.finish();
            }
        }
    }
}

impl std::fmt::Debug for Owner {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RecentOwner")
            .finish_non_exhaustive()
    }
}
impl Owner {
    fn new(recent: Recent) -> Arc<Self> {
        Self::new_with(recent, |recent, work| {
            saved::ReadTask::start_cancellable(move |cancelled| {
                read_recent(recent, work, cancelled)
            })
        })
    }
    fn new_with(
        mut recent: Recent,
        start: impl FnOnce(Recent, Arc<Work>) -> Result<saved::ReadTask<()>, String>,
    ) -> Arc<Self> {
        recent.owner = None;
        recent.reader = std::sync::OnceLock::new();
        let owner = Arc::new_cyclic(|owner: &std::sync::Weak<Self>| {
            let refresh = owner.clone();
            let initial_preferences = crate::regional::preferences();
            let initial = crate::regional::with_preferences(&initial_preferences, || PlaceUpdate {
                place: Place {
                    label: crate::localization::text(PLACE_LABEL).into(),
                    when_empty: crate::localization::text("Checking recent files…").into(),
                    items: recent.files.iter().filter_map(|path| item(path)).collect(),
                },
                status: Some(crate::localization::text("Checking recent files…").into()),
                retry: false,
                busy: true,
                revision: 1,
            });
            let work = Arc::new(Work {
                mail: Mutex::new(Mail {
                    version: 1,
                    requested: true,
                    presentation_requested: false,
                    changes: Vec::new(),
                    closing: false,
                    ready: None,
                }),
                changed: Condvar::new(),
                source: PlaceSource::new(initial, move || {
                    if let Some(owner) = refresh.upgrade() {
                        owner.request(None);
                    }
                }),
                dirty: std::sync::atomic::AtomicBool::new(false),
                metadata: Mutex::new(None),
                presentation: Mutex::new((initial_preferences.language, recent.clone())),
                worker_failure: Mutex::new(None),
            });
            let base = recent.clone();
            let task = start(recent, work.clone());
            let task = match task {
                Ok(task) => Some(task),
                Err(reason) => {
                    let mut update = work.source.cached();
                    update.busy = false;
                    update.retry = true;
                    update.status = Some(crate::localization::with_detail(
                        "recent.read.failed",
                        &reason,
                    ));
                    *work
                        .worker_failure
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner) = Some(reason);
                    work.source.publish(update);
                    None
                }
            };
            Self {
                work,
                task: Mutex::new(task),
                base,
            }
        });
        super::recovery::finish_on_exit();
        let mut readers = READERS.lock().unwrap_or_else(PoisonError::into_inner);
        readers.retain(|reader| reader.strong_count() != 0);
        readers.push(Arc::downgrade(&owner));
        owner
    }

    fn close_and_drain(&self) -> Option<saved::ReadTask<()>> {
        let mut mail = self
            .work
            .mail
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        mail.closing = true;
        if let Some(metadata) = self
            .work
            .metadata
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
        {
            metadata.stop();
        }
        mail.requested |= self.work.dirty.load(std::sync::atomic::Ordering::Relaxed);
        self.work.changed.notify_one();
        drop(mail);
        self.task
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }
    fn request(&self, change: Option<Change>) {
        let mut mail = self
            .work
            .mail
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if mail.closing {
            return;
        }
        mail.version = mail
            .version
            .checked_add(1)
            .expect("recent request identity exhausted");
        mail.requested = true;
        *self
            .work
            .worker_failure
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = None;
        let mut update = self.work.source.cached();
        update.revision = mail.version;
        update.busy = true;
        update.retry = false;
        update.status = Some(crate::localization::text("Checking recent files…").into());
        self.work.source.cache(update);
        if let Some(change) = change {
            coalesce(&mut mail.changes, change);
            self.work
                .dirty
                .store(true, std::sync::atomic::Ordering::Relaxed);
        }
        self.work.changed.notify_one();
        let mut task = self.task.lock().unwrap_or_else(PoisonError::into_inner);
        if task.is_none() {
            let work = self.work.clone();
            let recent = self.base.clone();
            match saved::ReadTask::start_cancellable(move |cancelled| {
                read_recent(recent, work, cancelled)
            }) {
                Ok(started) => *task = Some(started),
                Err(reason) => {
                    let mut update = self.work.source.cached();
                    update.busy = false;
                    update.retry = true;
                    update.status = Some(crate::localization::with_detail(
                        "recent.read.failed",
                        &reason,
                    ));
                    *self
                        .work
                        .worker_failure
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner) = Some(reason);
                    self.work.source.cache(update);
                }
            }
        }
    }
}
impl Drop for Owner {
    fn drop(&mut self) {
        if let Some(task) = self.close_and_drain() {
            if self.work.dirty.load(std::sync::atomic::Ordering::Relaxed) {
                super::recovery::retain_reader(task);
            }
        }
        READERS
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|reader| reader.strong_count() != 0);
    }
}

struct MetadataMail {
    latest: Option<(Recent, u64)>,
}
struct Metadata {
    mail: Mutex<MetadataMail>,
    changed: Condvar,
    stopped: std::sync::atomic::AtomicBool,
    task: Mutex<Option<saved::ReadTask<()>>>,
}
impl Metadata {
    fn start(
        work: &Arc<Work>,
        mut lookup: impl FnMut(&Recent, u64, &std::sync::atomic::AtomicBool) -> PlaceUpdate
            + Send
            + 'static,
    ) -> Result<Arc<Self>, String> {
        let metadata = Arc::new(Self {
            mail: Mutex::new(MetadataMail { latest: None }),
            changed: Condvar::new(),
            stopped: std::sync::atomic::AtomicBool::new(false),
            task: Mutex::new(None),
        });
        let running = metadata.clone();
        let work = Arc::downgrade(work);
        let task = saved::ReadTask::start_cancellable_named("checking recent files", move |_| {
            loop {
                let next = {
                    let mut mail = running.mail.lock().unwrap_or_else(PoisonError::into_inner);
                    while mail.latest.is_none()
                        && !running.stopped.load(std::sync::atomic::Ordering::Relaxed)
                    {
                        mail = running
                            .changed
                            .wait(mail)
                            .unwrap_or_else(PoisonError::into_inner);
                    }
                    if running.stopped.load(std::sync::atomic::Ordering::Relaxed) {
                        break;
                    }
                    mail.latest.take()
                };
                let Some((mut recent, version)) = next else {
                    continue;
                };
                // No owner, history mailbox or file lock is held across a stat.
                let update = lookup(&recent, version, &running.stopped);
                if running.stopped.load(std::sync::atomic::Ordering::Relaxed) {
                    break;
                }
                if let Some(work) = work.upgrade() {
                    work.complete(version, &mut recent, update);
                } else {
                    break;
                }
            }
            Ok(())
        })?;
        *metadata.task.lock().unwrap_or_else(PoisonError::into_inner) = Some(task);
        Ok(metadata)
    }
    fn request(&self, recent: &Recent, revision: u64) {
        let mut mail = self.mail.lock().unwrap_or_else(PoisonError::into_inner);
        if self.stopped.load(std::sync::atomic::Ordering::Relaxed) {
            return;
        }
        mail.latest = Some((recent.clone(), revision));
        self.changed.notify_all();
    }
    fn stop(&self) {
        self.stopped
            .store(true, std::sync::atomic::Ordering::Relaxed);
        self.mail
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .latest = None;
        self.changed.notify_one();
        // Cancellation never waits for an uncontrolled metadata call.
        if let Some(task) = self
            .task
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        {
            task.cancel();
        }
    }
}

fn read_recent(
    recent: Recent,
    held: Arc<Work>,
    cancelled: &std::sync::atomic::AtomicBool,
) -> Result<(), String> {
    read_recent_with_metadata(recent, held, cancelled, |work| {
        Metadata::start(work, prepare_place)
    })
}

fn read_recent_with_metadata(
    recent: Recent,
    held: Arc<Work>,
    cancelled: &std::sync::atomic::AtomicBool,
    mut start: impl FnMut(&Arc<Work>) -> Result<Arc<Metadata>, String>,
) -> Result<(), String> {
    let mut metadata: Option<Arc<Metadata>> = None;
    let work = held.clone();
    run_history(recent, held, cancelled, |recent, revision, _| {
        if metadata.is_none() {
            match start(&work) {
                Ok(started) => {
                    let mail = work.mail.lock().unwrap_or_else(PoisonError::into_inner);
                    if mail.closing {
                        started.stop();
                        return;
                    }
                    *work.metadata.lock().unwrap_or_else(PoisonError::into_inner) =
                        Some(started.clone());
                    metadata = Some(started);
                }
                Err(reason) => {
                    let mut update = work.source.cached();
                    update.revision = revision;
                    update.busy = false;
                    update.retry = true;
                    update.status = Some(crate::localization::with_detail(
                        "recent.read.failed",
                        &reason,
                    ));
                    work.complete_with_failure(revision, recent, update, Some(reason));
                    return;
                }
            }
        }
        metadata.as_ref().unwrap().request(recent, revision);
    })
}

fn run_history(
    mut recent: Recent,
    held: Arc<Work>,
    cancelled: &std::sync::atomic::AtomicBool,
    mut lookup: impl FnMut(&mut Recent, u64, &std::sync::atomic::AtomicBool),
) -> Result<(), String> {
    loop {
        let (version, changes, closing) = {
            let mut mail = held.mail.lock().unwrap_or_else(PoisonError::into_inner);
            while !mail.requested && !mail.presentation_requested && !mail.closing {
                mail = held
                    .changed
                    .wait(mail)
                    .unwrap_or_else(PoisonError::into_inner);
            }
            if !mail.requested && mail.closing {
                break;
            }
            if !mail.requested && mail.presentation_requested {
                mail.presentation_requested = false;
                drop(mail);
                // A language change republishes memory only, without rereading history or metadata.
                held.source.publish_cached();
                continue;
            }
            mail.presentation_requested = false;
            mail.requested = false;
            (
                mail.version,
                std::mem::take(&mut mail.changes),
                mail.closing,
            )
        };
        for change in changes {
            recent.queue(change);
        }
        recent.reread();
        if recent.store.is_none() || recent.unreadable.is_some() {
            recent.flush();
        }
        {
            let mail = held.mail.lock().unwrap_or_else(PoisonError::into_inner);
            if mail.changes.is_empty() && recent.pending.is_empty() {
                held.dirty
                    .store(false, std::sync::atomic::Ordering::Relaxed);
            }
        }
        if closing || cancelled.load(std::sync::atomic::Ordering::Relaxed) {
            break;
        }
        // Publish busy history rows immediately so slow remote stats never block history.
        let mut update = held.source.cached();
        update.revision = version;
        update.busy = true;
        update.status = compose_status(
            &[],
            Some(recent.status().map_or_else(
                || crate::localization::text("Checking recent files…").to_owned(),
                |status| {
                    crate::localization::format_with_detail(
                        "recent.checking",
                        &[("status", &status)],
                        "Checking recent files…",
                        &status,
                    )
                },
            )),
        );
        update.retry = recent.can_retry();
        held.complete(version, &mut recent, update);
        lookup(&mut recent, version, cancelled);
    }
    Ok(())
}

fn coalesce(changes: &mut Vec<Change>, change: Change) {
    if matches!(change, Change::Clear) {
        changes.clear();
    } else {
        changes.retain(|previous| previous.path() != change.path());
    }
    changes.push(change);
}

fn prepare_place(
    recent: &Recent,
    revision: u64,
    cancelled: &std::sync::atomic::AtomicBool,
) -> PlaceUpdate {
    prepare_place_with(recent, revision, cancelled, |path| {
        std::fs::metadata(path).map(|metadata| metadata.is_file())
    })
}

fn prepare_place_with(
    recent: &Recent,
    revision: u64,
    cancelled: &std::sync::atomic::AtomicBool,
    mut lookup: impl FnMut(&Path) -> std::io::Result<bool>,
) -> PlaceUpdate {
    let mut items = Vec::new();
    let mut failures = Vec::new();
    for path in &recent.files {
        if cancelled.load(std::sync::atomic::Ordering::Relaxed) {
            break;
        }
        match lookup(path) {
            Ok(true) => {
                if let Some(row) = item(path) {
                    items.push(row);
                }
            }
            Ok(_) => (),
            Err(reason) if reason.kind() == std::io::ErrorKind::NotFound => (),
            Err(reason) => {
                failures.push(format!("{}: {reason}", path.display()));
                if let Some(row) = item(path) {
                    items.push(row);
                }
            }
        }
    }
    *recent
        .lookup_failures
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = failures.clone();
    let status = compose_status(&failures, recent.status());
    PlaceUpdate {
        place: Place {
            label: crate::localization::text(PLACE_LABEL).into(),
            when_empty: recent.unreadable.as_ref().map_or_else(
                || crate::localization::text(PLACE_WHEN_EMPTY).into(),
                |reason| recent_reason(reason.why()),
            ),
            items,
        },
        status,
        retry: recent.can_retry() || !failures.is_empty(),
        busy: false,
        revision,
    }
}

fn compose_status(failures: &[String], history: Option<String>) -> Option<String> {
    use crate::file_question::MAX_PLACE_STATUS_BYTES;
    let full = if failures.is_empty() {
        history.clone()?
    } else {
        if crate::regional::preferences().language == crate::regional::Language::English {
            format!(
                "{} unreadable: {}{}",
                failures.len() + usize::from(history.is_some()),
                failures.join("; "),
                history
                    .as_ref()
                    .map_or(String::new(), |status| format!(". {status}"))
            )
        } else {
            let mut message =
                crate::localization::plural("recent.failures", failures.len() as u64, &[]);
            message.push('\n');
            message.push_str(&failures.join("; "));
            if let Some(history) = &history {
                message.push('\n');
                message.push_str(history);
            }
            message
        }
    };
    if full.len() <= MAX_PLACE_STATUS_BYTES {
        return Some(full);
    }
    let mut status = if failures.is_empty() {
        crate::localization::text("The list of recent files needs attention.").to_owned()
    } else {
        crate::localization::plural("recent.failures", failures.len() as u64, &[])
    };
    let reasons = failures.iter().chain(history.iter());
    let mut omitted = failures.len() + usize::from(history.is_some());
    for reason in reasons {
        let suffix = format!(
            "\n{}",
            crate::localization::plural("recent.omitted", omitted.saturating_sub(1) as u64, &[])
        );
        if status.len() + 1 + reason.len() + suffix.len() <= MAX_PLACE_STATUS_BYTES {
            status.push('\n');
            status.push_str(reason);
            omitted -= 1;
        }
    }
    if omitted != 0 {
        status.push_str(&format!(
            "\n{}",
            crate::localization::plural("recent.omitted", omitted as u64, &[])
        ));
    }
    Some(status)
}

impl Change {
    fn path(&self) -> Option<&str> {
        match self {
            Self::Note(path) | Self::Forget(path) => Some(path),
            Self::Clear => None,
        }
    }
    fn apply(&self, files: &mut Vec<String>) {
        match self {
            Self::Note(path) => {
                files.retain(|file| file != path);
                files.insert(0, path.clone());
                files.truncate(LIMIT);
            }
            Self::Forget(path) => files.retain(|file| file != path),
            Self::Clear => files.clear(),
        }
    }
}

impl Recent {
    /// Loads the app's recent list from state `directory`, falling back to window-lifetime memory
    /// when no home exists. Keeps last readable rows with an explanation when unreadable, retries
    /// transient errors, and sets aside incompatible files on the next explicit write.
    #[must_use]
    pub fn of_app(directory: &str) -> Self {
        let mut recent = Self::unkept();
        recent.store = saved::Document::of_session(Home::State, directory, FILE);
        recent.owner = Some(Owner::new(recent.clone()));
        recent
    }

    fn kept_in(store: saved::Document<Written>) -> Self {
        let mut recent = Self {
            store: Some(store),
            files: Vec::new(),
            unreadable: None,
            unwritable: None,
            existed: false,
            pending: Vec::new(),
            notice: None,
            owner: None,
            reader: std::sync::OnceLock::new(),
            lookup_failures: Mutex::new(Vec::new()),
        };
        recent.reread();
        recent
    }

    #[must_use]
    pub fn at(path: impl Into<PathBuf>) -> Self {
        Self::kept_in(saved::Document::at(path))
    }

    #[must_use]
    pub const fn unkept() -> Self {
        Self {
            store: None,
            files: Vec::new(),
            unreadable: None,
            unwritable: None,
            existed: false,
            pending: Vec::new(),
            notice: None,
            owner: None,
            reader: std::sync::OnceLock::new(),
            lookup_failures: Mutex::new(Vec::new()),
        }
    }

    pub fn reread(&mut self) {
        if let Some(owner) = &self.owner {
            owner.request(None);
            self.poll();
            return;
        }
        if let Some(store) = &self.store {
            self.accept_read(store.load());
        }
    }

    fn accept_read(&mut self, read: Result<Option<Written>, saved::Unreadable>) {
        match read {
            Ok(written) => {
                self.existed = written.is_some();
                self.unreadable = None;
                let mut written = written.unwrap_or_default();
                for change in &self.pending {
                    change.apply(&mut written.files);
                }
                self.files = to_paths(&written);
                self.flush();
            }
            Err(reason) => {
                self.existed = true;
                self.unreadable = Some(reason);
            }
        }
    }

    pub fn unreadable(&self) -> Option<&saved::Unreadable> {
        self.unreadable.as_ref()
    }
    pub fn unwritable(&self) -> Option<&saved::Unwritable> {
        self.unwritable.as_ref()
    }
    pub const fn existed(&self) -> bool {
        self.existed
    }
    pub fn can_retry(&self) -> bool {
        self.unwritable.is_some()
            || self
                .unreadable
                .as_ref()
                .is_some_and(|reason| temporary(reason.why()))
    }
    pub fn status(&self) -> Option<String> {
        let unreadable = self.unreadable.as_ref().map(|reason| {
            let mut message = recent_reason(reason.why());
            if !self.files.is_empty() {
                message.push(' ');
                message.push_str(crate::localization::text("recent.last.read"));
            }
            message
        });
        let unwritable = self.unwritable.as_ref().map(write_failure_message);
        match (unreadable, unwritable) {
            (Some(read), Some(write)) => Some(format!("{read}\n{write}")),
            (read, write) => read.or(write),
        }
    }
    pub fn take_notice(&mut self) -> Option<String> {
        self.notice.take()
    }

    /// A reserved place backed by one coalesced reader shared across Opens.
    pub fn source(&self) -> PlaceSource {
        let owner = self.owner.clone().unwrap_or_else(|| {
            self.reader_cell()
                .get_or_init(|| Owner::new(self.clone()))
                .clone()
        });
        owner.work.refresh_language();
        owner.work.source.clone().keeping(owner)
    }
    fn reader_cell(&self) -> &Arc<std::sync::OnceLock<Arc<Owner>>> {
        self.reader
            .get_or_init(|| Arc::new(std::sync::OnceLock::new()))
    }

    /// Adopt only a current completed observation. This reads memory only.
    pub fn poll(&mut self) {
        if let Some(owner) = &self.owner {
            owner.work.refresh_language();
        }
        let Some(owner) = &self.owner else {
            return;
        };
        let mut mailbox = owner
            .work
            .mail
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some((version, mut ready)) = mailbox.ready.take() {
            if version == mailbox.version {
                self.files = std::mem::take(&mut ready.files);
                self.unreadable = ready.unreadable.take();
                self.unwritable = ready.unwritable.take();
                self.existed = ready.existed;
            }
            // Preserve a prior recovery notice across later refreshes that carry None.
            if let Some(notice) = ready.notice.take() {
                self.notice = Some(notice);
            }
        }
    }

    /// Wake while an explicit history change runs, or its recovery notice
    /// awaits delivery. Initial availability checks wake the chooser itself.
    pub fn wait(&self) -> Option<std::time::Duration> {
        let owner = self.owner.as_ref()?;
        let notice_waiting = self.notice.is_some()
            || owner
                .work
                .mail
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .ready
                .as_ref()
                .is_some_and(|(_, ready)| ready.notice.is_some());
        let changing = owner.work.dirty.load(std::sync::atomic::Ordering::Relaxed)
            && owner.work.source.cached().busy;
        (changing || notice_waiting).then_some(crate::file_question::Asked::POLL)
    }

    /// Every file the list keeps, newest first, whether it is there now or
    /// not.
    #[must_use]
    pub fn files(&self) -> &[PathBuf] {
        &self.files
    }

    #[must_use]
    pub fn present(&self) -> Vec<&Path> {
        self.files
            .iter()
            .map(PathBuf::as_path)
            .filter(|file| file.is_file())
            .collect()
    }

    pub fn note(&mut self, path: &Path) {
        let Some(text) = path.to_str().filter(|_| path.is_absolute()) else {
            return;
        };
        self.change(Change::Note(text.to_owned()));
    }

    pub fn forget(&mut self, path: &Path) {
        let Some(text) = path.to_str() else {
            return;
        };
        self.change(Change::Forget(text.to_owned()));
    }

    pub fn clear(&mut self) {
        self.change(Change::Clear);
    }

    /// The list as the **Open** panel shows it: the files that are there now,
    /// each named by its file name with the folder it is in beneath.
    #[must_use]
    pub fn place(&self) -> Place {
        if let Some(owner) = &self.owner {
            owner.work.refresh_language();
            return owner.work.source.cached().place;
        }
        Place {
            label: crate::localization::text(PLACE_LABEL).to_owned(),
            when_empty: self.unreadable.as_ref().map_or_else(
                || crate::localization::text(PLACE_WHEN_EMPTY).to_owned(),
                |reason| recent_reason(reason.why()),
            ),
            items: self.present().into_iter().filter_map(item).collect(),
        }
    }

    #[must_use]
    pub fn chosen(id: &str) -> PathBuf {
        PathBuf::from(id)
    }

    /// Apply `change` to the list as it stands on the disk and keep what it
    /// became; with nowhere to write, to the list in memory.
    fn change(&mut self, change: Change) {
        self.poll();
        let mut written = Written {
            files: self
                .files
                .iter()
                .filter_map(|file| file.to_str().map(str::to_owned))
                .collect(),
        };
        change.apply(&mut written.files);
        self.files = to_paths(&written);
        if let Some(owner) = &self.owner {
            owner.request(Some(change));
            return;
        }
        self.queue(change);
        self.flush();
    }

    fn queue(&mut self, change: Change) {
        let mut written = Written {
            files: self
                .files
                .iter()
                .filter_map(|file| file.to_str().map(str::to_owned))
                .collect(),
        };
        change.apply(&mut written.files);
        self.files = to_paths(&written);
        coalesce(&mut self.pending, change);
    }

    fn flush(&mut self) {
        if self.pending.is_empty() {
            return;
        }
        let Some(store) = &self.store else {
            self.pending.clear();
            return;
        };
        if self
            .pending
            .iter()
            .any(|change| matches!(change, Change::Clear))
        {
            let mut written = Written::default();
            for change in &self.pending {
                change.apply(&mut written.files);
            }
            match store.replace_and_forget_backups_waiting(&written) {
                Ok(()) => {
                    self.files = to_paths(&written);
                    self.pending.clear();
                    self.unreadable = None;
                    self.unwritable = None;
                    self.existed = true;
                }
                Err(error) => self.write_failed(error),
            }
            return;
        }
        let updated = store.update_waiting(|written: &mut Written| {
            for change in &self.pending {
                change.apply(&mut written.files);
            }
            Ok::<_, Failed>(())
        });
        match updated {
            Ok((written, ())) => {
                self.files = to_paths(&written);
                self.pending.clear();
                self.unreadable = None;
                self.unwritable = None;
                self.existed = true;
            }
            Err(Failed::Unreadable(reason)) if !temporary(reason.why()) => {
                match store.update_recovering_waiting_with_status(|written: &mut Written| {
                    for change in &self.pending {
                        change.apply(&mut written.files);
                    }
                    Ok::<_, Failed>(())
                }) {
                    Ok((written, (), recovered)) => {
                        self.files = to_paths(&written);
                        self.pending.clear();
                        self.unreadable = None;
                        self.unwritable = None;
                        self.existed = true;
                        if let Some(reason) = recovered {
                            self.notice = Some(format!(
                                "{}\n{}",
                                recent_reason(reason.why()),
                                crate::localization::text("recent.recovered")
                            ));
                        }
                    }
                    Err(Failed::Unreadable(actual)) => self.unreadable = Some(actual),
                    Err(Failed::Unwritable(error)) => {
                        self.unreadable = Some(reason);
                        self.write_failed(error);
                    }
                }
            }
            Err(Failed::Unreadable(reason)) => self.unreadable = Some(reason),
            Err(Failed::Unwritable(error)) => self.write_failed(error),
        }
    }
    fn write_failed(&mut self, error: saved::Unwritable) {
        if self.unwritable.as_ref() != Some(&error) {
            self.notice = Some(write_failure_message(&error));
        }
        self.unwritable = Some(error);
    }
}

fn recent_reason(reason: &saved::Why) -> String {
    use crate::localization::{format, format_with_detail, text, with_detail};
    if crate::regional::preferences().language == crate::regional::Language::English {
        return format_with_detail(
            "recent.english.reason",
            &[("reason", &reason.to_string())],
            "recent.read.failed",
            &reason.to_string(),
        );
    }
    match reason {
        saved::Why::Unopenable(detail) | saved::Why::NotThisDocument(detail) => {
            with_detail("recent.read.failed", detail)
        }
        saved::Why::Unmarked => text("recent.invalid").into(),
        saved::Why::NotRegular => text("recent.notregular").into(),
        saved::Why::NoMemory | saved::Why::NeedsMemory(_) => text("recent.memory").into(),
        saved::Why::TooLarge { .. } => text("recent.large").into(),
        saved::Why::NoVersion => text("recent.version").into(),
        saved::Why::Older { stated, oldest } => format(
            "recent.older",
            &[
                ("stated", &crate::regional::integer(*stated)),
                ("oldest", &crate::regional::integer(*oldest)),
            ],
        ),
        saved::Why::Newer { stated, newest } => format(
            "recent.newer",
            &[
                ("stated", &crate::regional::integer(*stated)),
                ("newest", &crate::regional::integer(*newest)),
            ],
        ),
    }
}

fn write_failure_message(error: &saved::Unwritable) -> String {
    crate::localization::format_with_detail(
        "recent.update",
        &[("error", &error.to_string())],
        "recent.update.heading",
        &error.to_string(),
    )
}

enum Failed {
    Unreadable(saved::Unreadable),
    Unwritable(saved::Unwritable),
}

impl From<saved::Unreadable> for Failed {
    fn from(reason: saved::Unreadable) -> Self {
        Self::Unreadable(reason)
    }
}

fn temporary(why: &saved::Why) -> bool {
    matches!(why, saved::Why::Unopenable(_) | saved::Why::NoMemory)
}

impl From<saved::Unwritable> for Failed {
    fn from(reason: saved::Unwritable) -> Self {
        Self::Unwritable(reason)
    }
}

fn to_paths(written: &Written) -> Vec<PathBuf> {
    written.files.iter().map(PathBuf::from).collect()
}

fn item(path: &Path) -> Option<Item> {
    let id = path.to_str()?.to_owned();
    let label = path.file_name()?.to_string_lossy().into_owned();
    let detail = path
        .parent()
        .map(|folder| folder.display().to_string())
        .unwrap_or_default();
    Some(Item { id, label, detail })
}

#[cfg(any(test, feature = "test-support"))]
pub(crate) mod tests {
    #![allow(dead_code, unused_imports)]
    use super::{Recent, LIMIT, PLACE_LABEL};
    use crate::test_support::Directory;
    use std::path::{Path, PathBuf};

    #[test]
    fn process_exit_does_not_wait_for_derived_recent_metadata_without_pending_changes() {
        const CHILD: &str = "SEEDDESK_TEST_RECENT_METADATA_EXIT";
        if std::env::var_os(CHILD).is_some() {
            let (release, held) = std::sync::mpsc::channel();
            let (finished, done) = std::sync::mpsc::channel();
            let owner = super::Owner::new_with(Recent::unkept(), move |_, _| {
                crate::saved::ReadTask::start(move || {
                    held.recv().map_err(|error| error.to_string())?;
                    finished.send(()).map_err(|error| error.to_string())?;
                    Ok(())
                })
            });
            let source = owner.work.source.clone().keeping(owner.clone());
            assert!(!owner.work.dirty.load(std::sync::atomic::Ordering::Relaxed));
            // The held metadata operation cannot finish until exit has
            // returned. This proves exit waits only for semantic changes.
            super::finish_readers();
            assert!(owner.task.lock().unwrap().is_none());
            release.send(()).unwrap();
            done.recv().unwrap();
            assert!(source.cached().busy);
            return;
        }
        let name = std::thread::current().name().unwrap().to_owned();
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &name, "--test-threads=1"])
            .env(CHILD, "1")
            .spawn()
            .unwrap();
        let child = crate::child::ReapChild(&mut child);
        assert!(child.0.wait().unwrap().success());
    }

    #[test]
    fn process_exit_drains_recent_changes_while_a_question_still_holds_its_source() {
        process_exit_drains_recent_changes_while_a_question_still_holds_its_source_case(|| {
            crate::document::recovery::finish_drains();
            std::process::exit(0)
        });
    }

    pub fn process_exit_drains_recent_changes_while_a_question_still_holds_its_source_case(
        finish: fn() -> !,
    ) {
        const CHILD: &str = "SEEDDESK_TEST_RECENT_EXIT_OWNER";
        if let Some(directory) = std::env::var_os(CHILD) {
            let path = PathBuf::from(directory).join("recent.json");
            let mut recent = Recent::at(&path);
            recent.note(Path::new("/previous"));
            let owner = super::Owner::new_with(recent, |recent, work| {
                crate::saved::ReadTask::start_cancellable(move |cancelled| {
                    let mut mail = work.mail.lock().unwrap();
                    while !mail.closing {
                        mail = work.changed.wait(mail).unwrap();
                    }
                    drop(mail);
                    super::read_recent(recent, work, cancelled)
                })
            });
            let question_source = owner.work.source.clone().keeping(owner.clone());
            owner.request(Some(super::Change::Clear));
            drop(owner);
            assert!(question_source.cached().busy);
            // A service thread can outlive window closure; its source lease
            // deliberately stays alive through this non-returning exit path.
            finish();
        }
        let directory = Directory::new("recent-exit-owner");
        let name = std::thread::current().name().unwrap().to_owned();
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &name, "--test-threads=1"])
            .env(CHILD, &directory.path)
            .spawn()
            .unwrap();
        let child = crate::child::ReapChild(&mut child);
        assert!(child.0.wait().unwrap().success());
        assert!(Recent::at(directory.join("recent.json")).files().is_empty());
    }

    #[test]
    fn oversized_recent_status_keeps_whole_reasons_and_counts_omitted_ones() {
        let first = format!("first: {}.", "a".repeat(8_000));
        let second = format!("second: {}.", "b".repeat(8_500));
        let third = "third: drive is offline.".to_owned();
        let history = "The cached history is being shown.".to_owned();
        let status = super::compose_status(
            &[first.clone(), second.clone(), third.clone()],
            Some(history.clone()),
        )
        .unwrap();
        assert!(status.len() <= crate::file_question::MAX_PLACE_STATUS_BYTES);
        assert!(status.starts_with("3 recent locations could not be read."));
        assert!(status.contains(&first));
        assert!(!status.contains("second:"));
        assert!(status.contains(&third));
        assert!(status.contains(&history));
        assert!(status.ends_with("and 1 more."));
        assert_eq!(super::compose_status(&[], None), None);
        assert_eq!(
            super::compose_status(&[], Some(history.clone())),
            Some(history)
        );
        let huge = "A complete reason. ".repeat(2_000);
        let status = super::compose_status(&[huge], None).unwrap();
        assert_eq!(status, "1 recent location could not be read.\nand 1 more.");
    }

    struct HeldReader {
        recent: Recent,
        owner: std::sync::Arc<super::Owner>,
        release: Option<std::sync::mpsc::Sender<()>>,
    }
    impl HeldReader {
        fn new() -> Self {
            let (release, held) = std::sync::mpsc::channel();
            let owner = super::Owner::new_with(Recent::unkept(), move |_, _| {
                crate::saved::ReadTask::start(move || {
                    held.recv().map_err(|error| error.to_string())?;
                    Ok(())
                })
            });
            let mut recent = Recent::unkept();
            recent.owner = Some(owner.clone());
            Self {
                recent,
                owner,
                release: Some(release),
            }
        }
    }
    impl Drop for HeldReader {
        fn drop(&mut self) {
            let _ = self.release.take().unwrap().send(());
            if let Some(task) = self.owner.task.lock().unwrap().take() {
                let _ = task.finish();
            }
        }
    }

    #[test]
    fn withheld_recent_reader_keeps_one_owner_across_repeated_open_and_cancel() {
        withheld_recent_reader_keeps_one_owner_across_repeated_open_and_cancel_case(|_| {
            Box::new(())
        });
    }

    pub fn withheld_recent_reader_keeps_one_owner_across_repeated_open_and_cancel_case(
        choose: impl FnOnce(crate::file_question::Place) -> Box<dyn std::any::Any>,
    ) {
        let mut held = HeldReader::new();
        let source = held.recent.source();
        let _chooser = choose(source.cached().place);
        assert!(source.cached().busy);
        for index in 0..100 {
            let reopened = held.recent.clone().source();
            reopened.refresh();
            held.recent.note(Path::new(&format!("/file-{index}")));
            drop(reopened);
        }
        let mail = held.owner.work.mail.lock().unwrap();
        assert!(mail.requested);
        assert_eq!(mail.version, 201);
        assert_eq!(mail.changes.len(), 100);
        assert!(
            held.owner.task.lock().unwrap().is_some(),
            "the original reader owns every coalesced request"
        );
        drop(mail);
        assert!(source.cached().busy);
        assert_eq!(held.recent.wait(), Some(crate::file_question::Asked::POLL));
    }

    #[test]
    fn metadata_start_refusal_reports_trouble_without_stopping_history_writes() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let directory = Directory::new("recent-metadata-start-refusal");
        let path = directory.join("recent.json");
        let initial = Recent {
            store: Some(crate::saved::Document::at(&path)),
            ..Recent::unkept()
        };
        let mut captured = None;
        let owner = super::Owner::new_with(initial, |recent, work| {
            captured = Some((recent, work));
            Ok(crate::saved::ReadTask::ready(Ok(())))
        });
        owner.request(Some(super::Change::Note("/saved.scene".into())));
        let (recent, work) = captured.unwrap();
        let stopped = AtomicBool::new(false);
        super::read_recent_with_metadata(recent, work.clone(), &stopped, |_| {
            // End this finite diagnostic after its failure receipt is published.
            stopped.store(true, Ordering::Relaxed);
            work.mail.lock().unwrap().requested = true;
            Err("The machine could not start the file checker.".into())
        })
        .unwrap();
        assert_eq!(Recent::at(&path).files(), [PathBuf::from("/saved.scene")]);
        let update = work.source.cached();
        assert!(!update.busy && update.retry);
        assert!(update
            .status
            .unwrap()
            .contains("could not start the file checker"));
        assert!(!work.dirty.load(Ordering::Relaxed));
    }

    #[test]
    fn availability_hides_confirmed_absent_files_but_keeps_unreadable_rows() {
        use std::sync::atomic::AtomicBool;
        let mut recent = Recent::unkept();
        recent.files = vec![
            "/gone.scene".into(),
            "/offline.scene".into(),
            "/present.scene".into(),
        ];
        let expected = recent.files.clone();
        let update = super::prepare_place_with(&recent, 7, &AtomicBool::new(false), |path| {
            match path.to_str().unwrap() {
                "/gone.scene" => Err(std::io::Error::from(std::io::ErrorKind::NotFound)),
                "/offline.scene" => Err(std::io::Error::other("drive is offline")),
                _ => Ok(true),
            }
        });
        assert_eq!(recent.files(), expected);
        assert_eq!(
            update
                .place
                .items
                .iter()
                .map(|item| item.id.as_str())
                .collect::<Vec<_>>(),
            ["/offline.scene", "/present.scene"]
        );
        assert_eq!(
            update.status.as_deref(),
            Some("1 unreadable: /offline.scene: drive is offline")
        );
        assert!(update.retry && !update.busy);
        assert_eq!(update.revision, 7);
    }

    #[test]
    fn a_stalled_metadata_lookup_never_delays_a_history_write_or_its_exit_drain() {
        use std::sync::{atomic::Ordering, mpsc, Arc};
        let directory = Directory::new("recent-separate-history-drain");
        let path = directory.join("recent.json");
        let initial = Recent {
            store: Some(crate::saved::Document::at(&path)),
            ..Recent::unkept()
        };
        let (started, running) = mpsc::channel();
        let (release, released) = mpsc::channel();
        let owner = super::Owner::new_with(initial, |recent, work| {
            crate::saved::ReadTask::start_cancellable_named("reading recent history", move |stop| {
                let mut held_lookup = Some((started, released));
                super::read_recent_with_metadata(recent, work, stop, |work| {
                    let (started, released) = held_lookup.take().expect("one metadata worker");
                    super::Metadata::start(work, move |recent, revision, stopped| {
                        started.send(revision).unwrap();
                        released.recv().unwrap();
                        super::prepare_place_with(recent, revision, stopped, |_| Ok(true))
                    })
                })
            })
        });
        assert_eq!(running.recv().unwrap(), 1);
        let metadata = owner
            .work
            .metadata
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .clone();
        // Retain this test-only completion receipt; production close never waits
        // for metadata and takes no such receipt into the drain.
        let lookup = metadata.task.lock().unwrap().take().unwrap();
        owner.request(Some(super::Change::Note("/saved.scene".into())));
        let history = owner.close_and_drain().unwrap();
        history.finish().unwrap();
        assert!(metadata.stopped.load(Ordering::Relaxed));
        assert!(!owner.work.dirty.load(Ordering::Relaxed));
        assert_eq!(Recent::at(&path).files(), [PathBuf::from("/saved.scene")]);
        assert!(
            matches!(running.try_recv(), Err(mpsc::TryRecvError::Empty)),
            "no second metadata task started, and the original is still withheld"
        );
        release.send(()).unwrap();
        lookup.finish().unwrap();
        assert!(
            Arc::strong_count(&metadata) <= 2,
            "the metadata task released its state"
        );
    }

    #[test]
    fn later_metadata_lookups_coalesce_behind_the_one_running_slot() {
        use std::sync::mpsc;
        let (started, running) = mpsc::channel();
        let (release, released) = mpsc::channel();
        let owner = super::Owner::new_with(Recent::unkept(), |recent, work| {
            crate::saved::ReadTask::start_cancellable_named("reading recent history", move |stop| {
                let mut held_lookup = Some((started, released));
                super::read_recent_with_metadata(recent, work, stop, |work| {
                    let (started, released) = held_lookup.take().expect("one metadata worker");
                    super::Metadata::start(work, move |recent, revision, stopped| {
                        started.send(revision).unwrap();
                        released.recv().unwrap();
                        super::prepare_place_with(recent, revision, stopped, |_| Ok(true))
                    })
                })
            })
        });
        assert_eq!(running.recv().unwrap(), 1);
        for _ in 0..100 {
            owner.request(None);
        }
        let metadata = owner
            .work
            .metadata
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .clone();
        {
            let mut mail = metadata.mail.lock().unwrap();
            while !mail
                .latest
                .as_ref()
                .is_some_and(|(_, revision)| *revision == 101)
            {
                mail = metadata.changed.wait(mail).unwrap();
            }
        }
        assert!(
            matches!(running.try_recv(), Err(mpsc::TryRecvError::Empty)),
            "the occupied slot admits no replacement task"
        );
        release.send(()).unwrap();
        assert_eq!(
            running.recv().unwrap(),
            101,
            "only the latest pending lookup runs"
        );
        let lookup = metadata.task.lock().unwrap().take().unwrap();
        owner.close_and_drain().unwrap().finish().unwrap();
        release.send(()).unwrap();
        lookup.finish().unwrap();
        assert!(running.try_recv().is_err());
    }

    #[test]
    fn recent_notices_are_separate_from_document_recovery_failures() {
        let mut recent = Recent::unkept();
        recent.notice = Some("The list of recent files was recovered.".into());
        let mut flow: crate::document::Flow = crate::document::Flow::keeping(
            crate::document::Kind::new(
                "Example",
                "scene",
                crate::files::Filter::named("Scenes", ["scene"]),
                "unused",
            ),
            recent,
            crate::document::Autosave::in_directory(None),
        );
        flow.recovery_trouble(
            crate::document::RecoveryFailure::Load,
            "The recovery copy could not be read.".into(),
        );
        assert_eq!(
            flow.take_notice().as_deref(),
            Some("The recovery copy could not be read.")
        );
        assert!(flow.take_notice().is_none());
        assert_eq!(
            flow.take_recent_notice().as_deref(),
            Some("The list of recent files was recovered.")
        );
        assert!(flow.take_recent_notice().is_none());
    }

    #[test]
    fn open_adopts_completed_recent_history_before_choosing_its_start_folder() {
        let held = HeldReader::new();
        let newest = PathBuf::from("/newest/saved.scene");
        let mut completed = Recent::unkept();
        completed.files = vec![newest.clone()];
        let mut update = held.owner.work.source.cached();
        update.busy = false;
        assert!(held.owner.work.complete(1, &mut completed, update));
        let mut flow: crate::document::Flow = crate::document::Flow::keeping(
            crate::document::Kind::new(
                "Example",
                "scene",
                crate::files::Filter::named("Scenes", ["scene"]),
                "unused",
            )
            .starting_in(PathBuf::from("/fallback")),
            held.recent.clone(),
            crate::document::Autosave::in_directory(None),
        );
        let folder = std::rc::Rc::new(std::cell::RefCell::new(None));
        let seen = folder.clone();
        let _explorer = crate::file_question::stand_in::answering(move |question| {
            *seen.borrow_mut() = Some(question.folder().map(Path::to_path_buf));
            None
        });
        flow.open();
        assert_eq!(*folder.borrow(), Some(Some(PathBuf::from("/newest"))));
        assert_eq!(flow.recent().files(), [newest]);
    }

    #[test]
    fn only_current_recent_completion_updates_rows_and_the_reset_notice() {
        let mut held = HeldReader::new();
        let mut old = Recent::unkept();
        old.files = vec![PathBuf::from("/old")];
        old.notice = Some("an old reset".into());
        held.recent.reread();
        let mut update = held.owner.work.source.cached();
        update.revision = 1;
        update.busy = false;
        assert!(!held.owner.work.complete(1, &mut old, update));
        held.recent.poll();
        assert!(held.recent.files().is_empty());
        assert!(held.recent.take_notice().is_none());
        let mut fresh = Recent::unkept();
        fresh.files = vec![PathBuf::from("/fresh")];
        fresh.notice = Some("the current reset".into());
        let mut update = held.owner.work.source.cached();
        update.busy = false;
        update.place.items = vec![super::item(Path::new("/fresh")).unwrap()];
        assert!(held.owner.work.complete(2, &mut fresh, update));
        assert_eq!(held.recent.wait(), Some(crate::file_question::Asked::POLL));
        let final_update = held.owner.work.source.cached();
        assert!(held.owner.work.complete(2, &mut fresh, final_update));
        assert_eq!(
            held.recent.wait(),
            Some(crate::file_question::Asked::POLL),
            "a metadata completion cannot overwrite the unread recovery notice"
        );
        held.recent.poll();
        assert_eq!(held.recent.files(), [PathBuf::from("/fresh")]);
        assert_eq!(
            held.recent.take_notice().as_deref(),
            Some("the current reset")
        );
        assert!(held.recent.take_notice().is_none());
        assert_eq!(
            held.recent.wait(),
            None,
            "an idle Recent reader adds no wakeup"
        );
        assert!(fresh.notice.is_none());
        held.owner.work.mail.lock().unwrap().closing = true;
        let update = held.owner.work.source.cached();
        assert!(!held.owner.work.complete(2, &mut fresh, update));
    }

    #[test]
    fn saved_file_noted_during_initial_recent_read_survives_its_completion() {
        use std::sync::atomic::AtomicBool;

        let directory = Directory::new("recent-save-during-initial-read");
        let history = directory.join("recent.json");
        let earlier = file(&directory, "earlier.scene");
        let saved = file(&directory, "saved.scene");
        let other = file(&directory, "other.scene");
        Recent::at(&history).note(&earlier);
        // As in of_app, the window has not received its initial disk history.
        let initial = Recent {
            store: Some(crate::saved::Document::at(&history)),
            ..Recent::unkept()
        };
        let mut submitted = None;
        let owner = super::Owner::new_with(initial.clone(), |recent, work| {
            // Capture the real reader's inputs; the test drives its finite
            // lookup receipts itself instead of relying on thread scheduling.
            submitted = Some((recent, work));
            Ok(crate::saved::ReadTask::ready(Ok(())))
        });
        let mut window = initial;
        window.owner = Some(owner);
        let (reader, work) = submitted.unwrap();
        let cancelled = AtomicBool::new(false);
        // The history owner has not begun its initial read. Both windows save
        // now; the real history lane must apply the queued intent to the latest
        // disk list, then publish that result separately from metadata.
        assert!(work.mail.lock().unwrap().ready.is_none());
        window.note(&saved);
        Recent::at(&history).note(&other);
        assert_eq!(window.files(), std::slice::from_ref(&saved));
        let mut observations = 0;
        super::run_history(reader, work.clone(), &cancelled, |read, version, stop| {
            observations += 1;
            assert_eq!(version, 2);
            assert_eq!(
                read.files(),
                [saved.clone(), other.clone(), earlier.clone()]
            );
            window.poll();
            assert_eq!(
                window.files(),
                read.files(),
                "current history publication merges the save without waiting for metadata"
            );
            let update = super::prepare_place(read, version, stop);
            assert!(work.complete(version, read, update));
            work.mail.lock().unwrap().closing = true;
        })
        .unwrap();
        assert_eq!(observations, 1);
        window.poll();
        assert_eq!(
            window.files(),
            [saved.clone(), other.clone(), earlier.clone()]
        );
        assert_eq!(
            Recent::at(&history).files(),
            [saved.clone(), other, earlier]
        );
        let published = work.source.cached();
        assert!(!published.busy);
        assert_eq!(published.place.items.len(), 3);
        assert_eq!(Recent::chosen(&published.place.items[0].id), saved);
    }

    #[test]
    fn a_later_refresh_retires_rows_without_losing_a_confirmed_history_recovery_notice() {
        let mut held = HeldReader::new();
        let mut recovered = Recent::unkept();
        recovered.files = vec![PathBuf::from("/earlier")];
        recovered.notice = Some("A confirmed history reset".into());
        let update = held.owner.work.source.cached();
        assert!(held.owner.work.complete(1, &mut recovered, update));
        held.owner.request(None);
        held.recent.poll();
        assert!(held.recent.files().is_empty(), "retired rows stay retired");
        assert_eq!(held.recent.wait(), Some(crate::file_question::Asked::POLL));
        assert_eq!(
            held.recent.take_notice().as_deref(),
            Some("A confirmed history reset")
        );
        assert!(held.recent.take_notice().is_none());
        assert_eq!(held.recent.wait(), None);
    }

    #[test]
    fn recent_reader_start_refusal_is_unreadable_and_retryable() {
        let owner = super::Owner::new_with(Recent::unkept(), |_, _| {
            Err("The recent reader could not start.".into())
        });
        let update = owner.work.source.cached();
        assert!(!update.busy);
        assert!(update.retry);
        assert!(update
            .status
            .as_deref()
            .unwrap()
            .contains("could not start"));
        assert!(owner.task.lock().unwrap().is_none());
    }

    fn file(directory: &Directory, name: &str) -> PathBuf {
        directory.write(name, b"");
        directory.join(name)
    }

    #[test]
    fn absence_empty_and_incompatible_history_have_distinct_read_states() {
        let directory = Directory::new("recent-state");
        let missing = Recent::at(directory.join("missing.json"));
        assert!(!missing.existed());
        assert!(missing.unreadable().is_none());
        directory.write("empty.json", br#"{"schema":1,"files":[]}"#);
        let empty = Recent::at(directory.join("empty.json"));
        assert!(empty.existed());
        assert!(empty.unreadable().is_none());
        for (name, bytes, newer) in [
            ("broken.json", b"broken".as_slice(), false),
            ("newer.json", br#"{"schema":2,"files":[]}"#.as_slice(), true),
        ] {
            directory.write(name, bytes);
            let recent = Recent::at(directory.join(name));
            assert!(recent.existed());
            assert!(recent.unreadable().is_some());
            assert!(!recent.can_retry());
            assert_ne!(recent.place().when_empty, super::PLACE_WHEN_EMPTY);
            let reason = recent.unreadable().unwrap().why();
            if newer {
                assert!(matches!(
                    reason,
                    crate::saved::Why::Newer {
                        stated: 2,
                        newest: 1
                    }
                ));
            } else {
                assert!(matches!(reason, crate::saved::Why::NotThisDocument(_)));
            }
            let status = recent.status().unwrap();
            assert_eq!(status, format!("The list of recent files {reason}."));
            assert!(
                status.contains(&reason.to_string()),
                "actual reason: {status}"
            );
            assert_eq!(std::fs::read(directory.join(name)).unwrap(), bytes);
        }
    }

    #[test]
    fn a_failed_reread_keeps_the_rows_that_were_last_read() {
        let directory = Directory::new("recent-cache");
        let path = file(&directory, "picture.png");
        let mut recent = Recent::at(directory.join("recent.json"));
        recent.note(&path);
        directory.write("recent.json", b"broken");
        recent.reread();
        assert_eq!(recent.files(), [path]);
        assert_eq!(
            recent.status().unwrap(),
            format!(
                "The list of recent files {}. These are the files it named when it was last read.",
                recent.unreadable().unwrap().why()
            )
        );
        assert_eq!(recent.place().items.len(), 1);
    }

    #[test]
    fn a_known_history_failure_is_published_before_availability_lookup() {
        use std::sync::mpsc;
        let directory = Directory::new("recent-failure-before-lookup");
        let path = file(&directory, "picture.png");
        let mut recent = Recent::at(directory.join("recent.json"));
        recent.note(&path);
        directory.write("recent.json", b"broken");
        recent.reread();
        let expected = recent.status().unwrap();
        let (started, running) = mpsc::channel();
        let (release, released) = mpsc::channel();
        let owner = super::Owner::new_with(recent, |recent, work| {
            crate::saved::ReadTask::start_cancellable_named("reading recent history", move |stop| {
                let mut held_lookup = Some((started, released));
                super::read_recent_with_metadata(recent, work, stop, |work| {
                    let (started, released) = held_lookup.take().expect("one metadata worker");
                    super::Metadata::start(work, move |recent, revision, stopped| {
                        started.send(revision).unwrap();
                        released.recv().unwrap();
                        super::prepare_place_with(recent, revision, stopped, |_| Ok(true))
                    })
                })
            })
        });
        assert_eq!(running.recv().unwrap(), 1);
        let update = owner.work.source.cached();
        assert!(update.busy);
        assert!(update
            .status
            .as_deref()
            .unwrap()
            .starts_with("Checking recent files…"));
        assert!(update.status.as_deref().unwrap().contains(&expected));
        assert_eq!(
            update.place.items.len(),
            1,
            "cached rows remain while availability has no answer"
        );
        assert!(owner
            .work
            .mail
            .lock()
            .unwrap()
            .ready
            .as_ref()
            .unwrap()
            .1
            .unreadable()
            .is_some());
        // Take only the test completion receipt. Production close drains
        // history without waiting for this still-withheld metadata task.
        let metadata = owner
            .work
            .metadata
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .clone();
        let lookup = metadata.task.lock().unwrap().take().unwrap();
        assert!(owner.close_and_drain().unwrap().finish().is_ok());
        release.send(()).unwrap();
        assert!(lookup.finish().is_ok());
    }

    #[test]
    fn temporary_failure_keeps_pending_notes_and_replays_them_into_another_windows_list() {
        let directory = Directory::new("recent-temporary");
        let old = file(&directory, "old");
        let pending = file(&directory, "pending");
        let other = file(&directory, "other");
        let path = directory.join("state/recent.json");
        let mut recent = Recent::at(&path);
        recent.note(&old);
        std::fs::rename(directory.join("state"), directory.join("kept")).unwrap();
        directory.write("state", b"not a directory");
        recent.reread();
        assert!(recent.can_retry());
        recent.note(&pending);
        assert_eq!(recent.files(), [pending.clone(), old.clone()]);
        assert!(!directory.join("state.unreadable").exists());
        assert_eq!(
            std::fs::read(directory.join("state")).unwrap(),
            b"not a directory"
        );
        std::fs::remove_file(directory.join("state")).unwrap();
        std::fs::rename(directory.join("kept"), directory.join("state")).unwrap();
        Recent::at(&path).note(&other);
        recent.reread();
        assert!(!recent.can_retry());
        assert!(recent.unreadable().is_none());
        assert_eq!(
            recent.files(),
            [pending.clone(), other.clone(), old.clone()]
        );
        assert_eq!(Recent::at(path).files(), [pending, other, old]);
        assert!(recent.pending.is_empty());
    }

    #[test]
    fn queued_changes_keep_only_the_last_action_per_path_and_clear_is_a_barrier() {
        use super::Change;
        let mut recent = Recent::unkept();
        recent.queue(Change::Note("/first".into()));
        recent.queue(Change::Forget("/first".into()));
        assert_eq!(recent.pending.len(), 1);
        recent.queue(Change::Note("/second".into()));
        recent.queue(Change::Clear);
        recent.queue(Change::Note("/new".into()));
        assert_eq!(recent.pending.len(), 2);
        let mut files = vec!["/another window".into()];
        for change in &recent.pending {
            change.apply(&mut files);
        }
        assert_eq!(files, ["/new"]);
    }

    #[test]
    fn a_refused_history_write_keeps_the_note_and_reports_its_reason_until_retry() {
        let directory = Directory::new("recent-write-refusal");
        let path = directory.join("recent.json");
        let old = file(&directory, "old");
        let pending = file(&directory, "pending");
        let other = file(&directory, "other");
        let mut recent = Recent::at(&path);
        recent.note(&old);
        let original = std::fs::read(&path).unwrap();
        let lock = directory.join("recent.json.write-lock");
        std::fs::remove_file(&lock).unwrap();
        std::fs::create_dir(&lock).unwrap();
        recent.note(&pending);
        assert_eq!(recent.files(), [pending.clone(), old.clone()]);
        assert!(recent.unreadable().is_none());
        assert!(recent.unwritable().is_some());
        assert!(recent.can_retry());
        let reason = recent.status().unwrap();
        assert!(reason.contains("could not be updated"));
        assert_eq!(recent.take_notice(), Some(reason));
        assert!(recent.take_notice().is_none());
        assert_eq!(std::fs::read(&path).unwrap(), original);
        assert!(!directory.join("recent.json.unreadable").exists());
        std::fs::remove_dir(&lock).unwrap();
        Recent::at(&path).note(&other);
        recent.reread();
        assert!(recent.unwritable().is_none());
        assert!(!recent.can_retry());
        assert_eq!(
            recent.files(),
            [pending.clone(), other.clone(), old.clone()]
        );
        assert_eq!(Recent::at(path).files(), [pending, other, old]);
        assert!(recent.pending.is_empty());
    }

    #[test]
    fn a_file_noted_again_moves_to_the_front_rather_than_standing_twice() {
        let directory = Directory::new("recent");
        let mut recent = Recent::at(directory.join("state/recent-files.json"));
        let first = file(&directory, "first.txt");
        let second = file(&directory, "second.txt");
        recent.note(&first);
        recent.note(&second);
        recent.note(&first);
        assert_eq!(recent.files(), [first, second]);
    }

    #[test]
    fn the_list_keeps_only_its_newest_files() {
        let directory = Directory::new("recent");
        let mut recent = Recent::at(directory.join("recent-files.json"));
        let files: Vec<PathBuf> = (0..LIMIT + 3)
            .map(|index| file(&directory, &format!("{index}.txt")))
            .collect();
        for path in &files {
            recent.note(path);
        }
        assert_eq!(recent.files().len(), LIMIT);
        assert_eq!(recent.files()[0], files[LIMIT + 2]);
        assert!(!recent.files().contains(&files[0]));
    }

    #[test]
    fn two_windows_keep_each_others_files() {
        let directory = Directory::new("recent");
        let store = directory.join("recent-files.json");
        let mut one = Recent::at(&store);
        let mut other = Recent::at(&store);
        let first = file(&directory, "one.txt");
        let second = file(&directory, "other.txt");
        one.note(&first);
        other.note(&second);
        assert_eq!(other.files(), [second.clone(), first.clone()]);
        one.reread();
        assert_eq!(one.files(), [second, first]);
    }

    #[test]
    fn a_file_that_has_gone_is_kept_but_not_offered() {
        let directory = Directory::new("recent");
        let mut recent = Recent::at(directory.join("recent-files.json"));
        let kept = file(&directory, "kept.txt");
        let gone = file(&directory, "gone.txt");
        recent.note(&kept);
        recent.note(&gone);
        std::fs::remove_file(&gone).unwrap();
        assert_eq!(recent.files().len(), 2, "a disk unplugged now may be back");
        let place = recent.place();
        assert_eq!(place.label, PLACE_LABEL);
        assert_eq!(place.items.len(), 1);
        assert_eq!(place.items[0].label, "kept.txt");
        assert_eq!(Recent::chosen(&place.items[0].id), kept);
        recent.forget(&gone);
        assert_eq!(recent.files(), [kept]);
    }

    #[test]
    fn a_relative_name_is_never_noted() {
        let directory = Directory::new("recent");
        let mut recent = Recent::at(directory.join("recent-files.json"));
        recent.note(Path::new("relative.txt"));
        assert!(recent.files().is_empty());
    }

    #[test]
    fn an_unreadable_list_is_set_aside_rather_than_written_over() {
        let directory = Directory::new("recent");
        directory.write("recent-files.json", b"not a list");
        let mut recent = Recent::at(directory.join("recent-files.json"));
        assert!(recent.files().is_empty());
        let path = file(&directory, "new.txt");
        recent.note(&path);
        assert_eq!(recent.files(), [path]);
        assert!(recent.take_notice().unwrap().contains("old one was kept"));
        assert!(recent.take_notice().is_none());
        assert_eq!(
            std::fs::read(directory.join("recent-files.json.unreadable")).unwrap(),
            b"not a list"
        );
    }

    #[test]
    fn clear_forgets_unreadable_history_and_only_its_own_backups() {
        let directory = Directory::new("recent-clear-private-backups");
        directory.write("recent-files.json", b"private corrupt names");
        directory.write("recent-files.json.unreadable", b"older names");
        directory.write("recent-files.json.unreadable-2", b"more names");
        directory.write("recent-files.json.unreadable-other", b"not a backup");
        directory.write("another.json.unreadable", b"another document");
        let mut recent = Recent::at(directory.join("recent-files.json"));
        recent.clear();
        assert!(recent.files().is_empty());
        assert!(!recent.can_retry());
        assert!(!directory.join("recent-files.json.unreadable").exists());
        assert!(!directory.join("recent-files.json.unreadable-2").exists());
        assert_eq!(
            std::fs::read(directory.join("recent-files.json.unreadable-other")).unwrap(),
            b"not a backup"
        );
        assert_eq!(
            std::fs::read(directory.join("another.json.unreadable")).unwrap(),
            b"another document"
        );
        assert!(Recent::at(directory.join("recent-files.json"))
            .files()
            .is_empty());
    }

    #[test]
    fn clear_reports_a_backup_removal_failure_and_retries_it() {
        let directory = Directory::new("recent-clear-backup-failure");
        let path = directory.join("recent-files.json");
        let blocked = directory.join("recent-files.json.unreadable");
        std::fs::create_dir(&blocked).unwrap();
        let mut recent = Recent::at(&path);
        recent.clear();
        assert!(recent.can_retry());
        assert!(recent.unwritable().is_some());
        std::fs::remove_dir(&blocked).unwrap();
        recent.reread();
        assert!(!recent.can_retry());
        assert!(Recent::at(path).files().is_empty());
    }

    #[test]
    fn recent_history_and_existing_history_become_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let directory = Directory::new("recent-private");
        let path = directory.join("state/recent-files.json");
        let opened = file(&directory, "private-document");
        let mut recent = Recent::at(&path);
        recent.note(&opened);
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        recent.note(&opened);
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[test]
    fn a_list_with_nowhere_to_live_still_moves_in_the_window() {
        let directory = Directory::new("recent");
        let mut recent = Recent::unkept();
        let path = file(&directory, "only.txt");
        recent.note(&path);
        assert_eq!(recent.files(), [path]);
        recent.clear();
        assert!(recent.files().is_empty());
    }
    #[test]
    fn cached_recent_language_refresh_preserves_rows_raw_failure_and_revision_without_lookup() {
        use crate::regional::{self, Language, Preferences};
        use std::sync::atomic::AtomicBool;
        let english = Preferences {
            language: Language::English,
            ..Default::default()
        };
        let german = Preferences {
            language: Language::German,
            ..Default::default()
        };
        let mut recent = Recent::unkept();
        recent
            .files
            .push(PathBuf::from("/external/Save {name} Grüße.scene"));
        let raw = "external {name} Grüße reason";
        let owner = regional::with_preferences(&english, || {
            super::Owner::new_with(recent.clone(), |_, _| {
                Ok(crate::saved::ReadTask::ready(Ok(())))
            })
        });
        let mut lookups = 0;
        let update = regional::with_preferences(&english, || {
            super::prepare_place_with(&recent, 1, &AtomicBool::new(false), |_| {
                lookups += 1;
                Err(std::io::Error::other(raw))
            })
        });
        assert!(regional::with_preferences(&english, || owner
            .work
            .complete(1, &mut recent, update)));
        let before = owner.work.source.cached();
        regional::with_preferences(&german, || owner.work.refresh_language());
        let after = owner.work.source.cached();
        assert_eq!(after.place.items, before.place.items);
        assert_eq!(after.revision, before.revision);
        assert_eq!(after.place.label, "Zuletzt verwendete Dateien");
        assert!(after.status.as_ref().unwrap().contains(raw));
        assert!(after.status.as_ref().unwrap().contains("Speicherort"));
        assert_eq!(lookups, 1);
        assert!(owner.work.mail.lock().unwrap().presentation_requested);
        let detail = "external Grüße {name}".repeat(1000);
        let failure = regional::with_preferences(&english, || {
            super::Owner::new_with(Recent::unkept(), |_, _| Err(detail.clone()))
        });
        regional::with_preferences(&german, || failure.work.refresh_language());
        assert!(failure
            .work
            .source
            .cached()
            .status
            .as_ref()
            .unwrap()
            .ends_with(&detail));
    }
    #[test]
    fn completion_interleaved_with_locale_refresh_keeps_the_new_rows_and_german_projection() {
        use crate::regional::{self, Language, Preferences};
        use std::sync::atomic::AtomicBool;
        let english = Preferences {
            language: Language::English,
            ..Default::default()
        };
        let german = Preferences {
            language: Language::German,
            ..Default::default()
        };
        let mut initial = Recent::unkept();
        initial.files.push(PathBuf::from("/old"));
        let owner = regional::with_preferences(&english, || {
            super::Owner::new_with(initial, |_, _| Ok(crate::saved::ReadTask::ready(Ok(()))))
        });
        let mut newest = Recent::unkept();
        newest
            .files
            .push(PathBuf::from("/new/Save {name} Grüße.scene"));
        let raw = "external {name} drive failure";
        let prepared = regional::with_preferences(&english, || {
            super::prepare_place_with(&newest, 1, &AtomicBool::new(false), |_| {
                Err(std::io::Error::other(raw))
            })
        });
        let rows = prepared.place.items.clone();
        assert_eq!(prepared.place.label, "Recent files");
        assert!(regional::with_preferences(&english, || owner
            .work
            .complete_between(1, &mut newest, prepared, None, || {
                assert!(owner.work.mail.try_lock().is_ok());
                assert!(owner.work.presentation.try_lock().is_ok());
                regional::with_preferences(&german, || owner.work.refresh_language());
                let cached = owner.work.source.cached();
                assert_eq!(cached.place.items, rows);
                assert_eq!(cached.place.label, "Zuletzt verwendete Dateien");
            })));
        regional::with_preferences(&german, || {
            owner.work.refresh_language();
            let cached = owner.work.source.cached();
            assert_eq!(cached.place.label, "Zuletzt verwendete Dateien");
            assert_eq!(cached.place.items, rows);
            assert_eq!(cached.revision, 1);
            assert!(cached.status.as_ref().unwrap().contains("Speicherort"));
            assert!(cached.status.as_ref().unwrap().contains(raw));
        });
        assert_eq!(owner.work.presentation.lock().unwrap().0, Language::German);
    }
}
