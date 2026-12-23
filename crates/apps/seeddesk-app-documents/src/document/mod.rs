//! Unified document lifecycle (New/Open/Save/Close, dirty title mark, recents, crash recovery) for
//! single-document windows; tabbed apps like Notepad use its submodules directly.
//! Apps route input/paint/inspect to Flow first while modal; File Explorer dialogs run in their own
//! window (Flow ignores input until `Flow::poll`), and Open asks to save changes only after a file
//! is chosen.

mod background;
pub mod question;
pub mod recent;
pub mod recovery;
mod recovery_notice;
mod refresh;
pub mod save_order;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use seeddesk_ui::{ButtonState, TextFieldModifiers};

use crate::canvas::Canvas;
use crate::file_question::{self, Answer, Asked};
use crate::files;
use crate::geom::Rect;
use crate::keys::Key;
use crate::text::Text;
use crate::widget::Hierarchy;
use seeddesk_app_services::file_chooser::Purpose;

pub use background::{resolve_destination, Destination, SaveId, SaveResult};
#[cfg(any(test, feature = "test-support"))]
pub use background::{SaveResolution, SaveScript, SaveWrite};

pub use question::{Leaving, Question, Recovered, Unsaved};
pub use recent::Recent;
pub use recovery::Autosave;
pub use recovery_notice::{RecoveryFailure, RecoveryNotice, RecoveryRetry, RetryRecovery};
pub use refresh::RefreshReceipt;

pub const UNSAVED_MARK: &str = "\u{2022} ";

pub const UNTITLED: &str = "Untitled";

#[must_use]
pub fn title(name: &str, unsaved: bool, app: &str) -> String {
    let mark = if unsaved { UNSAVED_MARK } else { "" };
    format!("{mark}{name} \u{2014} {app}")
}

#[must_use]
pub fn name_of(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}

/// Builds a File Explorer dialog question for `purpose`, falling back to the home directory when
/// `start` is not a directory.
/// Apps may add places and labels before calling `Question::ask`.
#[must_use]
pub fn file_question(
    purpose: Purpose,
    start: &Path,
    filters: Vec<files::Filter>,
    suggested: &str,
) -> file_question::Question {
    // The chooser's listing reader validates this folder off the window thread.
    let folder = start.to_path_buf();
    let mut question = file_question::Question::new(purpose)
        .starting_in(folder)
        .offering(filters);
    if purpose.names_a_file() && !suggested.is_empty() {
        question = question.suggesting(suggested);
    }
    question
}

#[derive(Clone, Debug)]
pub struct Kind {
    pub app: String,
    app_message: Option<crate::regional::OwnedMessage>,
    /// What one of its documents is called in a sentence: `picture`.
    pub noun: String,
    /// The name **Save as** suggests for a document with no file and no name
    /// of its own, before the ending: `picture`.
    pub suggested: String,
    pub opens: Vec<files::Filter>,
    /// The files it writes, the first being what **Save as** starts on.
    pub saves: Vec<files::Filter>,
    /// Where **Open** and **Save as** start for a document with no file and
    /// nothing opened lately: the home directory unless the app says.
    pub folder: Option<PathBuf>,
    /// The app's own directory in the session's state directory, where its
    /// recent files and unsaved copies are kept: `seeddesk-paint`.
    pub directory: String,
}

impl Kind {
    #[must_use]
    pub fn new(app: &str, noun: &str, filter: files::Filter, directory: &str) -> Self {
        Self {
            app: app.to_owned(),
            app_message: None,
            noun: noun.to_owned(),
            suggested: noun.to_owned(),
            opens: vec![filter.clone()],
            saves: vec![filter],
            folder: None,
            directory: directory.to_owned(),
        }
    }

    /// Opt this application display name into localization explicitly. File
    /// filters, suggested names, the canonical app value and requests stay fixed.
    pub fn with_app_message(mut self, message: crate::regional::OwnedMessage) -> Self {
        self.app_message = Some(message);
        self
    }
    pub fn display_app(&self) -> String {
        self.app_message
            .as_ref()
            .and_then(|message| crate::regional::render_message(message).ok())
            .unwrap_or_else(|| self.app.clone())
    }

    #[must_use]
    pub fn suggesting(mut self, name: &str) -> Self {
        name.clone_into(&mut self.suggested);
        self
    }

    #[must_use]
    pub fn also_opening(mut self, filters: impl IntoIterator<Item = files::Filter>) -> Self {
        self.opens.extend(filters);
        self
    }

    #[must_use]
    pub fn opening(mut self, filters: impl IntoIterator<Item = files::Filter>) -> Self {
        self.opens = filters.into_iter().collect();
        self
    }

    #[must_use]
    pub fn writes(&self, name: &str) -> bool {
        self.saves.is_empty() || self.saves.iter().any(|filter| filter.offers_name(name))
    }

    /// Strips any opened-but-not-writable extension from `name` (e.g. `holiday.jpg` -> `holiday`)
    /// so File Explorer appends the app's writable extension on Save as.
    #[must_use]
    pub fn without_foreign_ending(&self, name: &str) -> String {
        if self.writes(name) {
            return name.to_owned();
        }
        self.opens
            .iter()
            .map(|filter| filter.without_its_ending(name))
            .min_by_key(|stem| stem.len())
            .unwrap_or(name)
            .to_owned()
    }

    #[must_use]
    pub fn starting_in(mut self, folder: PathBuf) -> Self {
        self.folder = Some(folder);
        self
    }

    /// Retained for older apps. Recovery copies have no fixed byte cap.
    #[must_use]
    pub const fn copies_up_to(self, _former_limit: u64) -> Self {
        self
    }
}

/// One question of which file the app asks for itself, beside opening and
/// saving the document: importing, exporting.
#[derive(Clone, Debug)]
pub struct Asking {
    pub purpose: Purpose,
    /// What the question is called and what its finishing button says, when
    /// not the purpose's own words.
    pub heading: Option<(String, String)>,
    pub filters: Vec<files::Filter>,
    pub suggested: String,
    pub start: Option<PathBuf>,
}

impl Asking {
    #[must_use]
    pub fn new(purpose: Purpose, filters: Vec<files::Filter>) -> Self {
        Self {
            purpose,
            heading: None,
            filters,
            suggested: String::new(),
            start: None,
        }
    }

    #[must_use]
    pub fn called(mut self, heading: &str, verb: &str) -> Self {
        self.heading = Some((heading.to_owned(), verb.to_owned()));
        self
    }

    #[must_use]
    pub fn suggesting(mut self, name: &str) -> Self {
        name.clone_into(&mut self.suggested);
        self
    }

    #[must_use]
    pub fn starting_in(mut self, folder: PathBuf) -> Self {
        self.start = Some(folder);
        self
    }
}

/// No question of the app's own: what a [`Flow`] that asks none is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Nothing {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Recovery {
    pub name: String,
    pub path: Option<PathBuf>,
    pub bytes: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step<T = Nothing> {
    Nothing,
    /// Read this file as the document, then say [`Flow::opened`] or
    /// [`Flow::open_failed`].
    Open(PathBuf),
    /// Write the document to this file, then say [`Flow::saved`] or
    /// [`Flow::save_failed`].
    Save(PathBuf),
    /// Start a new, empty document, then say [`Flow::started`].
    New,
    Close,
    /// Read this copy of unsaved work as the document, then say
    /// [`Flow::recovered`] or [`Flow::recover_failed`].
    Recover(Recovery),
    /// One of the app's own questions ([`Flow::ask`]) chose this file.
    Chose(T, PathBuf),
}

