//! Single desktop File Explorer chooser shared by apps, portal, and Mutator; runs on a worker
//! thread so the app keeps drawing while ignoring input, and dropping Asked withdraws the dialog.
//! ask_selected requires producer confirmation while originals stay open and passes exact File
//! handles via SelectedFiles::into_opened without reopening paths.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use serde::{Deserialize, Serialize};

pub use crate::file_chooser::{Item, Place, Purpose};
use crate::files;
mod selection;
#[cfg(test)]
#[path = "file_question/selection_tests.rs"]
mod selection_tests;
mod source;
pub use selection::{SelectedFiles, SelectionKind, SelectionReceipt};
pub use source::{PlaceSource, PlaceUpdate, MAX_PLACE_STATUS_BYTES};

const SERVICE: &str = "file_question";
const VERSION: u32 = 1;

#[derive(Clone, Debug)]
pub struct Question {
    purpose: Purpose,
    several: bool,
    selection_receipts: bool,
    heading: String,
    verb: String,
    folder: Option<PathBuf>,
    name: String,
    filters: Vec<files::Filter>,
    active_filter: usize,
    places: Vec<Place>,
    place_sources: Vec<(usize, PlaceSource)>,
}

impl Question {
    /// A question of one purpose, with the plain heading and verb, opening in
    /// the home folder and offering every kind of file.
    #[must_use]
    pub fn new(purpose: Purpose) -> Self {
        Self {
            purpose,
            several: false,
            selection_receipts: false,
            heading: String::new(),
            verb: String::new(),
            folder: None,
            name: String::new(),
            filters: Vec::new(),
            active_filter: 0,
            places: Vec::new(),
            place_sources: Vec::new(),
        }
    }

    #[must_use]
    pub fn called(mut self, heading: impl Into<String>, verb: impl Into<String>) -> Self {
        self.heading = heading.into();
        self.verb = verb.into();
        self
    }

    #[must_use]
    pub fn starting_in(mut self, folder: impl Into<PathBuf>) -> Self {
        self.folder = Some(folder.into());
        self
    }

    #[must_use]
    pub fn suggesting(mut self, name: impl Into<String>) -> Self {
        self.name = name.into();
        self
    }

    /// Offer these kinds of file, the first shown first. None offers every
    /// file.
    #[must_use]
    pub fn offering(mut self, filters: Vec<files::Filter>) -> Self {
        self.filters = filters;
        self
    }

    #[must_use]
    pub fn several(mut self) -> Self {
        self.several = self.purpose == Purpose::Open;
        self
    }

    #[must_use]
    pub fn with_place(mut self, place: Place) -> Self {
        self.places.push(place);
        self
    }

    #[must_use]
    pub fn with_place_source(mut self, source: PlaceSource) -> Self {
        source.refresh();
        self.place_sources.push((self.places.len(), source.clone()));
        self.places.push(source.cached().place);
        self
    }

    #[must_use]
    pub const fn purpose(&self) -> Purpose {
        self.purpose
    }

    #[must_use]
    pub const fn takes_several(&self) -> bool {
        self.several
    }

    #[must_use]
    pub fn heading(&self) -> &str {
        &self.heading
    }

    #[must_use]
    pub fn verb(&self) -> &str {
        &self.verb
    }

    #[must_use]
    pub fn folder(&self) -> Option<&Path> {
        self.folder.as_deref()
    }

    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    #[must_use]
    pub fn filters(&self) -> &[files::Filter] {
        &self.filters
    }

    #[must_use]
    pub const fn active_filter(&self) -> usize {
        self.active_filter
    }

    #[must_use]
    pub fn places(&self) -> &[Place] {
        &self.places
    }

    /// Ask for existing objects with identities observed by the chooser's
    /// acceptance worker. Save destinations use the ordinary [`Self::ask`].
    #[must_use]
    pub fn ask_selected(mut self) -> AskedSelection {
        let kind = if self.purpose == Purpose::Folder {
            SelectionKind::Directory
        } else {
            SelectionKind::File
        };
        let several = self.several;
        self.selection_receipts = true;
        let asked = if self.purpose == Purpose::Save {
            Asked::answered(Answer::Unavailable(
                "Selection receipts require an existing file or folder.".into(),
            ))
        } else {
            self.ask()
        };
        AskedSelection {
            asked,
            kind,
            several,
        }
    }