/// Explicit UI ownership of a writer failure; external detail is never looked up.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SaveError {
    Owned(crate::regional::OwnedMessage),
    External(String),
    Detail(crate::regional::OwnedMessage, String),
}
impl From<String> for SaveError {
    fn from(detail: String) -> Self {
        Self::External(detail)
    }
}
impl From<SaveError> for String {
    fn from(error: SaveError) -> Self {
        error.render().unwrap_or_else(|diagnostic| diagnostic)
    }
}
impl SaveError {
    pub fn render(&self) -> Result<String, String> {
        self.render_in(crate::regional::preferences().language)
    }
    pub fn render_in(&self, language: crate::regional::Language) -> Result<String, String> {
        match self {
            Self::Owned(message) => message.render(language),
            Self::External(detail) => Ok(detail.clone()),
            Self::Detail(message, detail) => {
                let mut shown = message.render(language)?;
                shown.push('\n');
                shown.push_str(detail);
                Ok(shown)
            }
        }
    }
}

/// A writer's typed error, kept beside the diagnostic the save lanes carry.
type RetainedError = std::sync::Arc<std::sync::Mutex<Option<SaveError>>>;

fn retain(retained: &RetainedError, error: SaveError) -> String {
    let diagnostic = error
        .render_in(crate::regional::Language::English)
        .unwrap_or_else(|diagnostic| diagnostic);
    *retained
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(error);
    diagnostic
}

/// The receipt for a background save. `current` identifies the latest save
/// request of this document; `revision` identifies its captured snapshot.
/// A current save may establish its chosen path while newer edits remain dirty.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SaveCompletion<T = Nothing> {
    pub id: SaveId,
    pub path: PathBuf,
    pub revision: u64,
    pub current: bool,
    pub result: SaveResult,
    /// Deferred UI failure beside the unchanged English/opaque diagnostic result.
    pub failure_message: Option<SaveError>,
    pub step: Step<T>,
}

/// Permit for a deferred Save capturing original intent and request identity; keep beside the exact
/// destination and immutable snapshot while encoding.
/// Late-finishing owned producers may bind their snapshot revision via
/// `Flow::bind_prepared_save_snapshot` before submitting.
#[derive(Debug)]
pub struct PreparedSave {
    owner: std::sync::Arc<()>,
    stamp: background::Stamp,
    request: save_order::PreparedSave,
}

impl PreparedSave {
    #[must_use]
    pub fn id(&self) -> SaveId {
        self.stamp.id
    }

    #[must_use]
    pub fn revision(&self) -> u64 {
        self.stamp.revision
    }
}

/// Identity of a read, tied to one flow, document lifetime and revision.
#[derive(Clone, Debug)]
pub struct ReadReceipt {
    owner: std::sync::Arc<()>,
    request: u64,
    epoch: u64,
    revision: u64,
}

#[derive(Clone, Debug)]
enum Why<T> {
    Open,
    SaveAs,
    Own(T),
}