    #[must_use]
    pub const fn wants_selection_receipts(&self) -> bool {
        self.selection_receipts
    }

    /// Non-blocking: returns immediately and delivers the answer through [`Asked::poll`].
    #[must_use]
    pub fn ask(self) -> Asked {
        if let Some(asked) = stand_in::asked(&self) {
            return asked;
        }
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let key = format!(
            "{}:{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        );
        let body = match request_body_keyed(&self, &key) {
            Ok(body) => body,
            Err(reason) => return Asked::answered(Answer::Unavailable(reason)),
        };
        for (index, source) in &self.place_sources {
            source.attach(&key, *index);
        }
        let (sender, receiver) = mpsc::channel();
        let line = Arc::new(Mutex::new(Line::Dialling));
        let held = Arc::clone(&line);
        let attached = self.place_sources.clone();
        let failed_key = key.clone();
        let asked = std::thread::Builder::new()
            .name("file-question".to_owned())
            .spawn(move || {
                let question = self;
                // Nobody is left to tell when the app no longer waits.
                let answer = asked_of_the_desktop(&body, &held, &question, &key);
                for (_, source) in &question.place_sources {
                    source.unbind(&key);
                }
                let _ = sender.send(answer);
            });
        if asked.is_err() {
            for (_, source) in attached {
                source.unbind(&failed_key);
            }
            return Asked::answered(Answer::Unavailable(
                crate::localization::text("This app could not start asking which file. Close and reopen it, then try again.")
                    .to_owned(),
            ));
        }
        Asked {
            answer: None,
            waiting: Some(receiver),
            line: Some(line),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Answer {
    /// Chosen files in File Explorer's order (save and folder answers contain exactly one).
    /// replace lists existing paths the user confirmed overwriting; filter is the 0-based index
    /// into the offered filters.
    Files {
        files: Vec<PathBuf>,
        replace: Vec<PathBuf>,
        filter: usize,
    },
    Item {
        place: usize,
        id: String,
    },
    Cancelled,
    /// The question could not be put or answered, and why, in words a person
    /// can act on.
    Unavailable(String),
}

impl Answer {
    #[must_use]
    pub fn file(&self) -> Option<&Path> {
        match self {
            Self::Files { files, .. } => files.first().map(PathBuf::as_path),
            Self::Item { .. } | Self::Cancelled | Self::Unavailable(_) => None,
        }
    }

    #[must_use]
    pub fn may_replace(&self, path: &Path) -> bool {
        matches!(self, Self::Files { replace, .. } if replace.iter().any(|agreed| agreed == path))
    }
}

/// Pending file question handle.
/// Dropping it before an answer arrives withdraws the question and closes File Explorer's dialog.
pub struct Asked {
    answer: Option<Delivery>,
    waiting: Option<Receiver<Delivery>>,
    line: Option<Arc<Mutex<Line>>>,
}

/// Where the asking thread's connection to the desktop stands, shared with
/// the [`Asked`] that waits on it so that either can end it.
enum Line {
    Dialling,
    Open(crate::desktop_service::HangUp),
    /// The app stopped waiting; a connection put through now is ended at
    /// once.
    Withdrawn,
}

impl Drop for Asked {
    fn drop(&mut self) {
        let Some(line) = self.line.take() else {
            return;
        };
        let mut line = line.lock().unwrap_or_else(PoisonError::into_inner);
        if let Line::Open(hang_up) = std::mem::replace(&mut *line, Line::Withdrawn) {
            hang_up.hang_up();
        }
    }
}

impl std::fmt::Debug for Asked {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Asked")
            .field("answer", &self.answer)
            .field("waiting", &self.waiting.is_some())
            .finish()
    }
}

impl Asked {
    /// How often an app looks again for an answer it is waiting for. A person
    /// choosing a file does not notice a fifth of a second, and an app with
    /// no question standing is never woken for one.
    pub const POLL: Duration = Duration::from_millis(200);

    #[must_use]
    pub const fn answered(answer: Answer) -> Self {
        Self {
            answer: Some(Delivery {
                answer,
                selected: None,
            }),
            waiting: None,
            line: None,
        }
    }

    /// The answer, the first time it is asked for after it arrived. Nothing
    /// while the person is still choosing, and nothing ever again once it
    /// has been taken.
    pub fn poll(&mut self) -> Option<Answer> {
        self.poll_delivery().map(|delivery| delivery.answer)
    }

    fn poll_delivery(&mut self) -> Option<Delivery> {
        if let Some(answer) = self.answer.take() {
            self.waiting = None;
            return Some(answer);
        }
        let waiting = self.waiting.as_ref()?;
        let answer = match waiting.try_recv() {
            Ok(answer) => answer,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => Answer::Unavailable(
                crate::localization::text(
                    "This app stopped waiting for its file question. Try again.",
                )
                .to_owned(),
            )
            .into(),
        };
        self.waiting = None;
        Some(answer)
    }

    #[must_use]
    pub const fn waiting(&self) -> bool {
        self.answer.is_some() || self.waiting.is_some()
    }
}

/// An opt-in question. Dropping it withdraws the same underlying question.
#[derive(Debug)]
pub struct AskedSelection {
    asked: Asked,
    kind: SelectionKind,
    several: bool,
}

impl AskedSelection {
    pub const POLL: Duration = Asked::POLL;

    /// Take an exact selected-object answer once. Cancellation, unavailable
    /// service and application-owned items retain the ordinary answer shape.
    /// A path-only answer never silently becomes a new identity observation.
    pub fn poll(&mut self) -> Option<Result<SelectedFiles, Answer>> {
        let Delivery { answer, selected } = self.asked.poll_delivery()?;
        Some(match answer {
            Answer::Files {
                files,
                replace,
                filter,
            } => {
                let valid = selected.as_ref().is_some_and(|selected| {
                    valid_receipts(&files, selected.files(), self.kind, self.several)
                });
                if !replace.is_empty() || !valid {
                    Err(Answer::Unavailable(
                        "SeedDesk did not return the accepted objects' identities. Choose again."
                            .into(),
                    ))
                } else {
                    let mut selected = selected.expect("validated acquired selection");
                    selected.filter = filter;
                    Ok(selected)
                }
            }
            answer => Err(answer),
        })
    }

    #[must_use]
    pub const fn waiting(&self) -> bool {
        self.asked.waiting()
    }
}

#[derive(Debug)]
struct Delivery {
    answer: Answer,
    selected: Option<SelectedFiles>,
}

impl From<Answer> for Delivery {
    fn from(answer: Answer) -> Self {
        Self {
            answer,
            selected: None,
        }
    }
}

impl Delivery {
    fn selected(answer: Result<SelectedFiles, Answer>) -> Self {
        match answer {
            Ok(selected) => Self {
                answer: Answer::Files {
                    files: selected
                        .files
                        .iter()
                        .map(|receipt| receipt.path().to_owned())
                        .collect(),
                    replace: Vec::new(),
                    filter: selected.filter,
                },
                selected: Some(selected),
            },
            Err(answer) => answer.into(),
        }
    }
}

#[derive(Serialize)]
struct Request<'a> {
    service: &'static str,
    version: u32,
    asking: Asking,
    multiple: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    selection_receipts: bool,
    title: &'a str,
    accept: &'a str,
    folder: Vec<u8>,
    name: &'a str,
    filters: Vec<WireFilter>,
    active_filter: usize,
    places: Vec<WirePlace<'a>>,
    #[serde(skip_serializing_if = "str::is_empty")]
    key: &'a str,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    place_sources: Vec<WireSource>,
}

#[derive(Serialize)]
struct WireSource {
    place: usize,
    status: Option<String>,
    retry: bool,
    busy: bool,
    revision: u64,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum Asking {
    OpenFile,
    OpenFolder,
    SaveFile,
}

#[derive(Serialize)]
struct WireFilter {
    label: String,
    /// Wire rule tags: 0 = filename glob ("*.txt"), 1 = media type ("image/png").
    rules: Vec<(u32, String)>,
}

#[derive(Serialize)]
struct WirePlace<'a> {
    label: &'a str,
    when_empty: &'a str,
    items: Vec<WireItem<'a>>,
}

#[derive(Serialize)]
struct WireItem<'a> {
    id: &'a str,
    label: &'a str,
    detail: &'a str,
}

#[derive(Deserialize)]
#[serde(tag = "result", rename_all = "snake_case", deny_unknown_fields)]
enum Reply {
    Ready {
        version: u32,
    },
    RetryPlace {
        version: u32,
        place: usize,
    },
    Chosen {
        version: u32,
        files: Vec<Vec<u8>>,
        replace: Vec<Vec<u8>>,
        filter: usize,
    },
    Selected {
        version: u32,
        selection: u64,
        files: Vec<Vec<u8>>,
        filter: usize,
        receipts: Vec<SelectionReceipt>,
    },
    Acquired {
        version: u32,
        selection: u64,
    },
    ChoseItem {
        version: u32,
        place: usize,
        id: String,
    },
    Cancelled {
        version: u32,
    },
    Unavailable {
        version: u32,
        reason: String,
    },
}

/// Desktop matches globs case-sensitively: emit each extension plainly first (used for saves), then
/// case variants.
fn wire_filter(filter: &files::Filter) -> Option<WireFilter> {
    if filter.offers_folders_only() {
        return None;
    }
    let mut rules = Vec::new();
    for extension in filter.extensions() {
        rules.push((0, format!("*.{extension}")));
        let either_case = extension
            .chars()
            .map(|character| {
                let lower = character.to_ascii_lowercase();
                let upper = character.to_ascii_uppercase();
                if lower == upper {
                    character.to_string()
                } else {
                    format!("[{lower}{upper}]")
                }
            })
            .collect::<String>();
        if either_case != *extension {
            rules.push((0, format!("*.{either_case}")));
        }
    }
    for rule in filter.rules() {
        rules.push(match rule {
            seeddesk_service_wire::file_chooser::FilterRule::Glob(pattern) => (0, pattern.clone()),
            seeddesk_service_wire::file_chooser::FilterRule::MimeType(pattern) => {
                (1, pattern.clone())
            }
        });
    }
    // A filter that offers everything is no filter, and the desktop is told
    // nothing rather than a pattern that matches everything.
    (!rules.is_empty()).then(|| WireFilter {
        label: filter.label.clone(),
        rules,
    })
}

#[cfg(test)]
fn request_body(question: &Question) -> Result<Vec<u8>, String> {
    request_body_keyed(question, "")
}

fn request_body_keyed(question: &Question, key: &str) -> Result<Vec<u8>, String> {
    use std::os::unix::ffi::OsStrExt;
    let filters = question
        .filters
        .iter()
        .filter_map(wire_filter)
        .collect::<Vec<_>>();
    let request = Request {
        key: if question.place_sources.is_empty() && !question.selection_receipts {
            ""
        } else {
            key
        },
        place_sources: question
            .place_sources
            .iter()
            .map(|(place, source)| {
                let cached = source.cached();
                WireSource {
                    place: *place,
                    status: cached.status,
                    retry: cached.retry,
                    // Keep busy: true until the Ready event binds and publishes the source.
                    busy: true,
                    revision: cached.revision,
                }
            })
            .collect(),
        service: SERVICE,
        version: VERSION,
        asking: match question.purpose {
            Purpose::Open => Asking::OpenFile,
            Purpose::Folder => Asking::OpenFolder,
            Purpose::Save => Asking::SaveFile,
        },
        multiple: question.several,
        selection_receipts: question.selection_receipts,
        title: &question.heading,
        accept: &question.verb,
        folder: question
            .folder
            .as_deref()
            .filter(|folder| folder.is_absolute())
            .map(|folder| folder.as_os_str().as_bytes().to_vec())
            .unwrap_or_default(),
        name: &question.name,
        active_filter: question.active_filter.min(filters.len().saturating_sub(1)),
        filters,
        places: question
            .places
            .iter()
            .map(|place| WirePlace {
                label: &place.label,
                when_empty: &place.when_empty,
                items: place
                    .items
                    .iter()
                    .map(|item| WireItem {
                        id: &item.id,
                        label: &item.label,
                        detail: &item.detail,
                    })
                    .collect(),
            })
            .collect(),
    };
    serde_json::to_vec(&request).map_err(|error| {
        eprintln!("seeddesk-app-toolkit: cannot describe a file question: {error}");
        "This app could not describe which file it wants. Try again.".to_owned()
    })
}

/// Ask the desktop, and wait as long as the person takes, unless the app
/// stops waiting first.
fn asked_of_the_desktop(
    body: &[u8],
    line: &Mutex<Line>,
    question: &Question,
    key: &str,
) -> Delivery {
    let mut subscription = match crate::desktop_service::subscribe(body) {
        Ok(subscription) => subscription,
        Err(reason) => {
            eprintln!("seeddesk-app-toolkit: cannot ask the desktop which file: {reason}");
            return Answer::Unavailable(
                "SeedDesk could not be asked which file. Try again in a moment.".to_owned(),
            )
            .into();
        }
    };
    {
        let mut line = line.lock().unwrap_or_else(PoisonError::into_inner);
        if matches!(*line, Line::Withdrawn) {
            // Dropping the subscription ends the connection, and with it the
            // question. Nobody reads this answer.
            return Answer::Cancelled.into();
        }
        match subscription.hang_up_handle() {
            Ok(hang_up) => *line = Line::Open(hang_up),
            // Without a handle the question is only withdrawn when the app
            // ends; it is still answered.
            Err(reason) => eprintln!("seeddesk-app-toolkit: {reason}"),
        }
    }
    loop {
        match subscription.next_message() {
            Ok(reply) => match serde_json::from_slice::<Reply>(reply) {
                Ok(Reply::Ready { version: VERSION }) => {
                    for (place, source) in &question.place_sources {
                        source.bind(key, *place);
                    }
                }
                Ok(Reply::RetryPlace {
                    version: VERSION,
                    place,
                }) => {
                    if let Some((_, source)) = question
                        .place_sources
                        .iter()
                        .find(|(index, _)| *index == place)
                    {
                        source.refresh();
                        source.bind(key, place);
                    }
                }
                Ok(Reply::Selected {
                    version: VERSION,
                    selection,
                    files,
                    filter,
                    receipts,
                }) if question.selection_receipts => {
                    return acquire_selection_with(
                        question,
                        line,
                        key,
                        SelectionOffer {
                            selection,
                            files,
                            filter,
                            receipts,
                        },
                        await_acquisition_confirmation,
                    );
                }
                _ => return delivery_from(reply),
            },
            Err(reason) => {
                let withdrawn = matches!(
                    *line.lock().unwrap_or_else(PoisonError::into_inner),
                    Line::Withdrawn
                );
                if !withdrawn {
                    eprintln!("seeddesk-app-toolkit: no answer to a file question: {reason}");
                }
                return Answer::Unavailable(
                    "SeedDesk stopped answering which file you chose. Try again.".to_owned(),
                )
                .into();
            }
        }
    }
}

#[cfg(test)]
fn answer_from(reply: &[u8]) -> Answer {
    delivery_from(reply).answer
}

fn delivery_from(reply: &[u8]) -> Delivery {
    use std::os::unix::ffi::OsStringExt;
    let path = |bytes: Vec<u8>| PathBuf::from(std::ffi::OsString::from_vec(bytes));
    let Ok(reply) = serde_json::from_slice::<Reply>(reply) else {
        return Answer::Unavailable(
            "SeedDesk answered which file in a way this app does not understand.".to_owned(),
        )
        .into();
    };
    let version = match &reply {
        Reply::Ready { version }
        | Reply::RetryPlace { version, .. }
        | Reply::Selected { version, .. }
        | Reply::Acquired { version, .. } => *version,
        Reply::Chosen { version, .. }
        | Reply::ChoseItem { version, .. }
        | Reply::Cancelled { version }
        | Reply::Unavailable { version, .. } => *version,
    };
    if version != VERSION {
        return Answer::Unavailable(
            "This SeedDesk answers file questions differently than this app expects. Restart the app, then try again."
                .to_owned(),
        ).into();
    }
    match reply {
        Reply::Ready { .. }
        | Reply::RetryPlace { .. }
        | Reply::Selected { .. }
        | Reply::Acquired { .. } => {
            Answer::Unavailable("SeedDesk did not finish answering which file. Try again.".into())
                .into()
        }
        Reply::Chosen {
            files,
            replace,
            filter,
            ..
        } => {
            let files = files.into_iter().map(path).collect::<Vec<_>>();
            if files.is_empty() || files.iter().any(|file| !file.is_absolute()) {
                return Answer::Unavailable(
                    "SeedDesk answered with a file this app cannot use.".to_owned(),
                )
                .into();
            }
            Answer::Files {
                files,
                replace: replace.into_iter().map(path).collect(),
                filter,
            }
            .into()
        }
        Reply::ChoseItem { place, id, .. } => Answer::Item { place, id }.into(),
        Reply::Cancelled { .. } => Answer::Cancelled.into(),
        Reply::Unavailable { reason, .. } => Answer::Unavailable(reason).into(),
    }
}

fn valid_receipts(
    files: &[PathBuf],
    receipts: &[SelectionReceipt],
    kind: SelectionKind,
    several: bool,
) -> bool {
    !files.is_empty()
        && (several || files.len() == 1)
        && files.len() == receipts.len()
        && files.iter().zip(receipts).all(|(path, receipt)| {
            receipt.path() == path && receipt.kind() == kind && receipt.valid()
        })
}

#[derive(Serialize)]
struct Acquisition<'a> {
    service: &'static str,
    version: u32,
    operation: &'static str,
    key: &'a str,
    selection: u64,
}

struct SelectionOffer {
    selection: u64,
    files: Vec<Vec<u8>>,
    filter: usize,
    receipts: Vec<SelectionReceipt>,
}

fn await_acquisition_confirmation(body: &[u8]) -> Result<Vec<u8>, String> {
    // Standing acquisition (producer may be scheduled or blocked), not a short timeout call;
    // question withdrawal retires this endpoint.
    let mut subscription = crate::desktop_service::subscribe(body)?;
    subscription.next_message().map(<[u8]>::to_vec)
}

fn acquire_selection_with(
    question: &Question,
    line: &Mutex<Line>,
    key: &str,
    offer: SelectionOffer,
    ack: impl FnOnce(&[u8]) -> Result<Vec<u8>, String>,
) -> Delivery {
    let SelectionOffer {
        selection,
        files,
        filter,
        receipts,
    } = offer;
    use std::os::unix::ffi::OsStringExt;
    let paths = files
        .into_iter()
        .map(|bytes| PathBuf::from(std::ffi::OsString::from_vec(bytes)))
        .collect::<Vec<_>>();
    let kind = if question.purpose == Purpose::Folder {
        SelectionKind::Directory
    } else {
        SelectionKind::File
    };
    if selection == 0 || !valid_receipts(&paths, &receipts, kind, question.several) {
        return Answer::Unavailable(
            "SeedDesk did not return the exact selected objects. Choose again.".into(),
        )
        .into();
    }
    if matches!(
        *line.lock().unwrap_or_else(PoisonError::into_inner),
        Line::Withdrawn
    ) {
        return Answer::Cancelled.into();
    }
    let selected = match SelectedFiles::acquire(receipts, filter) {
        Ok(selected) => selected,
        Err(error) => {
            return Answer::Unavailable(format!(
                "The selected objects could not be acquired: {error}"
            ))
            .into()
        }
    };
    if matches!(
        *line.lock().unwrap_or_else(PoisonError::into_inner),
        Line::Withdrawn
    ) {
        return Answer::Cancelled.into();
    }
    let body = serde_json::to_vec(&Acquisition {
        service: SERVICE,
        version: VERSION,
        operation: "acquired",
        key,
        selection,
    })
    .expect("serialize acquisition");
    match ack(&body).and_then(|reply| {
        serde_json::from_slice::<Reply>(&reply).map_err(|error| error.to_string())
    }) {
        Ok(Reply::Acquired {
            version: VERSION,
            selection: acquired,
        }) if acquired == selection => Delivery::selected(Ok(selected)),
        _ => Answer::Unavailable(
            "SeedDesk did not confirm acquisition of the selected objects. Choose again.".into(),
        )
        .into(),
    }
}