enum Standing<T> {
    /// Which file, asked of File Explorer, which answers in its own window.
    /// Nothing of it is drawn over this window, which waits for the answer.
    Asked(Asked, Why<T>),
    Unsaved(Question<Unsaved>),
    Recovering(Question<Recovered>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Then {
    Close,
    New,
    Open(PathBuf),
    Recover,
}

impl Then {
    const fn leaving(&self) -> Leaving {
        match self {
            Self::Close => Leaving::Closing,
            Self::New => Leaving::StartingNew,
            Self::Open(_) => Leaving::OpeningAnother,
            Self::Recover => Leaving::Recovering,
        }
    }
}

pub struct Flow<T = Nothing> {
    kind: Kind,
    path: Option<PathBuf>,
    /// What the document is called when not after its file: a project that
    /// states its own name.
    name: Option<String>,
    unsaved: bool,
    external_unsaved: bool,
    revision: u64,
    epoch: u64,
    read_request: u64,
    owner: std::sync::Arc<()>,
    next_save: u64,
    latest_save: Option<background::Stamp>,
    saves: background::Saves,
    save_messages: std::collections::HashMap<u64, RetainedError>,
    then_save: Option<SaveId>,
    leave_save_requested: bool,
    /// Names the person chose in File Explorer while nothing stood there,
    /// which no save of this window has written yet. A save to one only
    /// creates it: whatever appeared there meanwhile is left alone.
    chosen_free: std::collections::HashSet<PathBuf>,
    scanning: Option<crate::saved::ReadTask<recovery::Scan>>,
    notices: std::collections::VecDeque<RecoveryNotice>,
    /// Where copies were last looked for, so a failed look can be retried.
    discovery: Option<PathBuf>,
    /// The person asked for this look: offer what it finds over a document.
    discovery_explicit: bool,
    trouble: Option<String>,
    recent: Recent,
    autosave: Autosave,
    standing: Option<Standing<T>>,
    then: Option<Then>,
    orphans: Vec<recovery::Candidate>,
    loading_recovery: Option<crate::saved::ReadTask<Option<recovery::Orphan>>>,
    /// One completed payload whose automatic offer waits for startup I/O.
    deferred_recovery: Option<recovery::Orphan>,
    recovering: Option<recovery::Orphan>,
    /// The text questions are drawn with, made when the first one is asked.
    text: Option<Text>,
    window: Rect,
}

impl<T: Clone> Flow<T> {
    #[must_use]
    pub fn new(kind: Kind) -> Self {
        let recent = Recent::of_app(&kind.directory);
        let autosave = Autosave::of_app(&kind.directory);
        Self::keeping(kind, recent, autosave)
    }

    #[must_use]
    pub fn keeping(kind: Kind, recent: Recent, autosave: Autosave) -> Self {
        Self {
            kind,
            path: None,
            name: None,
            unsaved: false,
            external_unsaved: false,
            revision: 0,
            epoch: 0,
            read_request: 0,
            owner: std::sync::Arc::new(()),
            next_save: 0,
            latest_save: None,
            save_messages: std::collections::HashMap::new(),
            saves: background::Saves::default(),
            then_save: None,
            leave_save_requested: false,
            chosen_free: std::collections::HashSet::new(),
            scanning: None,
            notices: std::collections::VecDeque::new(),
            discovery: None,
            discovery_explicit: false,
            trouble: None,
            recent,
            autosave,
            standing: None,
            then: None,
            orphans: Vec::new(),
            loading_recovery: None,
            deferred_recovery: None,
            recovering: None,
            text: None,
            window: Rect::default(),
        }
    }

    #[must_use]
    pub fn unkept(kind: Kind) -> Self {
        Self::keeping(kind, Recent::unkept(), Autosave::in_directory(None))
    }

    /// Supply the process's cheap shared save startup handle, or a fixture's
    /// explicitly prepared owner. Install it before submitting any save. This
    /// does no filesystem work; only a Ready service accepts a new intent.
    #[must_use]
    pub fn with_save_order(mut self, service: save_order::Service) -> Self {
        assert!(
            !self.saves.pending(),
            "install save ordering before submitting saves"
        );
        self.saves = background::Saves::with_service(service);
        self
    }

    #[must_use]
    pub const fn kind(&self) -> &Kind {
        &self.kind
    }

    /// Reword caller-owned filter labels for future requests only. The app opts
    /// these labels in explicitly; extensions, rules, IDs and an already-issued
    /// chooser request are untouched. A different filter count leaves all labels intact.
    pub fn reword_filters(&mut self, write_label: &str, opening_labels: &[&str]) -> bool {
        if self.kind.saves.len() != 1 || opening_labels.len() != self.kind.opens.len() {
            return false;
        }
        let mut changed = false;
        if self.kind.saves[0].label != write_label {
            self.kind.saves[0].label = write_label.into();
            changed = true;
        }
        for (filter, label) in self.kind.opens.iter_mut().zip(opening_labels) {
            if filter.label != *label {
                filter.label = (*label).into();
                changed = true;
            }
        }
        changed
    }

    #[must_use]
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    #[must_use]
    pub fn name(&self) -> String {
        self.name.clone().unwrap_or_else(|| {
            self.path
                .as_deref()
                .map_or_else(|| crate::localization::text(UNTITLED).to_owned(), name_of)
        })
    }

    pub fn call_it(&mut self, name: Option<String>) {
        self.name = name;
    }

    #[must_use]
    pub fn title(&self) -> String {
        title(&self.name(), self.unsaved, &self.kind.display_app())
    }

    #[must_use]
    pub const fn unsaved(&self) -> bool {
        self.unsaved
    }

    #[must_use]
    pub const fn recent(&self) -> &Recent {
        &self.recent
    }

    #[must_use]
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Start a read of the current document. A second read, an edit, or a
    /// document replacement invalidates the receipt without joining its worker.
    #[must_use]
    pub fn begin_read(&mut self) -> ReadReceipt {
        self.read_request = self.read_request.wrapping_add(1);
        ReadReceipt {
            owner: std::sync::Arc::clone(&self.owner),
            request: self.read_request,
            epoch: self.epoch,
            revision: self.revision,
        }
    }

    #[must_use]
    pub fn read_is_current(&self, receipt: &ReadReceipt) -> bool {
        !self.read_was_superseded(receipt) && receipt.revision == self.revision
    }

    /// A later read/leave or replacement withdrew this read's authority.
    /// Edits to the same document make its snapshot stale, not superseded.
    #[must_use]
    pub fn read_was_superseded(&self, receipt: &ReadReceipt) -> bool {
        !std::sync::Arc::ptr_eq(&self.owner, &receipt.owner)
            || receipt.request != self.read_request
            || receipt.epoch != self.epoch
    }

    pub fn opened_for(&mut self, receipt: &ReadReceipt, path: &Path) -> Option<Step<T>> {
        self.read_is_current(receipt).then(|| self.opened(path))
    }

    /// Settle a known background read failure. The worker reports absence;
    /// this method never probes storage on the window thread.
    pub fn open_failed_for(
        &mut self,
        receipt: &ReadReceipt,
        path: &Path,
        missing: bool,
    ) -> Option<Step<T>> {
        self.read_is_current(receipt)
            .then(|| self.open_failed_known(path, missing))
    }

    /// Install a manually driven executor before submitting any save.
    /// Application tests can withhold a resolver or writer and explicitly
    /// complete it before their ordinary tick; production builds lack this API.
    #[cfg(any(test, feature = "test-support"))]
    pub fn script_saves_for_test(&mut self) -> SaveScript {
        self.saves.script()
    }

    /// Captures a Save permit before deferred transforms/encoding without filesystem I/O; keep the
    /// permit beside its exact destination and snapshot.
    /// Refuses if the native save owner is not ready, queuing nothing for replay.
    pub fn prepare_save(&mut self) -> Result<PreparedSave, String> {
        let request = self.saves.prepare()?;
        let stamp = self.reserve_save();
        Ok(PreparedSave {
            owner: self.owner.clone(),
            stamp,
            request,
        })
    }

    /// Binds the exact snapshot revision of an already-owned deferred Save; refuses (leaving permit
    /// and leave authority intact) on a later Save, another Flow, replacement document, or stale
    /// revision.
    /// Only the snapshot revision updates—intent, native owner, epoch, `SaveId`, and pending leave
    /// stay fixed.
    #[must_use]
    pub fn bind_prepared_save_snapshot(
        &mut self,
        prepared: &mut PreparedSave,
        revision: u64,
    ) -> bool {
        if revision != self.revision
            || prepared.stamp.epoch != self.epoch
            || !std::sync::Arc::ptr_eq(&self.owner, &prepared.owner)
        {
            return false;
        }
        let Some(latest) = self.latest_save.as_mut().filter(|latest| {
            latest.id == prepared.stamp.id && latest.epoch == prepared.stamp.epoch
        }) else {
            return false;
        };
        prepared.stamp.revision = revision;
        latest.revision = revision;
        true
    }

    /// Explicitly retry failed native save startup without replaying a refused
    /// Save. Returns whether a retry started; saving again is a separate action
    /// after preparation becomes ready. This does no filesystem work here.
    pub fn retry_save_preparation(&mut self) -> bool {
        self.saves.retry_preparation()
    }

    /// Resolves and encodes off the window thread, committing the returned `Replacing` stage under
    /// per-destination exclusion.
    /// Per destination, writes serialize, only the newest queued snapshot encodes, and
    /// late-resolving older aliases discard before writing; accepted saves survive Flow drop and
    /// drain at exit, while live windows must poll `poll_save`.
    pub fn save_in_background(
        &mut self,
        path: PathBuf,
        write: impl FnOnce(&Path) -> Result<seeddesk_atomic_file::Replacing, String> + Send + 'static,
    ) -> SaveId {
        let request = self.saves.prepare();
        let stamp = self.reserve_save();
        self.submit_captured_save(stamp, request, path, background::staged(write))
    }

    /// Submits a save from `prepare_save`, preserving original intent, bound snapshot revision, and
    /// request order.
    /// Panics if `prepared` belongs to a different Flow.
    pub fn save_in_background_prepared(
        &mut self,
        prepared: PreparedSave,
        path: PathBuf,
        write: impl FnOnce(&Path) -> Result<seeddesk_atomic_file::Replacing, String> + Send + 'static,
    ) -> SaveId {
        assert!(
            std::sync::Arc::ptr_eq(&self.owner, &prepared.owner),
            "a prepared save belongs to its original flow"
        );
        self.submit_captured_save(
            prepared.stamp,
            Ok(prepared.request),
            path,
            background::staged(write),
        )
    }

    fn reserve_save(&mut self) -> background::Stamp {
        self.next_save = self
            .next_save
            .checked_add(1)
            .expect("save identity exhausted");
        let stamp = background::Stamp {
            id: SaveId(self.next_save),
            epoch: self.epoch,
            revision: self.revision,
        };
        if self.then_save.is_some()
            && (self.external_unsaved
                || self
                    .latest_save
                    .is_none_or(|previous| previous.revision != self.revision))
        {
            // Explicit save after editing cancels any older pending Close/Open/New.
            self.cancel_pending_leave();
        }
        self.latest_save = Some(stamp);
        let leave_requested = std::mem::take(&mut self.leave_save_requested);
        if self.then_save.is_some() || leave_requested {
            self.then_save = self.then.as_ref().map(|_| stamp.id);
        }
        stamp
    }

    fn submit_captured_save(
        &mut self,
        stamp: background::Stamp,
        request: Result<save_order::PreparedSave, String>,
        path: PathBuf,
        write: background::Write,
    ) -> SaveId {
        let publication = self.publication_for(&path);
        self.saves
            .submit_prepared(stamp, path, write, request, publication);
        stamp.id
    }

    /// Returns `New` only if `path` was chosen as empty in File Explorer and not yet written by
    /// this window (leaving concurrent files untouched), otherwise `Replace`.
    /// Flow saves query this automatically; app-published writes such as exports call it directly.
    #[must_use]
    pub fn publication_for(&self, path: &Path) -> save_order::Publication {
        if self.chosen_free.contains(path) {
            save_order::Publication::New
        } else {
            save_order::Publication::Replace
        }
    }

    /// Keep a writer's owned error identity through the existing save lanes.
    /// Resolution, revision fencing, coalescing and shutdown draining stay unchanged.
    pub fn save_in_background_message(
        &mut self,
        path: PathBuf,
        write: impl FnOnce(&Path) -> Result<seeddesk_atomic_file::Replacing, SaveError> + Send + 'static,
    ) -> SaveId {
        let request = self.saves.prepare();
        let stamp = self.reserve_save();
        self.submit_captured_message(stamp, request, path, write)
    }

    /// Keep a prepared action's original receipt with typed producer errors (see
    /// [`Self::save_in_background_prepared`]); panics if `prepared` belongs to a different Flow.
    pub fn save_in_background_message_prepared(
        &mut self,
        prepared: PreparedSave,
        path: PathBuf,
        write: impl FnOnce(&Path) -> Result<seeddesk_atomic_file::Replacing, SaveError> + Send + 'static,
    ) -> SaveId {
        assert!(
            std::sync::Arc::ptr_eq(&self.owner, &prepared.owner),
            "a prepared save belongs to its original flow"
        );
        self.submit_captured_message(prepared.stamp, Ok(prepared.request), path, write)
    }

    /// [`Self::save_in_background_message_prepared`] for a writer that must not
    /// replace a file it has not seen: it stages a
    /// [`seeddesk_atomic_file::PinnedReplacing`] at the [`Destination`], checks
    /// the file standing there, and publishes through the destination, which
    /// refuses once that file changed. It answers `false` when publishing said
    /// a newer save took its place. Panics if `prepared` belongs to a different
    /// Flow.
    pub fn save_in_background_pinned_prepared(
        &mut self,
        prepared: PreparedSave,
        path: PathBuf,
        write: impl FnOnce(Destination) -> Result<bool, SaveError> + Send + 'static,
    ) -> SaveId {
        assert!(
            std::sync::Arc::ptr_eq(&self.owner, &prepared.owner),
            "a prepared save belongs to its original flow"
        );
        let retained = RetainedError::default();
        let failure = retained.clone();
        let write = background::pinned(move |to| write(to).map_err(|e| retain(&failure, e)));
        let id = self.submit_captured_save(prepared.stamp, Ok(prepared.request), path, write);
        self.save_messages.insert(id.0, retained);
        id
    }

    fn submit_captured_message(
        &mut self,
        stamp: background::Stamp,
        request: Result<save_order::PreparedSave, String>,
        path: PathBuf,
        write: impl FnOnce(&Path) -> Result<seeddesk_atomic_file::Replacing, SaveError> + Send + 'static,
    ) -> SaveId {
        let retained = RetainedError::default();
        let failure = retained.clone();
        let write = background::staged(move |path| write(path).map_err(|e| retain(&failure, e)));
        let id = self.submit_captured_save(stamp, request, path, write);
        self.save_messages.insert(id.0, retained);
        id
    }

    #[must_use]
    pub fn saves_pending(&self) -> bool {
        self.saves.pending()
    }

    /// Wait for every submitted save and process its ordinary revision-fenced
    /// completion. This exists only in test builds; window code cannot wait.
    /// Manually scripted executors must deliver their responses first.
    #[cfg(any(test, feature = "test-support"))]
    pub fn finish_saves_for_test(&mut self) -> Vec<SaveCompletion<T>> {
        let mut finished = Vec::new();
        while self.saves_pending() {
            if let Some(completion) = self.poll_save() {
                finished.push(completion);
            } else {
                self.saves.wait_one_for_test();
            }
        }
        finished
    }

    /// The latest request has not finished resolving, writing, or queueing.
    #[must_use]
    pub fn saving(&self) -> bool {
        self.latest_save
            .is_some_and(|stamp| stamp.epoch == self.epoch && self.saves.contains(stamp.id))
    }

    /// Cancel a deferred leave without cancelling or joining a started save.
    pub fn cancel_pending_leave(&mut self) {
        self.clear_pending_leave();
        self.read_request = self.read_request.wrapping_add(1);
        if matches!(self.standing, Some(Standing::Unsaved(_))) {
            self.standing = None;
        }
    }

    /// End leave authority without superseding an unrelated pending read.
    fn clear_pending_leave(&mut self) {
        self.then = None;
        self.then_save = None;
        self.leave_save_requested = false;
    }

    /// Poll once. A written old snapshot never clears later edits or recovery.
    /// Only the latest request of the same document can change its chosen path,
    /// and only an exact revision can finish its still-owned leave continuation.
    pub fn poll_save(&mut self) -> Option<SaveCompletion<T>> {
        let finished = self.saves.poll()?;
        let current =
            finished.stamp.epoch == self.epoch && self.latest_save == Some(finished.stamp);
        let mut step = Step::Nothing;
        if finished.result == SaveResult::Written {
            // The name holds this window's own file now.
            self.chosen_free.remove(&finished.path);
        }
        if current && finished.result == SaveResult::Written {
            self.path = Some(finished.path.clone());
            self.recent.note(&finished.path);
            if finished.stamp.revision == self.revision {
                self.unsaved = false;
                if !self.external_unsaved {
                    self.autosave.clear();
                }
                if !self.external_unsaved && self.then_save == Some(finished.stamp.id) {
                    self.then_save = None;
                    if let Some(then) = self.then.take() {
                        step = self.carry_on(then);
                    }
                }
            }
        }
        if current
            && matches!(
                finished.result,
                SaveResult::Failed(_) | SaveResult::Superseded
            )
            && self.then_save == Some(finished.stamp.id)
            && finished.stamp.revision == self.revision
            && !self.external_unsaved
        {
            // Retain leave ownership so the next explicit Save/Save As retries with the newest
            // revision.
            self.then_save = None;
            self.leave_save_requested = true;
        }
        if self.then_save == Some(finished.stamp.id)
            && finished.stamp.epoch == self.epoch
            && (finished.stamp.revision != self.revision || self.external_unsaved)
        {
            self.then_save = None;
            if let Some(then) = self.then.take() {
                step = self.leave(then);
            }
        }
        Some(SaveCompletion {
            id: finished.stamp.id,
            path: finished.path,
            revision: finished.stamp.revision,
            current,
            result: finished.result,
            failure_message: self
                .save_messages
                .remove(&finished.stamp.id.0)
                .and_then(|message| {
                    let value = message
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .take();
                    value
                }),
            step,
        })
    }

    fn replaced_document(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        self.read_request = self.read_request.wrapping_add(1);
        // Withdraw Save As chooser so it cannot save the replacement document.
        self.withdraw_save_chooser();
        self.then_save = None;
        self.then = None;
        self.leave_save_requested = false;
        self.discovery_explicit = false;
    }

    /// Unsaved work held by the app outside the committed document. This
    /// affects only asking before leaving, never the title or recovery copy.
    pub fn set_external_unsaved(&mut self, unsaved: bool) {
        self.external_unsaved = unsaved;
    }

    pub fn changed(&mut self, now: Instant) {
        self.revision = self.revision.wrapping_add(1);
        self.unsaved = true;
        self.autosave.changed(now);
    }

    /// Editable draft content changed without marking the committed document
    /// unsaved. Recovery and completion authority still advance together.
    pub fn recovery_changed(&mut self, now: Instant) {
        self.revision = self.revision.wrapping_add(1);
        self.autosave.changed(now);
    }

    /// The document is, or is not, what was last saved — for a window that
    /// knows its document came back to it, such as by taking back a preview.
    pub fn set_unsaved(&mut self, unsaved: bool, now: Instant) {
        if unsaved {
            self.changed(now);
        } else {
            self.unsaved = false;
            self.autosave.clear();
        }
    }

    /// Whether a copy of the unsaved work is due: the app then hands one to
    /// [`Flow::keep_copy`].
    #[must_use]
    pub fn copy_due(&self, now: Instant) -> bool {
        self.autosave.due(now)
    }

    /// Keep `bytes` — the document exactly as the app reads it back — as the
    /// copy of the unsaved work.
    pub fn keep_copy(&mut self, bytes: Vec<u8>) {
        self.keep_copy_with(move || Some(bytes));
    }

    /// Keep the copy `encode` makes, on the writer's own thread: for a
    /// document whose bytes take a while to make, such as a large picture,
    /// which the window hands over as it stands and carries on.
    pub fn keep_copy_with(&mut self, encode: impl FnOnce() -> Option<Vec<u8>> + Send + 'static) {
        let description = recovery::Description::now(&self.name(), self.path.as_deref());
        self.autosave.store_with(description, encode);
    }

    /// Keep a copy with checked encoding, without holding up the window.
    /// Poll `take_notice` for a failure; the previous copy remains intact.
    pub fn keep_copy_checked(
        &mut self,
        encode: impl FnOnce() -> Result<Vec<u8>, String> + Send + 'static,
    ) {
        let description = recovery::Description::now(&self.name(), self.path.as_deref());
        self.autosave.store_checked(description, encode);
    }

    /// A background recovery operation failed. Each failure is returned once,
    /// from the same queue as [`Flow::take_recovery_notice`].
    pub fn take_notice(&mut self) -> Option<String> {
        self.take_recovery_notice().map(|notice| notice.reason)
    }

    /// Recent-history recovery or write trouble, as a complete notice. Return
    /// it once, separately from document recovery failures.
    pub fn take_recent_notice(&mut self) -> Option<String> {
        self.recent.poll();
        self.recent.take_notice()
    }

    /// Return once a user-facing sentence explaining why a file chooser could not be asked or
    /// answered (e.g., File Explorer already open or desktop unavailable).
    pub fn take_trouble(&mut self) -> Option<String> {
        self.trouble.take()
    }

    /// Wait until the latest copy handed over is written, for non-window callers.
    /// Windows close without waiting; the process exit path drains recovery.
    pub fn flush(&self) {
        self.autosave.flush();
    }

    /// Release this document's recovery locks after a deterministic test drain.
    #[cfg(any(test, feature = "test-support"))]
    pub fn finish_recovery_for_test(&mut self) {
        self.autosave.finish_for_test();
    }

    /// Complete discovery for a deterministic test without consuming its reply.
    /// The next ordinary poll applies startup's normal recovery-offer rules.
    #[cfg(any(test, feature = "test-support"))]
    pub fn finish_recovery_scan_for_test(&mut self) {
        if let Some(task) = self.scanning.take() {
            self.scanning = Some(crate::saved::ReadTask::ready(task.finish()));
        }
    }

    /// Complete a recovery payload read for a deterministic test without
    /// consuming its reply. The next ordinary poll decides whether to offer it.
    #[cfg(any(test, feature = "test-support"))]
    pub fn finish_recovery_load_for_test(&mut self) {
        if let Some(task) = self.loading_recovery.take() {
            self.loading_recovery = Some(crate::saved::ReadTask::ready(task.finish()));
        }
    }

    #[must_use]
    pub fn wait(&self, now: Instant) -> Option<Duration> {
        crate::animation::next_frame([
            self.scanning.as_ref().map(|_| Duration::from_millis(120)),
            self.loading_recovery
                .as_ref()
                .map(|_| Duration::from_millis(120)),
            self.autosave.wait(now),
            self.recent.wait(),
            self.asking().then_some(Asked::POLL),
            self.saves_pending().then_some(Duration::from_millis(120)),
        ])
    }

    pub fn new_document(&mut self) -> Step<T> {
        self.leave(Then::New)
    }

    pub fn open(&mut self) -> Step<T> {
        if self.leave_save_requested && !self.asking() {
            self.cancel_pending_leave();
        }
        self.recent.poll();
        self.read_request = self.read_request.wrapping_add(1);
        let question = file_question(Purpose::Open, &self.start(), self.kind.opens.clone(), "")
            .with_place_source(self.recent.source());
        self.put(question, Why::Open)
    }

    pub fn open_path(&mut self, path: PathBuf) -> Step<T> {
        self.leave(Then::Open(path))
    }

    /// Write the document to its file, or ask where when it has none — or
    /// when its file is of a kind the app reads and does not write, which
    /// would otherwise be written over in another format under its old name.
    pub fn save(&mut self) -> Step<T> {
        match self.path.clone() {
            Some(path) if self.kind.writes(&name_of(&path)) => Step::Save(path),
            _ => self.save_as(),
        }
    }

    pub fn save_as(&mut self) -> Step<T> {
        let suggested = self
            .path
            .as_deref()
            .map(|path| self.kind.without_foreign_ending(&name_of(path)))
            .or_else(|| self.name.clone())
            .unwrap_or_else(|| self.kind.suggested.clone());
        let question = file_question(
            Purpose::Save,
            &self.start(),
            self.kind.saves.clone(),
            &suggested,
        );
        self.put(question, Why::SaveAs)
    }

    pub fn close(&mut self) -> Step<T> {
        self.leave(Then::Close)
    }

    /// Ask one of the app's own questions of which file, answered as
    /// [`Step::Chose`] with `why`.
    pub fn ask(&mut self, why: T, asking: Asking) -> Step<T> {
        let start = asking.start.clone().unwrap_or_else(|| self.start());
        let mut question = file_question(asking.purpose, &start, asking.filters, &asking.suggested);
        if let Some((heading, verb)) = asking.heading {
            question = question.called(heading, verb);
        }
        self.put(question, Why::Own(why))
    }

    /// Look for copies of unsaved work a window of this app left behind when
    /// it ended, and ask about the first of them.
    pub fn look_for_unsaved_work(&mut self) {
        if let Some(directory) = recovery::directory_of_app(&self.kind.directory) {
            self.look_in(&directory);
        }
    }

    pub fn look_in(&mut self, directory: &Path) {
        self.discovery = Some(directory.to_owned());
        let directory = directory.to_owned();
        match crate::saved::ReadTask::start(move || Ok(recovery::scan(&directory))) {
            Ok(task) => self.scanning = Some(task),
            Err(error) => self.recovery_trouble(RecoveryFailure::Scan, error),
        }
    }

    /// Wait for discovery and the next payload, for tests and non-window callers.
    /// Explicit callers may offer recovery over an existing document.
    pub fn flush_recovery_scan(&mut self) {
        if let Some(task) = self.scanning.take() {
            self.scanned_recovery(task.finish(), true);
        }
        if let Some(orphan) = self.deferred_recovery.take() {
            self.loaded_recovery(Ok(Some(orphan)), true);
        }
        while let Some(task) = self.loading_recovery.take() {
            self.loaded_recovery(task.finish(), true);
        }
    }

    pub fn opened(&mut self, path: &Path) -> Step<T> {
        self.replaced_document();
        self.revision = self.revision.wrapping_add(1);
        self.path = Some(path.to_owned());
        self.name = None;
        self.settled();
        self.recent.note(path);
        Step::Nothing
    }

    /// `path` could not be opened; the document is what it was. A file that
    /// is not there leaves the recent list.
    pub fn open_failed(&mut self, path: &Path) -> Step<T> {
        self.open_failed_known(path, !path.exists())
    }

    /// Settle a read failure with absence already determined by its worker.
    pub fn open_failed_known(&mut self, path: &Path, missing: bool) -> Step<T> {
        if missing {
            self.recent.forget(path);
        }
        self.cancel_pending_leave();
        Step::Nothing
    }

    pub fn saved(&mut self, path: &Path) -> Step<T> {
        self.path = Some(path.to_owned());
        self.settled();
        self.recent.note(path);
        match self.then.take() {
            Some(then) => self.carry_on(then),
            None => Step::Nothing,
        }
    }

    /// An app could not prepare its draft for saving. Dismiss only the save
    /// chooser, retaining the leave continuation for a later Retry Save.
    pub fn save_blocked(&mut self) {
        self.withdraw_save_chooser();
    }

    /// Withdraw a standing Save As chooser, closing it in File Explorer, so
    /// that no answer to it is ever taken. Other questions stay.
    fn withdraw_save_chooser(&mut self) {
        if matches!(&self.standing, Some(Standing::Asked(_, Why::SaveAs))) {
            self.standing = None;
        }
    }

    /// The document could not be written: nothing that waited for it happens.
    pub fn save_failed(&mut self) -> Step<T> {
        // Keep a requested close/open pending so Retry Save completes it.
        Step::Nothing
    }

    pub fn started(&mut self) -> Step<T> {
        self.replaced_document();
        self.revision = self.revision.wrapping_add(1);
        self.path = None;
        self.name = None;
        self.settled();
        Step::Nothing
    }

    /// The copy of unsaved work is the document now, unsaved.
    pub fn recovered(&mut self, now: Instant) -> Step<T> {
        self.replaced_document();
        self.revision = self.revision.wrapping_add(1);
        if let Some(orphan) = self.recovering.take() {
            let (slot, description, _) = orphan.adopt();
            self.path = description.path();
            self.name = None;
            self.autosave.clear();
            self.autosave.resume(slot);
            self.unsaved = true;
            self.autosave.changed(now);
        }
        // The other copies wait for the next start: this window has its
        // document.
        self.orphans.clear();
        Step::Nothing
    }

    pub fn recover_failed(&mut self) -> Step<T> {
        if let Some(orphan) = self.recovering.take() {
            orphan.keep_for_later();
        }
        self.ask_about_next_orphan();
        Step::Nothing
    }

    /// A recovery reply belongs to an edit the person has since superseded.
    /// Keep its orphan for later without asking over their newer work.
    pub fn recovery_superseded(&mut self) {
        self.release_recovering();
        if self.then == Some(Then::Recover) {
            self.then = None;
            self.then_save = None;
        }
    }

    fn settled(&mut self) {
        self.unsaved = false;
        self.autosave.clear();
    }

    /// Whether an in-window modal question or a File Explorer dialog is active; while true, window
    /// commands wait and modal handling takes every key and press.
    #[must_use]
    pub const fn standing(&self) -> bool {
        self.standing.is_some()
    }

    /// Whether a File Explorer dialog is open; nothing is drawn over the window, and the flow
    /// intentionally swallows pointer, key, and wheel input until answered.
    #[must_use]
    pub fn asking(&self) -> bool {
        matches!(self.standing, Some(Standing::Asked(..)))
    }

    #[must_use]
    pub fn hovered_button_state(&self) -> Option<ButtonState> {
        match &self.standing {
            Some(Standing::Unsaved(question)) => question.hovered().map(|at| question.state(at)),
            Some(Standing::Recovering(question)) => question.hovered().map(|at| question.state(at)),
            Some(Standing::Asked(..)) | None => None,
        }
    }

    #[must_use]
    pub fn question(&self) -> Option<(&str, Vec<&str>)> {
        fn said<A: Copy>(question: &Question<A>) -> (&str, Vec<&str>) {
            let answers = question
                .choices()
                .iter()
                .map(|choice| choice.label.as_str())
                .collect();
            (question.title(), answers)
        }
        match &self.standing {
            Some(Standing::Unsaved(question)) => Some(said(question)),
            Some(Standing::Recovering(question)) => Some(said(question)),
            _ => None,
        }
    }

    /// Every box of the question **Point at...** can be asked about.
    #[must_use]
    pub fn question_areas(&self) -> Vec<Rect> {
        let placed = match &self.standing {
            Some(Standing::Unsaved(question)) => question.placed(),
            Some(Standing::Recovering(question)) => question.placed(),
            _ => None,
        };
        placed
            .map(|placed| placed.areas().collect())
            .unwrap_or_default()
    }

    /// Answer the standing **Save changes?** as if pressed: for a window that
    /// is driven without a pointer.
    pub fn answer(&mut self, answer: Unsaved) -> Step<T> {
        if matches!(self.standing, Some(Standing::Unsaved(_))) {
            self.standing = None;
            self.answer_unsaved(answer)
        } else {
            Step::Nothing
        }
    }

    pub fn answer_recovery(&mut self, answer: Recovered) -> Step<T> {
        if matches!(self.standing, Some(Standing::Recovering(_))) {
            self.standing = None;
            self.answer_recovered(answer)
        } else {
            Step::Nothing
        }
    }

    /// Work out where whatever stands goes in `window`, in the window's own
    /// logical pixels.
    pub fn lay_out(&mut self, window: Rect) {
        self.window = window;
        match &mut self.standing {
            Some(Standing::Unsaved(question)) => {
                if let Some(text) = text(&mut self.text) {
                    question.lay_out(window, text);
                }
            }
            Some(Standing::Recovering(question)) => {
                if let Some(text) = text(&mut self.text) {
                    question.lay_out(window, text);
                }
            }
            Some(Standing::Asked(..)) | None => {}
        }
    }

    pub fn paint(&mut self, canvas: &mut Canvas, window: Rect) {
        if self.standing.is_none() {
            return;
        }
        self.lay_out(window);
        match &self.standing {
            Some(Standing::Unsaved(question)) => {
                if let Some(text) = &self.text {
                    question.paint(canvas, text);
                }
            }
            Some(Standing::Recovering(question)) => {
                if let Some(text) = &self.text {
                    question.paint(canvas, text);
                }
            }
            Some(Standing::Asked(..)) | None => {}
        }
    }

    /// What **Point at...** says at one point while something stands, and
    /// whether that was the whole answer.
    pub fn inspect(&self, hierarchy: &mut Hierarchy, x: f64, y: f64) -> bool {
        match &self.standing {
            Some(Standing::Unsaved(question)) => question.inspect(hierarchy, x, y),
            Some(Standing::Recovering(question)) => question.inspect(hierarchy, x, y),
            Some(Standing::Asked(..)) | None => false,
        }
    }

    /// The pointer moved to `at`, in the window's logical pixels, or left it.
    /// Nothing when nothing stands; otherwise whether it looks different.
    pub fn pointer_moved(&mut self, at: Option<(i32, i32)>) -> Option<bool> {
        Some(match self.standing.as_mut()? {
            Standing::Unsaved(question) => question.pointer_moved(at),
            Standing::Recovering(question) => question.pointer_moved(at),
            Standing::Asked(..) => false,
        })
    }

    pub fn press(&mut self) -> Option<bool> {
        Some(match self.standing.as_mut()? {
            Standing::Unsaved(question) => question.press(),
            Standing::Recovering(question) => question.press(),
            Standing::Asked(..) => false,
        })
    }

    pub fn release(&mut self, time: u32) -> Option<Step<T>> {
        let _ = time;
        Some(match self.standing.as_mut()? {
            Standing::Asked(..) => Step::Nothing,
            Standing::Unsaved(question) => match question.release() {
                question::Outcome::Answered(answer) => {
                    self.standing = None;
                    self.answer_unsaved(answer)
                }
                _ => Step::Nothing,
            },
            Standing::Recovering(question) => match question.release() {
                question::Outcome::Answered(answer) => {
                    self.standing = None;
                    self.answer_recovered(answer)
                }
                _ => Step::Nothing,
            },
        })
    }

    pub fn commands(&self) -> crate::commands::Table<u32> {
        use crate::commands::{Table, DOCUMENT_COMMAND_START};
        match &self.standing {
            Some(Standing::Unsaved(question)) => question
                .commands()
                .map(|index| DOCUMENT_COMMAND_START + index as u32),
            Some(Standing::Recovering(question)) => question
                .commands()
                .map(|index| DOCUMENT_COMMAND_START + index as u32),
            Some(Standing::Asked(..)) | None => Table::new([]),
        }
    }

    /// Run a modal answer from the current table; stale or hidden entries do nothing.
    pub fn window_command(&mut self, action: u32) -> Option<Step<T>> {
        let index = action.checked_sub(crate::commands::DOCUMENT_COMMAND_START)? as usize;
        if !self
            .commands()
            .get(action)
            .is_some_and(|entry| entry.enabled)
        {
            return None;
        }
        Some(match self.standing.as_mut()? {
            Standing::Asked(..) => return None,
            Standing::Unsaved(question) => match question.command(index) {
                question::Outcome::Answered(answer) => self.answer(answer),
                _ => Step::Nothing,
            },
            Standing::Recovering(question) => match question.command(index) {
                question::Outcome::Answered(answer) => self.answer_recovery(answer),
                _ => Step::Nothing,
            },
        })
    }

    /// One key. Nothing when nothing stands; whatever stands takes every key.
    pub fn key(
        &mut self,
        key: Key,
        modifiers: TextFieldModifiers,
        typed: Option<&str>,
    ) -> Option<Step<T>> {
        let _ = typed;
        Some(match self.standing.as_mut()? {
            Standing::Asked(..) => Step::Nothing,
            Standing::Unsaved(question) => match question.key(key, modifiers) {
                question::Outcome::Answered(answer) => {
                    self.standing = None;
                    self.answer_unsaved(answer)
                }
                _ => Step::Nothing,
            },
            Standing::Recovering(question) => match question.key(key, modifiers) {
                question::Outcome::Answered(answer) => {
                    self.standing = None;
                    self.answer_recovered(answer)
                }
                _ => Step::Nothing,
            },
        })
    }

    pub fn scroll(&mut self, notches: f64) -> Option<bool> {
        let _ = notches;
        Some(match self.standing.as_mut()? {
            Standing::Asked(..) | Standing::Unsaved(_) | Standing::Recovering(_) => false,
        })
    }

    /// On the window's ordinary tick: what File Explorer answered.
    /// Nothing when nothing stands; otherwise whether it looks different, and
    /// what to carry out.
    pub fn poll(&mut self) -> Option<(bool, Step<T>)> {
        self.poll_with_recovery_deferred(false)
    }

    /// Poll chooser and recovery workers while a launch read is pending; `deferred` holds at most
    /// one completed payload (handling read failures at once and loading no second payload) until
    /// an un-deferred poll applies document rules, while explicit flushes keep their own rules.
    pub fn poll_with_recovery_deferred(&mut self, deferred: bool) -> Option<(bool, Step<T>)> {
        let app_name = self.kind.display_app();
        let mut changed = match self.standing.as_mut() {
            Some(Standing::Unsaved(question)) => question.refresh_language(),
            Some(Standing::Recovering(question)) => {
                question.refresh_recovery_app(&app_name) | question.refresh_language()
            }
            _ => false,
        };
        if let Some(result) = self
            .scanning
            .as_ref()
            .and_then(crate::saved::ReadTask::poll)
        {
            self.scanning = None;
            self.scanned_recovery(result, self.discovery_explicit);
            if !deferred {
                return Some((true, Step::Nothing));
            }
            changed = true;
        }
        // Apply at most one recovery transition per tick, as ordinary polling
        // does. A load just started by discovery is observed on the next tick.
        if !changed {
            if !deferred {
                if let Some(orphan) = self.deferred_recovery.take() {
                    self.loaded_recovery(Ok(Some(orphan)), self.discovery_explicit);
                    return Some((true, Step::Nothing));
                }
            }
            if let Some(result) = self
                .loading_recovery
                .as_ref()
                .and_then(crate::saved::ReadTask::poll)
            {
                self.loading_recovery = None;
                match result {
                    Ok(Some(orphan)) if deferred => self.deferred_recovery = Some(orphan),
                    result => self.loaded_recovery(result, self.discovery_explicit),
                }
                if !deferred {
                    return Some((true, Step::Nothing));
                }
                changed = true;
            }
        }
        let Some(Standing::Asked(asked, _)) = self.standing.as_mut() else {
            return if changed {
                Some((true, Step::Nothing))
            } else {
                self.standing.as_ref().map(|_| (false, Step::Nothing))
            };
        };
        let Some(answer) = asked.poll() else {
            return Some((changed, Step::Nothing));
        };
        Some((true, self.answered(answer)))
    }

    fn start(&self) -> PathBuf {
        self.path
            .as_deref()
            .or_else(|| self.recent.files().first().map(PathBuf::as_path))
            .and_then(Path::parent)
            .map(Path::to_path_buf)
            .or_else(|| self.kind.folder.clone())
            .unwrap_or_else(seeddesk_app_storage::homes::home)
    }

    /// Open one desktop file dialog at a time, answered on poll as `why`; rejects concurrent
    /// requests with a trouble notice until answered or closed.
    fn put(&mut self, question: file_question::Question, why: Why<T>) -> Step<T> {
        if self.asking() {
            self.trouble = Some(
                crate::localization::text(
                    "File Explorer is already asking which file. Answer or close it first.",
                )
                .to_owned(),
            );
            return Step::Nothing;
        }
        self.standing = Some(Standing::Asked(question.ask(), why));
        Step::Nothing
    }

    fn answered(&mut self, answer: Answer) -> Step<T> {
        let why = match self.standing.take() {
            Some(Standing::Asked(_, why)) => why,
            standing => {
                self.standing = standing;
                return Step::Nothing;
            }
        };
        let (path, free) = match answer {
            Answer::Files { files, replace, .. } => match files.into_iter().next() {
                Some(path) => {
                    let free = !replace.contains(&path);
                    (path, free)
                }
                None => {
                    self.clear_pending_leave();
                    return Step::Nothing;
                }
            },
            // The files opened lately are the one place the flow offers.
            Answer::Item { id, .. } => (Recent::chosen(&id), false),
            Answer::Cancelled => {
                self.clear_pending_leave();
                return Step::Nothing;
            }
            Answer::Unavailable(reason) => {
                self.clear_pending_leave();
                self.trouble = Some(reason);
                return Step::Nothing;
            }
        };
        if !matches!(why, Why::Open) {
            if free {
                self.chosen_free.insert(path.clone());
            } else {
                self.chosen_free.remove(&path);
            }
        }
        match why {
            Why::Open => self.leave(Then::Open(path)),
            Why::SaveAs => Step::Save(path),
            Why::Own(why) => Step::Chose(why, path),
        }
    }

    fn leave(&mut self, then: Then) -> Step<T> {
        // Only Close bypasses an active chooser; other actions would orphan the prompt.
        if self.asking() && then != Then::Close {
            self.trouble = Some(
                crate::localization::text(
                    "File Explorer is asking which file. Answer or close it first.",
                )
                .to_owned(),
            );
            return Step::Nothing;
        }
        // A new leave request replaces any retained failed-save Retry. Its
        // own question, or current in-flight save, decides when it may leave.
        self.leave_save_requested = false;
        self.read_request = self.read_request.wrapping_add(1);
        if !self.external_unsaved
            && self.latest_save.is_some_and(|stamp| {
                stamp.epoch == self.epoch
                    && stamp.revision == self.revision
                    && self.saves.contains(stamp.id)
            })
        {
            self.then = Some(then);
            self.then_save = self.latest_save.map(|stamp| stamp.id);
            return Step::Nothing;
        }
        self.then_save = None;
        if !self.unsaved && !self.external_unsaved {
            return self.carry_on(then);
        }
        let question = Question::save_changes(&self.name(), &self.kind.noun, then.leaving());
        self.then = Some(then);
        self.stand_question(question);
        Step::Nothing
    }

    fn stand_question(&mut self, mut question: Question<Unsaved>) {
        if let Some(text) = text(&mut self.text) {
            question.lay_out(self.window, text);
        }
        self.standing = Some(Standing::Unsaved(question));
    }

    fn answer_unsaved(&mut self, answer: Unsaved) -> Step<T> {
        match answer {
            Unsaved::Cancel => {
                self.cancel_pending_leave();
                self.release_recovering();
                Step::Nothing
            }
            Unsaved::Discard => match self.then.take() {
                Some(then) => self.carry_on(then),
                None => Step::Nothing,
            },
            // The question stays answered once the file is written:
            // `saved` carries on with what waits.
            Unsaved::Save => {
                self.leave_save_requested = true;
                self.save()
            }
        }
    }

    fn carry_on(&mut self, then: Then) -> Step<T> {
        match then {
            Then::Close => {
                self.autosave.clear();
                Step::Close
            }
            Then::New => Step::New,
            Then::Open(path) => Step::Open(path),
            Then::Recover => match &mut self.recovering {
                Some(orphan) => Step::Recover(Recovery {
                    name: orphan.description.name.clone(),
                    path: orphan.description.path(),
                    bytes: std::mem::take(&mut orphan.bytes),
                }),
                None => Step::Nothing,
            },
        }
    }

    fn scanned_recovery(&mut self, result: Result<recovery::Scan, String>, explicit: bool) {
        match result {
            Ok(scan) => {
                self.orphans = scan.orphans;
                if !scan.notices.is_empty() {
                    self.recovery_trouble(RecoveryFailure::Scan, scan.notices.join("\n"));
                }
            }
            Err(error) => self.recovery_trouble(RecoveryFailure::Scan, error),
        }
        self.orphans.reverse();
        if explicit || (!self.standing() && self.path.is_none() && !self.unsaved) {
            self.ask_about_next_orphan();
        } else {
            self.orphans.clear();
        }
    }

    fn ask_about_next_orphan(&mut self) {
        if self.standing.is_some()
            || self.loading_recovery.is_some()
            || self.deferred_recovery.is_some()
            || self.recovering.is_some()
        {
            return;
        }
        while let Some(candidate) = self.orphans.pop() {
            match crate::saved::ReadTask::start(move || candidate.load()) {
                Ok(task) => {
                    self.loading_recovery = Some(task);
                    return;
                }
                Err(error) => self.recovery_trouble(RecoveryFailure::Load, error),
            }
        }
    }

    fn loaded_recovery(
        &mut self,
        result: Result<Option<recovery::Orphan>, String>,
        explicit: bool,
    ) {
        if !explicit && (self.standing() || self.path.is_some() || self.unsaved) {
            self.orphans.clear();
            // Dropping the result also releases the loaded candidate's claim.
            return;
        }
        let orphan = match result {
            Ok(Some(orphan)) => orphan,
            Ok(None) => {
                self.ask_about_next_orphan();
                return;
            }
            Err(error) => {
                self.recovery_trouble(RecoveryFailure::Load, error);
                self.ask_about_next_orphan();
                return;
            }
        };
        let mut question = Question::recover(
            &self.kind.display_app(),
            &orphan.description.name,
            &written_when(orphan.description.written),
        );
        self.recovering = Some(orphan);
        if let Some(text) = text(&mut self.text) {
            question.lay_out(self.window, text);
        }
        self.standing = Some(Standing::Recovering(question));
    }

    fn answer_recovered(&mut self, answer: Recovered) -> Step<T> {
        match answer {
            Recovered::Recover => self.leave(Then::Recover),
            Recovered::Discard => {
                if let Some(orphan) = self.recovering.take() {
                    orphan.discard();
                }
                self.ask_about_next_orphan();
                Step::Nothing
            }
            Recovered::Later => {
                self.release_recovering();
                self.ask_about_next_orphan();
                Step::Nothing
            }
        }
    }

    fn release_recovering(&mut self) {
        if let Some(orphan) = self.recovering.take() {
            orphan.keep_for_later();
        }
    }
}

/// The text questions are drawn with, made the first time one is asked. A
/// copy that cannot read its compiled-in font draws no question, and the
/// question still stands and takes its keys.
fn text(text: &mut Option<Text>) -> Option<&Text> {
    if text.is_none() {
        *text = Text::new().ok();
    }
    text.as_ref()
}

/// When a copy was written, as the question says it: the time for today, the
/// date and time otherwise.
#[must_use]
pub fn written_when(written: u64) -> String {
    let zone = crate::localtime::TimeZone::local();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs());
    when_at(written, now, &zone)
}

fn when_at(written: u64, now: u64, zone: &crate::localtime::TimeZone) -> String {
    let at = |unix: u64| {
        let unix = i64::try_from(unix).unwrap_or(i64::MAX);
        crate::localtime::civil(unix, zone.offset_at(unix))
    };
    let (then, today) = (at(written), at(now));
    if (then.year, then.month, then.day) == (today.year, today.month, today.day) {
        crate::regional::time(then)
    } else {
        crate::regional::date_time(then)
    }
}

#[cfg(test)]
mod regional_tests {
    #[test]
    fn recovery_questions_use_the_persons_date_and_clock_format() {
        use crate::regional::{self, Preferences, Region};
        let sunday = 1_791_072_000;
        let written = sunday + 13 * 3600 + 60;
        let zone = crate::localtime::TimeZone::utc();
        let german = Preferences {
            region: Some(Region::Germany),
            ..Default::default()
        };
        regional::with_preferences(&german, || {
            assert_eq!(super::when_at(written, written + 60, &zone), "13:01");
            assert_eq!(
                super::when_at(written, sunday + 86_400, &zone),
                "04.10.2026 13:01"
            );
        });
        let american = Preferences {
            region: Some(Region::UnitedStates),
            ..Default::default()
        };
        regional::with_preferences(&american, || {
            let label = super::when_at(written, sunday + 86_400, &zone);
            assert!(
                label.starts_with("10/04/2026 1:01") && label.ends_with("PM"),
                "{label}"
            );
        });
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod autosave_ticket_tests;

#[cfg(test)]
mod recovery_notice_tests;

#[cfg(test)]
mod refresh_tests;

#[cfg(test)]
mod external_draft_tests {
    use super::*;

    #[test]
    fn draft_recovery_is_due_without_a_committed_edit() {
        let directory = crate::test_support::Directory::new("draft-recovery");
        let mut flow: Flow = Flow::keeping(
            Kind::new(
                "Example",
                "document",
                crate::files::Filter::named("Documents", ["txt"]),
                "example",
            ),
            Recent::at(directory.join("recent.json")),
            Autosave::in_directory(Some(directory.join("copies"))),
        );
        let now = Instant::now();
        flow.recovery_changed(now);
        assert!(!flow.unsaved());
        assert!(flow.wait(now).is_some());
        assert!(flow.copy_due(now + Duration::from_secs(60)));
        flow.set_unsaved(false, now);
        assert!(!flow.copy_due(now + Duration::from_secs(60)));
    }

    #[test]
    fn external_work_only_changes_the_leave_question() {
        let directory = crate::test_support::Directory::new("external-draft");
        let mut flow: Flow = Flow::keeping(
            Kind::new(
                "Example",
                "document",
                crate::files::Filter::named("Documents", ["txt"]),
                "example",
            ),
            Recent::at(directory.join("recent.json")),
            Autosave::in_directory(Some(directory.join("copies"))),
        );
        let revision = flow.revision();
        flow.set_external_unsaved(true);
        assert!(!flow.unsaved());
        assert_eq!(flow.revision(), revision);
        assert!(!flow.copy_due(Instant::now()));
        assert!(matches!(flow.close(), Step::Nothing));
        assert!(flow.standing());
        assert!(matches!(flow.answer(Unsaved::Cancel), Step::Nothing));
        assert!(matches!(flow.close(), Step::Nothing));
        assert!(matches!(flow.answer(Unsaved::Discard), Step::Close));
    }
}

/// Private-state assertions driven by the upper integration owner.
#[cfg(any(test, feature = "test-support"))]
pub mod test_support {
    pub use super::background::tests::process_exit_finishes_a_save_issued_before_discard_and_close_case;
    pub use super::recent::tests::process_exit_drains_recent_changes_while_a_question_still_holds_its_source_case;
    pub use super::recent::tests::withheld_recent_reader_keeps_one_owner_across_repeated_open_and_cancel_case;
    pub use super::recovery::tests::process_exit_executes_a_clear_issued_just_before_close_case;
}