pub mod stand_in {
    use std::collections::VecDeque;
    use std::sync::mpsc::{self, Sender};

    use super::{Answer, Asked, Delivery, Question, RefCell, SelectedFiles};

    type Answering = Box<dyn FnMut(&Question) -> Option<Delivery>>;

    thread_local! {
        static ANSWERING: RefCell<Option<Answering>> = const { RefCell::new(None) };
        /// The questions the stand-in left for later, oldest first.
        static WAITING: RefCell<VecDeque<Sender<Delivery>>> = const { RefCell::new(VecDeque::new()) };
    }

    /// Installs a thread-local answer handler until Guard drops.
    /// Returning None leaves the question pending until answer_waiting resolves it.
    #[must_use]
    pub fn answering(mut answer: impl FnMut(&Question) -> Option<Answer> + 'static) -> Guard {
        answering_delivery(move |question| answer(question).map(Delivery::from))
    }

    #[must_use]
    pub fn answering_selected(
        mut answer: impl FnMut(&Question) -> Option<Result<SelectedFiles, Answer>> + 'static,
    ) -> Guard {
        answering_delivery(move |question| answer(question).map(Delivery::selected))
    }

    fn answering_delivery(answer: impl FnMut(&Question) -> Option<Delivery> + 'static) -> Guard {
        let earlier = ANSWERING.with(|answering| answering.replace(Some(Box::new(answer))));
        Guard { earlier }
    }

    /// Answer the oldest question this thread's stand-in left waiting that
    /// its app still waits for, as the person would in File Explorer.
    /// Whether there was one.
    pub fn answer_waiting(answer: Answer) -> bool {
        answer_waiting_delivery(answer.into())
    }

    pub fn answer_waiting_selected(answer: Result<SelectedFiles, Answer>) -> bool {
        answer_waiting_delivery(Delivery::selected(answer))
    }

    fn answer_waiting_delivery(mut answer: Delivery) -> bool {
        WAITING.with(|waiting| {
            let mut waiting = waiting.borrow_mut();
            while let Some(question) = waiting.pop_front() {
                match question.send(answer) {
                    Ok(()) => return true,
                    Err(undelivered) => answer = undelivered.0,
                }
            }
            false
        })
    }

    /// Ends [`answering`] when dropped, putting back whatever answered
    /// before it. A question still waiting is then never answered.
    pub struct Guard {
        earlier: Option<Answering>,
    }

    impl Drop for Guard {
        fn drop(&mut self) {
            let earlier = self.earlier.take();
            ANSWERING.with(|answering| *answering.borrow_mut() = earlier);
            WAITING.with(|waiting| waiting.borrow_mut().clear());
        }
    }

    pub(super) fn asked(question: &Question) -> Option<Asked> {
        let answer = ANSWERING.with(|answering| {
            answering
                .borrow_mut()
                .as_mut()
                .map(|answer| answer(question))
        })?;
        Some(answer.map_or_else(
            || {
                let (sender, receiver) = mpsc::channel();
                WAITING.with(|waiting| waiting.borrow_mut().push_back(sender));
                Asked {
                    answer: None,
                    waiting: Some(receiver),
                    line: None,
                }
            },
            |answer| Asked {
                answer: Some(answer),
                waiting: None,
                line: None,
            },
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decoded(question: &Question) -> serde_json::Value {
        serde_json::from_slice(&request_body(question).unwrap()).unwrap()
    }

    #[test]
    fn a_source_that_finishes_before_launch_still_reserves_refresh_until_bound() {
        let initial = PlaceUpdate {
            place: Place {
                label: "Recent".into(),
                when_empty: "Checking".into(),
                items: Vec::new(),
            },
            status: Some("Checking".into()),
            retry: false,
            busy: true,
            revision: 1,
        };
        let source = PlaceSource::new(initial.clone(), || {});
        let question = Question::new(Purpose::Open).with_place_source(source.clone());
        let mut ready = initial;
        ready.revision = 2;
        ready.busy = false;
        ready.status = None;
        ready.place.items.push(Item {
            id: "latest".into(),
            label: "Latest".into(),
            detail: String::new(),
        });
        source.publish(ready);
        let wire = decoded(&question);
        assert_eq!(
            wire["place_sources"][0]["busy"], true,
            "a chooser that claims before Ready binds must still ask for the latest rows"
        );
        assert_eq!(wire["place_sources"][0]["revision"], 2);
        assert_eq!(source.cached().place.items[0].id, "latest");
    }

    #[test]
    fn a_question_is_sent_as_the_desktop_reads_it() {
        let question = Question::new(Purpose::Save)
            .called("Export picture", "Export")
            .starting_in("/home/someone/Pictures")
            .suggesting("holiday.png")
            .offering(vec![files::Filter::named("PNG pictures", ["png"])])
            .with_place(Place {
                label: "Recent files".to_owned(),
                when_empty: "Nothing opened lately.".to_owned(),
                items: vec![Item {
                    id: "/home/someone/old.png".to_owned(),
                    label: "old.png".to_owned(),
                    detail: "/home/someone".to_owned(),
                }],
            });
        let sent = decoded(&question);
        assert_eq!(sent["service"], "file_question");
        assert_eq!(sent["version"], 1);
        assert_eq!(sent["asking"], "save_file");
        assert_eq!(sent["multiple"], false);
        assert_eq!(sent["title"], "Export picture");
        assert_eq!(sent["accept"], "Export");
        assert_eq!(
            sent["folder"],
            serde_json::json!(b"/home/someone/Pictures".to_vec())
        );
        assert_eq!(sent["name"], "holiday.png");
        assert_eq!(
            sent["filters"],
            serde_json::json!([{"label": "PNG pictures", "rules": [[0, "*.png"], [0, "*.[pP][nN][gG]"]]}]),
            "the plain ending comes first, so a save is given it, and every case still matches"
        );
        assert_eq!(sent["places"][0]["label"], "Recent files");
        assert_eq!(sent["places"][0]["items"][0]["id"], "/home/someone/old.png");
    }

    #[test]
    fn several_files_are_only_ever_asked_of_an_open() {
        assert!(Question::new(Purpose::Open).several().takes_several());
        assert!(!Question::new(Purpose::Save).several().takes_several());
        assert!(!Question::new(Purpose::Folder).several().takes_several());
        assert_eq!(
            decoded(&Question::new(Purpose::Folder))["asking"],
            "open_folder"
        );
    }

    #[test]
    fn a_filter_offering_everything_or_only_folders_is_sent_as_none() {
        let question = Question::new(Purpose::Open).offering(vec![
            files::Filter::everything(),
            files::Filter::only_folders(),
        ]);
        assert_eq!(decoded(&question)["filters"], serde_json::json!([]));
        assert_eq!(decoded(&question)["active_filter"], 0);
    }

    #[test]
    fn every_reply_the_desktop_gives_is_read_back() {
        assert_eq!(
            answer_from(
                br#"{"result":"chosen","version":1,"files":[[47,97]],"replace":[[47,97]],"filter":0}"#
            ),
            Answer::Files {
                files: vec![PathBuf::from("/a")],
                replace: vec![PathBuf::from("/a")],
                filter: 0,
            }
        );
        assert_eq!(
            answer_from(br#"{"result":"chose_item","version":1,"place":1,"id":"note-7"}"#),
            Answer::Item {
                place: 1,
                id: "note-7".to_owned(),
            }
        );
        assert_eq!(
            answer_from(br#"{"result":"cancelled","version":1}"#),
            Answer::Cancelled
        );
        assert_eq!(
            answer_from(br#"{"result":"unavailable","version":1,"reason":"Locked."}"#),
            Answer::Unavailable("Locked.".to_owned())
        );
        assert!(matches!(
            answer_from(br#"{"result":"cancelled","version":2}"#),
            Answer::Unavailable(_)
        ));
        assert!(
            matches!(
                answer_from(
                    br#"{"result":"chosen","version":1,"files":[[97]],"replace":[],"filter":0}"#
                ),
                Answer::Unavailable(_)
            ),
            "a relative path is no answer"
        );
    }

    #[test]
    fn a_stand_in_answers_and_an_answer_is_taken_once() {
        let _answering = stand_in::answering(|question| {
            assert_eq!(question.purpose(), Purpose::Open);
            Some(Answer::Cancelled)
        });
        let mut asked = Question::new(Purpose::Open).ask();
        assert!(asked.waiting());
        assert_eq!(asked.poll(), Some(Answer::Cancelled));
        assert!(!asked.waiting());
        assert_eq!(asked.poll(), None);
    }

    #[test]
    fn a_question_left_waiting_is_answered_later_unless_its_app_stopped_waiting() {
        let _answering = stand_in::answering(|_| None);
        let mut asked = Question::new(Purpose::Save).ask();
        assert_eq!(asked.poll(), None, "the person is still choosing");
        assert!(asked.waiting());
        assert!(stand_in::answer_waiting(Answer::Cancelled));
        assert_eq!(asked.poll(), Some(Answer::Cancelled));
        assert!(
            !stand_in::answer_waiting(Answer::Cancelled),
            "nothing else waits"
        );

        drop(Question::new(Purpose::Open).ask());
        assert!(
            !stand_in::answer_waiting(Answer::Cancelled),
            "a question its app dropped is withdrawn"
        );
    }

    #[test]
    fn whether_a_file_may_be_replaced_is_the_persons_answer() {
        let answer = Answer::Files {
            files: vec![PathBuf::from("/a"), PathBuf::from("/b")],
            replace: vec![PathBuf::from("/b")],
            filter: 0,
        };
        assert_eq!(answer.file(), Some(Path::new("/a")));
        assert!(!answer.may_replace(Path::new("/a")));
        assert!(answer.may_replace(Path::new("/b")));
    }
}
