//! Delegates portal file dialogs to an ordinary File Explorer window so slow I/O never stalls the
//! compositor. Authority stays here: validates requests, issues a single-launch ticket, and
//! bounds/shapes returned paths.

use super::*;

fn ticket() -> String {
    let mut bytes = [0_u8; 16];
    if fs::File::open("/dev/urandom")
        .and_then(|mut random| std::io::Read::read_exact(&mut random, &mut bytes))
        .is_err()
    {
        // Fallback when no random device exists: mixes PID, wall clock, and an atomic counter so
        // tickets stay unique even when the test-harness clock does not advance.
        static MADE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let now = seeddesk_core::clock::wall_since_epoch().as_nanos();
        bytes.copy_from_slice(&now.to_le_bytes());
        for (index, byte) in std::process::id().to_le_bytes().iter().enumerate() {
            bytes[index] ^= *byte;
        }
        let made = MADE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        for (index, byte) in made.to_le_bytes().iter().enumerate() {
            bytes[8 + index] ^= *byte;
        }
    }
    let mut ticket = String::from(FILE_CHOOSER_TICKET_PREFIX);
    for byte in bytes {
        use std::fmt::Write;
        let _ = write!(ticket, "{byte:02x}");
    }
    ticket
}

pub(super) fn bounded_text(text: &str, may_be_empty: bool) -> bool {
    (may_be_empty || !text.is_empty())
        && text.len() <= portal::MAX_FILE_CHOOSER_TEXT_BYTES
        && !text.chars().any(char::is_control)
}

pub(super) fn valid_suggested_name(name: &str) -> bool {
    bounded_text(name, true) && name.len() <= 255 && !name.contains(['/', '\0'])
}

pub(super) fn valid_file_chooser_ticket(ticket: &str) -> bool {
    ticket.len() == FILE_CHOOSER_TICKET_PREFIX.len() + 32
        && ticket.starts_with(FILE_CHOOSER_TICKET_PREFIX)
        && ticket[FILE_CHOOSER_TICKET_PREFIX.len()..]
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit())
}

pub(super) fn valid_file_selection_transfer_id(transfer: &str) -> bool {
    !transfer.is_empty()
        && transfer.len() <= 128
        && transfer
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}

pub(super) fn valid_portal_file_question_handle(handle: &str) -> bool {
    valid_portal_handle(handle, "request")
        && ![
            MUTATOR_SAVE_QUESTION_HANDLE,
            EARLIER_MUTATOR_FOLDER_QUESTION_HANDLE,
            APPLICATION_QUESTION_HANDLE,
            COLOR_PROFILE_QUESTION_HANDLE,
        ]
        .contains(&handle)
}

pub(super) fn valid_policy_file_chooser_request(request: &portal::FileChooserRequest) -> bool {
    if !bounded_text(&request.title, true)
        || !bounded_text(&request.parent_window, true)
        || request.parent_window.len()
            > seeddesk_core::desktop_protocol::MAX_WINDOW_PARENT_HANDLE_BYTES
        || request
            .accept_label
            .as_deref()
            .is_some_and(|label| !bounded_text(label, false))
        || request.filters.len() > portal::MAX_FILE_CHOOSER_FILTERS
        || !crate::portal_documents::open_access::valid_policy_choice_count(request)
    {
        return false;
    }
    let valid_filter = |filter: &portal::FileChooserFilter| {
        bounded_text(&filter.label, false)
            && !filter.rules.is_empty()
            && filter.rules.len() <= portal::MAX_FILE_CHOOSER_FILTER_RULES
            && filter.rules.iter().all(|rule| {
                bounded_text(&rule.pattern, false)
                    && match rule.kind {
                        0 => !rule.pattern.contains('\0'),
                        1 => seeddesk_ui::file_chooser::valid_mime_type_pattern(&rule.pattern),
                        _ => false,
                    }
            })
    };
    if !request.filters.iter().all(valid_filter)
        || request.current_filter.as_ref().is_some_and(|filter| {
            !valid_filter(filter)
                || !request.filters.is_empty() && !request.filters.contains(filter)
        })
    {
        return false;
    }
    let mut choice_ids = BTreeSet::new();
    if request.choices.iter().any(|choice| {
        let mut option_ids = BTreeSet::new();
        !bounded_text(&choice.id, false)
            || !bounded_text(&choice.label, false)
            || !choice_ids.insert(choice.id.as_str())
            || choice.options.len() > portal::MAX_FILE_CHOOSER_CHOICE_OPTIONS
            || choice.options.iter().any(|(id, label)| {
                !bounded_text(id, false)
                    || !bounded_text(label, false)
                    || !option_ids.insert(id.as_str())
            })
            || if choice.options.is_empty() {
                !matches!(choice.selected.as_str(), "true" | "false")
            } else {
                !choice.options.iter().any(|(id, _)| *id == choice.selected)
            }
    }) {
        return false;
    }
    let valid_optional_path =
        |path: Option<&Vec<u8>>| path.is_none_or(|path| path_from_bytes(path).is_some());
    if !valid_optional_path(request.current_folder.as_ref())
        || !valid_optional_path(request.current_file.as_ref())
        || request
            .current_name
            .as_deref()
            .is_some_and(|name| !valid_suggested_name(name))
    {
        return false;
    }
    match &request.kind {
        portal::FileChooserKind::OpenFile { .. } | portal::FileChooserKind::SaveFile => true,
        portal::FileChooserKind::SaveFiles { files } => {
            !files.is_empty()
                && files.len() <= portal::MAX_SAVE_FILE_NAMES
                && files.iter().all(|name| {
                    !name.is_empty()
                        && name.len() <= 255
                        && !name.contains(&0)
                        && !name.contains(&b'/')
                        && name.as_slice() != b"."
                        && name.as_slice() != b".."
                })
        }
    }
}

pub(super) fn path_from_bytes(bytes: &[u8]) -> Option<PathBuf> {
    (!bytes.is_empty() && bytes.len() <= portal::MAX_FILE_CHOOSER_PATH_BYTES && !bytes.contains(&0))
        .then(|| PathBuf::from(std::ffi::OsString::from_vec(bytes.to_vec())))
        .filter(|path| path.is_absolute())
}

pub(super) fn path_bytes(path: &Path) -> Option<Vec<u8>> {
    let bytes = path.as_os_str().as_bytes();
    (!bytes.is_empty()
        && bytes.len() <= portal::MAX_FILE_CHOOSER_PATH_BYTES
        && !bytes.contains(&0)
        && path.is_absolute())
    .then(|| bytes.to_vec())
}

pub(super) fn parent_for_request(
    state: &DesktopState,
    application_id: &str,
    application_instance: DesktopApplicationInstance,
    named: &str,
) -> Result<Option<u64>, portal::Refusal> {
    if named.is_empty() {
        return Ok(None);
    }
    if named.len() > seeddesk_core::desktop_protocol::MAX_WINDOW_PARENT_HANDLE_BYTES
        || !(named.starts_with("wayland:") || named.starts_with("x11:"))
        || named.chars().any(char::is_control)
    {
        return Err(portal::Refusal::InvalidArgument);
    }
    let exports = |window: &DesktopWindow| {
        window
            .external_parent_handles
            .iter()
            .any(|handle| handle == named)
    };
    // Ignore visibility when matching a parent handle: toolkits export toplevels before their first
    // frame and focus may move away; only the authenticated launch owns it.
    if let Some(window) = state.windows.iter().find(|window| {
        exports(window)
            && window.application_id.as_deref() == Some(application_id)
            && window.application_instance == Some(application_instance)
    }) {
        return Ok(Some(window.id));
    }
    if state.windows.iter().any(exports) {
        // The handle is live and belongs to somebody else. Borrowing another
        // application's window is refused rather than quietly ignored.
        return Err(portal::Refusal::InvalidArgument);
    }
    // A handle nothing exports is a stale or unrecognized name. The request is
    // still a request to choose a file, so it is presented without a parent
    // instead of stranding a caller whose export has since been revoked.
    Ok(None)
}

fn initial_directory(request: &portal::FileChooserRequest) -> PathBuf {
    request
        .current_file
        .as_deref()
        .and_then(path_from_bytes)
        .and_then(|path| path.parent().map(Path::to_owned))
        .or_else(|| request.current_folder.as_deref().and_then(path_from_bytes))
        .or_else(|| session_home().map(Path::to_owned))
        .unwrap_or_else(|| PathBuf::from("/"))
}

/// Forbid $HOME (terminal cwd, Python imports) and hidden dirs (shell, autostart, systemd,
/// local/bin) as confined Save targets.
pub(super) fn usable_documents_folder(path: &Path, home: &Path) -> bool {
    use std::path::Component;
    if path.components().any(|component| match component {
        Component::ParentDir => true,
        Component::Normal(part) => part.as_bytes().first() == Some(&b'.'),
        Component::RootDir | Component::CurDir | Component::Prefix(_) => false,
    }) {
        return false;
    }
    !path.components().eq(home.components())
}

/// Confined saves ignore caller folder hints, starting in Documents (or home with no name). Rejects
/// dot/whitespace-leading names (since File Explorer trims via displayed_choice) and refuses hidden
/// SaveFiles entries instead of renaming them, as portal requires exact names.
pub(super) fn confine_save_suggestions(
    request: &mut portal::FileChooserRequest,
    documents: Option<&Path>,
) -> Result<(), portal::Refusal> {
    match &request.kind {
        portal::FileChooserKind::OpenFile { .. } => return Ok(()),
        portal::FileChooserKind::SaveFiles { files } => {
            if files.iter().any(|name| name.first() == Some(&b'.')) {
                return Err(portal::Refusal::InvalidArgument);
            }
        }
        portal::FileChooserKind::SaveFile => {}
    }
    let name = request
        .current_name
        .clone()
        .or_else(|| {
            request
                .current_file
                .as_deref()
                .and_then(path_from_bytes)
                .and_then(|path| path.file_name().and_then(OsStr::to_str).map(str::to_owned))
        })
        // A name taken from `current_file` was checked only as part of a path:
        // it meets the same rule as a suggested name or is not offered, because
        // it is stored below as `current_name`.
        .filter(|name| valid_suggested_name(name))
        // chooser/mod.rs trims leading whitespace before saving, so strip any mix of leading dots
        // and whitespace to prevent hidden files.
        .map(|name| {
            name.trim_start_matches(|c: char| c == '.' || c.is_whitespace())
                .to_owned()
        })
        .filter(|name| !name.is_empty());
    request.current_file = None;
    request.current_folder = documents.map(|folder| folder.as_os_str().as_bytes().to_vec());
    // Without a Documents folder the question opens in the home folder, and
    // a name is never pre-filled there.
    request.current_name = documents.and(name);
    Ok(())
}

/// Resolves the user-dirs.dirs Documents folder below home for confined saves
/// (usable_documents_folder); resolve must follow symlinks and return the real folder or None.
pub(super) fn documents_folder_in(
    home: &Path,
    user_dirs: &str,
    resolve: impl Fn(&Path) -> Option<PathBuf>,
) -> Option<PathBuf> {
    let named = seeddesk_core::base_directories::user_dir_in(home, user_dirs, "XDG_DOCUMENTS_DIR")
        .unwrap_or_else(|| home.join("Documents"));
    let folder = resolve(&named)?;
    if !usable_documents_folder(&folder, home) {
        return None;
    }
    if let Some(real_home) = resolve(home).filter(|real_home| real_home != home) {
        if !usable_documents_folder(&folder, &real_home) {
            return None;
        }
    }
    Some(folder)
}

/// Resolve symlinks off the draw thread; confined Save grants open the folder link-free and fail on
/// symlinked Documents.
#[cfg(not(test))]
fn documents_folder(home: &Path) -> Option<PathBuf> {
    let user_dirs = seeddesk_core::base_directories::Home::Config
        .below(home)
        .join("user-dirs.dirs");
    let text = fs::read_to_string(user_dirs).unwrap_or_default();
    documents_folder_in(home, &text, |path| {
        fs::canonicalize(path).ok().filter(|real| real.is_dir())
    })
}

type DocumentsReader = super::desktop_reader::DesktopReader<(), Option<PathBuf>>;

thread_local! {
    static DOCUMENTS_FOLDER: std::cell::RefCell<(Option<DocumentsReader>, Option<PathBuf>)> =
        const { std::cell::RefCell::new((None, None)) };
}

/// Starts reading the session's Documents folder off the thread that draws.
pub(super) fn adopt_session_documents(home: &Path) {
    #[cfg(not(test))]
    {
        let home = home.to_owned();
        let reader = DocumentsReader::start("documents-folder", move |()| documents_folder(&home));
        if let Some(reader) = &reader {
            reader.request(());
        }
        DOCUMENTS_FOLDER.with(|documents| documents.borrow_mut().0 = reader);
    }
    #[cfg(test)]
    let _ = home;
}

/// The Documents folder a confined program's Save question starts in, as
/// last read. While none is known another read is asked for; the reader's
/// one-place mailbox takes at most one request beside a read under way.
fn confined_save_folder() -> Option<PathBuf> {
    DOCUMENTS_FOLDER.with(|documents| {
        let mut documents = documents.borrow_mut();
        let (reader, cached) = &mut *documents;
        if let Some(answer) = reader.as_ref().and_then(DocumentsReader::answer) {
            *cached = answer;
        }
        if cached.is_none() {
            if let Some(reader) = reader {
                reader.request(());
            }
        }
        cached.clone()
    })
}

#[cfg(test)]
pub(super) fn set_documents_folder_for_test(folder: Option<PathBuf>) {
    DOCUMENTS_FOLDER.with(|documents| documents.borrow_mut().1 = folder);
}

fn chooser_accept_label(chooser: &PortalFileChooser) -> &str {
    chooser
        .request
        .accept_label
        .as_deref()
        .unwrap_or(match chooser.request.kind {
            portal::FileChooserKind::OpenFile {
                directory: true, ..
            } => ui_static("Select"),
            portal::FileChooserKind::OpenFile { .. } => ui_static("Open"),
            portal::FileChooserKind::SaveFile | portal::FileChooserKind::SaveFiles { .. } => {
                ui_static("Save")
            }
        })
}

fn plain_mnemonic_label(label: &str) -> String {
    let mut plain = String::with_capacity(label.len());
    let mut characters = label.chars();
    while let Some(character) = characters.next() {
        if character != '_' {
            plain.push(character);
            continue;
        }
        match characters.next() {
            Some('_') => plain.push('_'),
            Some(marked) => plain.push(marked),
            None => {}
        }
    }
    plain
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Asking {
    OpenFile,
    OpenFolder,
    SaveFile,
    SaveFiles,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
struct ChooserFilter {
    label: String,
    /// Wire format: (0, "*.txt") is a filename pattern and (1, "image/png") is a media type.
    rules: Vec<(u32, String)>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
struct ChooserChoice {
    id: String,
    label: String,
    options: Vec<(String, String)>,
    selected: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ChooserQuestion {
    title: String,
    accept: String,
    asking_line: String,
    asking: Asking,
    multiple: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    selection_receipts: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    confirm_broad_folder: bool,
    /// Real paths of SeedDesk's own places, for confined askers only.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) seeddesk_places: Vec<Vec<u8>>,
    /// Kept places this confined asker already has permission for.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) kept_places: Vec<Vec<u8>>,
    /// The names a set-saving request writes into whatever folder is chosen.
    /// This desktop joins them itself; the window is given them so the person
    /// can be told which of them that folder already holds.
    save_files: Vec<Vec<u8>>,
    folder: Vec<u8>,
    name: String,
    filters: Vec<ChooserFilter>,
    active_filter: usize,
    choices: Vec<ChooserChoice>,
    /// Omit when empty for wire compatibility with older chooser windows.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    places: Vec<FileQuestionPlace>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    place_sources: Vec<FileQuestionPlaceSource>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ChooserServiceCall {
    service: String,
    version: u32,
    ticket: String,
    operation: ChooserOperation,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
enum ChooserOperation {
    Claim,
    RefreshPlaces {
        #[serde(default)]
        reconcile: bool,
    },
    WatchPlaces,
    RetryPlace {
        place: usize,
    },
    Capabilities,
    Begin {
        transfer: String,
        choices: Vec<(String, String)>,
        filter: usize,
    },
    Append {
        transfer: String,
        sequence: usize,
        paths: Vec<Vec<u8>>,
        replacing: Vec<Vec<u8>>,
    },
    Submit {
        transfer: String,
        pages: usize,
    },
    Status {
        transfer: String,
    },
    Choose {
        paths: Vec<Vec<u8>>,
        choices: Vec<(String, String)>,
        filter: usize,
        replacing: Vec<Vec<u8>>,
        #[serde(default)]
        receipts: Vec<FileQuestionReceipt>,
    },
    ConfirmAcquired {
        selection: u64,
        acquisition: u64,
    },
    ChooseItem {
        place: usize,
        id: String,
    },
    Cancel,
}

#[derive(Debug, Serialize)]
#[serde(tag = "result", rename_all = "snake_case")]
enum ChooserServiceReply {
    ConfirmAcquired {
        version: u32,
        selection: u64,
        acquisition: u64,
    },
    Capabilities {
        version: u32,
        paged_selection: bool,
    },
    Acknowledged {
        version: u32,
        transfer: String,
        sequence: usize,
    },
    Pending {
        version: u32,
        transfer: String,
    },
    Asked {
        version: u32,
        question: Box<ChooserQuestion>,
    },
    Accepted {
        version: u32,
    },
    Unavailable {
        version: u32,
        reason: String,
    },
}

fn chooser_reply(request: u64, reply: &ChooserServiceReply) -> DesktopAction {
    let body = serde_json::to_vec(reply).unwrap_or_else(|_| {
        br#"{"result":"unavailable","version":1,"reason":"SeedDesk could not describe that file request."}"#
            .to_vec()
    });
    DesktopAction::AnswerDesktopServiceRequest { request, body }
}

pub(super) fn chooser_unavailable(request: u64, reason: &str) -> DesktopAction {
    chooser_reply(
        request,
        &ChooserServiceReply::Unavailable {
            version: FILE_CHOOSER_SERVICE_VERSION,
            reason: reason.to_owned(),
        },
    )
}

pub(super) fn chooser_accepted(request: u64) -> DesktopAction {
    chooser_reply(
        request,
        &ChooserServiceReply::Accepted {
            version: FILE_CHOOSER_SERVICE_VERSION,
        },
    )
}

/// The question one validated request puts.
pub(super) fn chooser_question(
    state: &DesktopState,
    chooser: &PortalFileChooser,
) -> ChooserQuestion {
    let request = &chooser.request;
    let asking = match request.kind {
        portal::FileChooserKind::OpenFile {
            directory: true, ..
        } => Asking::OpenFolder,
        portal::FileChooserKind::OpenFile { .. } => Asking::OpenFile,
        portal::FileChooserKind::SaveFile => Asking::SaveFile,
        portal::FileChooserKind::SaveFiles { .. } => Asking::SaveFiles,
    };
    let title = if request.title.is_empty() {
        ui_static(match asking {
            Asking::OpenFile => "Open a file",
            Asking::OpenFolder | Asking::SaveFiles => "Choose a folder",
            Asking::SaveFile => "Save as",
        })
        .to_owned()
    } else {
        // The public interface allows a mnemonic in the accept label and in
        // nothing else, so a title keeps every underscore the program wrote.
        request.title.clone()
    };
    let name = request.current_name.clone().unwrap_or_else(|| {
        request
            .current_file
            .as_deref()
            .and_then(path_from_bytes)
            .and_then(|path| path.file_name().and_then(OsStr::to_str).map(str::to_owned))
            .unwrap_or_default()
    });
    let (seeddesk_places, kept_places) = match chooser.origin.confined_application.as_deref() {
        Some(confined) => (
            cached_protected_real_paths(),
            kept_places_for_confined(state, confined),
        ),
        None => (Vec::new(), Vec::new()),
    };
    ChooserQuestion {
        title,
        accept: plain_mnemonic_label(chooser_accept_label(chooser)),
        asking_line: match chooser.asker {
            FileQuestionAsker::Portal => portal_origin_line(&chooser.origin),
            // The Mutator asks over its own authenticated service rather than
            // through a relaying helper, so there is no other program to name.
            FileQuestionAsker::Mutator => ui_static("Asked for by Mutator.").to_owned(),
            FileQuestionAsker::DisplayColor => {
                ui_static("Asked for by Display Settings.").to_owned()
            }
            // An application asks over the same relay, which authenticated it
            // by the launch it is, so it is named as the catalog names it.
            FileQuestionAsker::Application => application_asking_line(&chooser.application_id),
        },
        asking,
        multiple: matches!(
            request.kind,
            portal::FileChooserKind::OpenFile { multiple: true, .. }
        ),
        selection_receipts: chooser.selection_receipts,
        confirm_broad_folder: matches!(
            request.kind,
            portal::FileChooserKind::OpenFile {
                directory: true,
                ..
            }
        ) && chooser.origin.confined_application.is_some(),
        seeddesk_places,
        kept_places,
        save_files: match &request.kind {
            portal::FileChooserKind::SaveFiles { files } => files.clone(),
            _ => Vec::new(),
        },
        folder: chooser.directory.clone(),
        name,
        // A program may name the kind of file it wants without offering any
        // choice between kinds. That is still the filter the listing is shown
        // through, so it is the one filter offered rather than none.
        filters: request
            .filters
            .iter()
            .chain(
                request
                    .current_filter
                    .iter()
                    .filter(|_| request.filters.is_empty()),
            )
            .map(|filter| ChooserFilter {
                label: filter.label.clone(),
                rules: filter
                    .rules
                    .iter()
                    .map(|rule| (rule.kind, rule.pattern.clone()))
                    .collect(),
            })
            .collect(),
        active_filter: request
            .current_filter
            .as_ref()
            .and_then(|current| request.filters.iter().position(|filter| filter == current))
            .unwrap_or(0),
        choices: request
            .choices
            .iter()
            .map(|choice| ChooserChoice {
                id: choice.id.clone(),
                label: choice.label.clone(),
                options: choice.options.clone(),
                selected: choice.selected.clone(),
            })
            .collect(),
        places: chooser.places.clone(),
        place_sources: chooser.place_sources.clone(),
    }
}

fn application_asking_line(application_id: &str) -> String {
    catalog_applications()
        .iter()
        .find(|application| application.id == application_id)
        .map_or_else(
            || ui_static("Asked for by an app on this desktop.").to_owned(),
            |application| {
                super::locale_settings::ui_format(
                    "Asked for by {application}.",
                    &[("application", &application.title)],
                )
            },
        )
}

pub(super) struct FileChooserStart {
    pub(super) broker_request: u64,
    pub(super) request_handle: String,
    pub(super) application_id: String,
    pub(super) application_instance: DesktopApplicationInstance,
    pub(super) origin: DesktopServiceOrigin,
    pub(super) request: portal::FileChooserRequest,
    pub(super) asker: FileQuestionAsker,
    pub(super) places: Vec<FileQuestionPlace>,
}

/// Prepares a chooser request and its launch atomically: nothing is stored or launched unless both
/// succeed, preventing orphaned requests.
pub(super) fn begin_portal_file_chooser(
    state: &DesktopState,
    start: FileChooserStart,
) -> Result<(PortalFileChooser, DesktopAction), portal::Refusal> {
    let parent = file_question_parent(
        state,
        &start.application_id,
        start.application_instance,
        &start.request,
        start.asker,
    )?;
    begin_portal_file_chooser_at(state, start, parent)
}

pub(super) fn file_question_parent(
    state: &DesktopState,
    application_id: &str,
    application_instance: DesktopApplicationInstance,
    request: &portal::FileChooserRequest,
    asker: FileQuestionAsker,
) -> Result<Option<u64>, portal::Refusal> {
    match asker {
        FileQuestionAsker::Application => Ok(asking_application_window(
            state,
            application_id,
            application_instance,
        )),
        FileQuestionAsker::DisplayColor => Ok(None),
        FileQuestionAsker::Portal | FileQuestionAsker::Mutator => parent_for_request(
            state,
            application_id,
            application_instance,
            &request.parent_window,
        ),
    }
}

pub(super) fn begin_portal_file_chooser_at(
    state: &DesktopState,
    start: FileChooserStart,
    parent_window: Option<u64>,
) -> Result<(PortalFileChooser, DesktopAction), portal::Refusal> {
    let FileChooserStart {
        broker_request,
        request_handle,
        application_id,
        application_instance,
        origin,
        mut request,
        asker,
        places,
    } = start;
    if origin.confined_application.is_some() {
        confine_save_suggestions(&mut request, confined_save_folder().as_deref())?;
    }
    let directory = initial_directory(&request);
    let chooser = PortalFileChooser {
        broker_request,
        places_watcher: None,
        places_reconcile: false,
        request_handle,
        application_id,
        application_instance,
        origin,
        parent_window,
        request,
        directory: path_bytes(&directory).ok_or(portal::Refusal::InvalidArgument)?,
        ticket: ticket(),
        window: None,
        claim_wait_micros: FILE_CHOOSER_CLAIM_MICROS,
        claim_measured_micros: Some(file_question_now_micros()),
        asker,
        places,
        place_source_key: String::new(),
        selection_receipts: false,
        acquiring: None,
        confirming: None,
        place_sources: Vec::new(),
        paged_selection: false,
        transfer: None,
        selection_waiter: false,
        pick_check: None,
    };
    // The whole question crosses the relay in one bounded message. A request
    // whose filters and choices do not fit in it is refused here rather than
    // answered with a question missing half of what was asked.
    validate_file_chooser_question(state, &chooser)?;
    let launch = launch_portal_file_chooser(state, &chooser, &directory)?;
    Ok((chooser, launch))
}

pub(super) fn validate_file_chooser_question(
    state: &DesktopState,
    chooser: &PortalFileChooser,
) -> Result<(), portal::Refusal> {
    let encoded = serde_json::to_vec(&ChooserServiceReply::Asked {
        version: FILE_CHOOSER_SERVICE_VERSION,
        question: Box::new(chooser_question(state, chooser)),
    })
    .map_err(|_| portal::Refusal::InvalidArgument)?;
    if encoded.len() > seeddesk_core::desktop_protocol::MAX_DESKTOP_SERVICE_MESSAGE_BYTES {
        return Err(portal::Refusal::Limit);
    }
    Ok(())
}

/// The window of the asking application's launch a question stands over: the
/// one with the keyboard when it has it, otherwise the one shown last.
fn asking_application_window(
    state: &DesktopState,
    application_id: &str,
    application_instance: DesktopApplicationInstance,
) -> Option<u64> {
    let mine = |window: &&DesktopWindow| {
        window.application_id.as_deref() == Some(application_id)
            && window.application_instance == Some(application_instance)
    };
    state
        .windows
        .iter()
        .filter(mine)
        .find(|window| state.focused_window == Some(window.id))
        .or_else(|| state.windows.iter().rfind(mine))
        .map(|window| window.id)
}

fn launch_portal_file_chooser(
    state: &DesktopState,
    chooser: &PortalFileChooser,
    directory: &Path,
) -> Result<DesktopAction, portal::Refusal> {
    let applications = catalog_applications();
    let application = applications
        .iter()
        .find(|application| application.id == FILE_EXPLORER_APPLICATION_ID && application.open_path)
        .ok_or(portal::Refusal::Unsupported)?;
    let parameters = BTreeMap::from([
        (
            REPOSITORY_APP_OPEN_PATH_PARAMETER.to_owned(),
            path_bytes(directory).ok_or(portal::Refusal::InvalidArgument)?,
        ),
        (
            DESKTOP_REQUEST_PARAMETER.to_owned(),
            chooser.ticket.clone().into_bytes(),
        ),
    ]);
    let spec = repository_program_spec(application);
    validate_launch_parameters(&spec, &parameters).map_err(|_| portal::Refusal::InvalidArgument)?;
    let rectangle =
        file_chooser_placement(state, chooser.parent_window).ok_or(portal::Refusal::SourceGone)?;
    if chooser.asker == FileQuestionAsker::DisplayColor {
        return Ok(launch_application(
            &application.id,
            rectangle,
            LaunchSize::Desktop,
            parameters,
        ));
    }
    Ok(launch_application_from_service(
        &application.id,
        rectangle,
        LaunchSize::Desktop,
        parameters,
        chooser.broker_request,
    ))
}

/// Places the chooser over the asking parent window if present, otherwise at the pointer like other
/// unparented launches.
fn file_chooser_placement(state: &DesktopState, parent: Option<u64>) -> Option<Rect> {
    let parent = parent
        .and_then(|id| state.windows.iter().find(|window| window.id == id))
        .map(|window| window.rectangle);
    let Some(parent) = parent else {
        return application_placement(
            state.pointer,
            &sized_outputs(state),
            FILE_CHOOSER_WINDOW_WIDTH,
            FILE_CHOOSER_WINDOW_HEIGHT,
        );
    };
    let middle = rectangle_middle(parent);
    let outputs = sized_outputs(state);
    let area = outputs
        .iter()
        .copied()
        .find(|output| output.rectangle.contains(middle))
        .or_else(|| outputs.first().copied())
        .map(work_area)?;
    Some(centered_on_point(
        area,
        middle,
        FILE_CHOOSER_WINDOW_WIDTH,
        FILE_CHOOSER_WINDOW_HEIGHT,
    ))
}

pub(super) fn handle_file_chooser_service_request(
    state: &mut DesktopState,
    request: u64,
    application_instance: DesktopApplicationInstance,
    body: Vec<u8>,
    descriptor: bool,
) -> DesktopAction {
    let Ok(call) = serde_json::from_slice::<ChooserServiceCall>(&body) else {
        return chooser_unavailable(request, "SeedDesk did not understand that file request.");
    };
    if descriptor
        || call.service != FILE_CHOOSER_SERVICE
        || call.version != FILE_CHOOSER_SERVICE_VERSION
    {
        return chooser_unavailable(
            request,
            "This SeedDesk answers file requests differently than that window expects.",
        );
    }
    let mut generation = owned_generation_state(state);
    let waiting = generation
        .portal_file_chooser
        .as_ref()
        .is_some_and(|chooser| chooser.ticket == call.ticket);
    if !waiting {
        let accepted = match &call.operation {
            ChooserOperation::Status { transfer } | ChooserOperation::Submit { transfer, .. } => {
                generation
                    .portal_file_selection_receipts
                    .iter()
                    .any(|receipt| {
                        receipt.ticket == call.ticket
                            && receipt.window == application_instance
                            && receipt.transfer == *transfer
                    })
            }
            _ => false,
        };
        if accepted {
            return chooser_accepted(request);
        }
        return chooser_unavailable(request, "That file request is no longer waiting.");
    }
    if !matches!(call.operation, ChooserOperation::Claim)
        && generation
            .portal_file_chooser
            .as_ref()
            .and_then(|c| c.window)
            != Some(application_instance)
    {
        return chooser_unavailable(request, "That file request belongs to another window.");
    }
    match call.operation {
        ChooserOperation::WatchPlaces => {
            let chooser = generation
                .portal_file_chooser
                .as_mut()
                .expect("validated chooser ticket");
            if chooser.window != Some(application_instance) {
                return chooser_unavailable(
                    request,
                    "That file request belongs to another window.",
                );
            }
            let previous = chooser.places_watcher.replace(request);
            let notification = places_notification(state, chooser).expect("installed watcher");
            write_generation_state(state, generation);
            desktop_actions(
                previous
                    .filter(|previous| *previous != request)
                    .map(|previous| {
                        chooser_unavailable(previous, "This file-list watch was replaced.")
                    })
                    .into_iter()
                    .chain([notification]),
            )
        }
        ChooserOperation::RefreshPlaces { .. } | ChooserOperation::RetryPlace { .. } => {
            let chooser = generation
                .portal_file_chooser
                .as_mut()
                .expect("validated chooser ticket");
            if chooser.window != Some(application_instance) {
                return chooser_unavailable(
                    request,
                    "That file request belongs to another window.",
                );
            }
            if let ChooserOperation::RetryPlace { place } = call.operation {
                let Some(source) = chooser
                    .place_sources
                    .iter_mut()
                    .find(|source| source.place == place && source.retry && !source.busy)
                else {
                    return chooser_unavailable(request, "That list cannot be retried now.");
                };
                source.busy = true;
                source.retry = false;
                let notification = DesktopAction::SendDesktopServiceEvent {
                    request: chooser.broker_request,
                    body: serde_json::to_vec(&FileQuestionServiceReply::RetryPlace {
                        version: FILE_QUESTION_SERVICE_VERSION,
                        place,
                    })
                    .expect("serialize retry"),
                };
                let places = places_notification(state, chooser);
                write_generation_state(state, generation);
                return desktop_actions(
                    [notification, chooser_accepted(request)]
                        .into_iter()
                        .chain(places),
                );
            }
            let reply = chooser_reply(
                request,
                &ChooserServiceReply::Asked {
                    version: FILE_CHOOSER_SERVICE_VERSION,
                    question: Box::new(chooser_question(state, chooser)),
                },
            );
            let reconcile = chooser.places_reconcile
                || matches!(
                    call.operation,
                    ChooserOperation::RefreshPlaces { reconcile: true }
                );
            if reconcile {
                chooser.places_reconcile = false;
                let notification = DesktopAction::SendDesktopServiceEvent {
                    request: chooser.broker_request,
                    body: serde_json::to_vec(&FileQuestionServiceReply::Ready {
                        version: FILE_QUESTION_SERVICE_VERSION,
                    })
                    .expect("serialize source reconciliation"),
                };
                write_generation_state(state, generation);
                desktop_actions([notification, reply])
            } else {
                reply
            }
        }
        operation @ (ChooserOperation::Capabilities
        | ChooserOperation::Begin { .. }
        | ChooserOperation::Append { .. }
        | ChooserOperation::Submit { .. }
        | ChooserOperation::Status { .. }) => {
            let action = selection_operation(&mut generation, request, operation);
            write_generation_state(state, generation);
            action
        }
        ChooserOperation::Claim => {
            let chooser = generation
                .portal_file_chooser
                .as_mut()
                .expect("the ticket matched a pending request");
            // One window puts one question. A second claim is another process
            // presenting a ticket it was never given, or the same window
            // asking twice; either way the question already has its window.
            if chooser
                .window
                .is_some_and(|window| window != application_instance)
            {
                return chooser_unavailable(request, "That file request already has a window.");
            }
            chooser.window = Some(application_instance);
            chooser.claim_wait_micros = 0;
            let question = chooser_question(state, chooser);
            write_generation_state(state, generation);
            chooser_reply(
                request,
                &ChooserServiceReply::Asked {
                    version: FILE_CHOOSER_SERVICE_VERSION,
                    question: Box::new(question),
                },
            )
        }
        ChooserOperation::Cancel => {
            let chooser = generation
                .portal_file_chooser
                .as_ref()
                .expect("the ticket matched a pending request");
            if chooser.window != Some(application_instance) {
                return chooser_unavailable(
                    request,
                    "That file request belongs to another window.",
                );
            }
            let chooser = generation
                .portal_file_chooser
                .take()
                .expect("the ticket matched");
            let unanswered = retire_file_question(chooser, portal::Refusal::Cancelled);
            write_generation_state(state, generation);
            desktop_actions([unanswered, chooser_accepted(request)])
        }
        ChooserOperation::Choose {
            paths,
            choices,
            filter,
            replacing,
            receipts,
        } => {
            let chooser = generation
                .portal_file_chooser
                .as_ref()
                .expect("the ticket matched a pending request");
            if chooser.window != Some(application_instance) {
                return chooser_unavailable(
                    request,
                    "That file request belongs to another window.",
                );
            }
            if chooser.acquiring.is_some()
                || chooser.pick_check.is_some()
                || !valid_selection_receipts(chooser, &paths, &receipts)
            {
                return chooser_unavailable(
                    request,
                    "The selected-object receipts do not match this question.",
                );
            }
            let Some(selection) = chosen_selection(chooser, &paths, &choices, filter, &replacing)
            else {
                return chooser_unavailable(
                    request,
                    "SeedDesk could not use what that window chose.",
                );
            };
            if chooser.asker == FileQuestionAsker::Portal
                && portal::encode_policy_reply(portal::PolicyReply::FilesChosen {
                    selection: selection.clone(),
                })
                .map_or(true, |body| body.len() > 64 * 1024)
            {
                return chooser_unavailable(request, "This selection is too large to hand to the program in one answer. Choose fewer files and try again.");
            }
            // A confined program is handed only what the person saw: its
            // pick is walked first (`chooser_walk`), and only then handed on.
            let confined = chooser.origin.confined_application.is_some();
            if confined {
                return check_confined_choice(state, generation, request, selection, receipts);
            }
            if chooser.selection_receipts {
                let action = hand_on_selected(&mut generation, request, selection, receipts);
                write_generation_state(state, generation);
                return action;
            }
            let chooser = generation
                .portal_file_chooser
                .take()
                .expect("the ticket matched a pending request");
            let answer = match chooser.asker {
                FileQuestionAsker::Portal | FileQuestionAsker::Application => {
                    let filter = application_question_filter(&chooser, &selection);
                    deliver_chosen_files(
                        &mut generation,
                        ChosenFilesAsker::of(chooser, filter),
                        selection,
                    )
                }
                // The Mutator keeps no portal session, so nothing waits to be
                // completed.
                FileQuestionAsker::Mutator => mutator_question_chosen(&chooser, selection),
                FileQuestionAsker::DisplayColor => {
                    start_color_profile_import(state, &mut generation, &selection.paths);
                    DesktopAction::None
                }
            };
            write_generation_state(state, generation);
            desktop_actions([answer, chooser_accepted(request)])
        }
        ChooserOperation::ConfirmAcquired {
            selection,
            acquisition,
        } => {
            let chooser = generation
                .portal_file_chooser
                .as_ref()
                .expect("authenticated question");
            if !chooser.selection_receipts
                || chooser.acquiring != Some(selection)
                || chooser.confirming != Some(acquisition)
                || acquisition == 0
            {
                return chooser_unavailable(
                    request,
                    "That selected-object confirmation is no longer waiting.",
                );
            }
            let chooser = generation
                .portal_file_chooser
                .take()
                .expect("matching producer confirmation");
            write_generation_state(state, generation);
            let acquired = FileQuestionServiceReply::Acquired {
                version: FILE_QUESTION_SERVICE_VERSION,
                selection,
            };
            let mut actions = vec![
                file_question_reply(acquisition, &acquired),
                file_question_reply(chooser.broker_request, &acquired),
                chooser_accepted(selection),
                chooser_accepted(request),
            ];
            if let Some(watcher) = chooser.places_watcher {
                actions.push(chooser_unavailable(
                    watcher,
                    "This file question was answered.",
                ));
            }
            desktop_actions(actions)
        }
        ChooserOperation::ChooseItem { place, id } => {
            let chooser = generation
                .portal_file_chooser
                .as_ref()
                .expect("the ticket matched a pending request");
            if chooser.window != Some(application_instance) {
                return chooser_unavailable(
                    request,
                    "That file request belongs to another window.",
                );
            }
            // Only an item the asking application offered is an answer, and
            // only to the application that offered it.
            let offered = !chooser.selection_receipts
                && chooser.asker == FileQuestionAsker::Application
                && chooser
                    .places
                    .get(place)
                    .is_some_and(|offered| offered.items.iter().any(|item| item.id == id));
            if !offered {
                return chooser_unavailable(
                    request,
                    "SeedDesk could not use what that window chose.",
                );
            }
            let chooser = generation
                .portal_file_chooser
                .take()
                .expect("the ticket matched a pending request");
            let answer = file_question_reply(
                chooser.broker_request,
                &FileQuestionServiceReply::ChoseItem {
                    version: FILE_QUESTION_SERVICE_VERSION,
                    place,
                    id,
                },
            );
            write_generation_state(state, generation);
            desktop_actions([answer, chooser_accepted(request)])
        }
    }
}

pub(super) struct ChosenFilesAsker {
    pub(super) asker: FileQuestionAsker,
    pub(super) broker_request: u64,
    pub(super) request_handle: String,
    pub(super) application_id: String,
    pub(super) application_instance: DesktopApplicationInstance,
    pub(super) filter: usize,
}

impl ChosenFilesAsker {
    fn of(chooser: PortalFileChooser, filter: usize) -> Self {
        Self {
            asker: chooser.asker,
            broker_request: chooser.broker_request,
            request_handle: chooser.request_handle,
            application_id: chooser.application_id,
            application_instance: chooser.application_instance,
            filter,
        }
    }
}

/// Re-check size after walking confined picks, since resolved real paths may be longer.
pub(super) fn chosen_files_fit(
    asker: FileQuestionAsker,
    selection: &portal::FileChooserSelection,
) -> Result<(), &'static str> {
    const TOO_LARGE: &str = "This selection is too large to hand to the program in one answer. Choose fewer files and try again.";
    let fits = match asker {
        FileQuestionAsker::Portal => {
            portal::encode_policy_reply(portal::PolicyReply::FilesChosen {
                selection: selection.clone(),
            })
            .is_ok_and(|body| body.len() <= 64 * 1024)
        }
        _ => serde_json::to_vec(&FileQuestionServiceReply::Chosen {
            version: FILE_QUESTION_SERVICE_VERSION,
            files: selection.paths.clone(),
            replace: selection.overwrite_approved.clone(),
            filter: 0,
        })
        .is_ok_and(|body| {
            body.len() <= seeddesk_core::desktop_protocol::MAX_DESKTOP_SERVICE_MESSAGE_BYTES
        }),
    };
    if fits {
        Ok(())
    } else {
        Err(TOO_LARGE)
    }
}

pub(super) fn deliver_chosen_files(
    generation: &mut GenerationState,
    to: ChosenFilesAsker,
    selection: portal::FileChooserSelection,
) -> DesktopAction {
    match to.asker {
        FileQuestionAsker::Portal => {
            generation
                .portal_file_completions
                .push(PortalFileCompletion {
                    request_handle: to.request_handle,
                    application_id: to.application_id,
                    application_instance: to.application_instance,
                });
            portal_reply(
                to.broker_request,
                portal::PolicyReply::FilesChosen { selection },
            )
        }
        FileQuestionAsker::Application => file_question_reply(
            to.broker_request,
            &FileQuestionServiceReply::Chosen {
                version: FILE_QUESTION_SERVICE_VERSION,
                files: selection.paths,
                replace: selection.overwrite_approved,
                filter: to.filter,
            },
        ),
        FileQuestionAsker::Mutator | FileQuestionAsker::DisplayColor => {
            unreachable!("only portal callers and applications are handed chosen files here")
        }
    }
}

/// Hands an Open with receipts on to the consumer that opens the objects,
/// and holds the window's `Choose` until the consumer confirms.
pub(super) fn hand_on_selected(
    generation: &mut GenerationState,
    window_request: u64,
    selection: portal::FileChooserSelection,
    receipts: Vec<FileQuestionReceipt>,
) -> DesktopAction {
    let chooser = generation
        .portal_file_chooser
        .as_mut()
        .expect("pending chooser");
    let filter = application_question_filter(chooser, &selection);
    let reply = FileQuestionServiceReply::Selected {
        version: FILE_QUESTION_SERVICE_VERSION,
        selection: window_request,
        files: selection.paths,
        filter,
        receipts,
    };
    let body = serde_json::to_vec(&reply).expect("serialize selected objects");
    if body.len() > seeddesk_core::desktop_protocol::MAX_DESKTOP_SERVICE_MESSAGE_BYTES {
        return chooser_unavailable(
            window_request,
            "The selected-object answer exceeds the private chooser relay message limit.",
        );
    }
    chooser.acquiring = Some(window_request);
    DesktopAction::SendDesktopServiceEvent {
        request: chooser.broker_request,
        body,
    }
}

/// Walks a confined pick before delivery: the receipts route holds the window's Choose open until
/// done, while the direct route answers and closes the window immediately, freeing the slot and
/// queueing the reply until the walk ends.
fn check_confined_choice(
    state: &mut DesktopState,
    mut generation: GenerationState,
    request: u64,
    selection: portal::FileChooserSelection,
    receipts: Vec<FileQuestionReceipt>,
) -> DesktopAction {
    if chooser_checks_standing(&generation) >= MAX_CHOOSER_CHECKS {
        return chooser_unavailable(request, CHECKS_FULL);
    }
    let chooser = generation
        .portal_file_chooser
        .as_ref()
        .expect("the ticket matched a pending request");
    let Some(places) = walk_places(&chooser.request.kind, &selection.paths) else {
        return chooser_unavailable(request, "SeedDesk could not use what that window chose.");
    };
    let Some(walk) = start_walk(places) else {
        return chooser_unavailable(request, CHECKS_FULL);
    };
    if chooser.selection_receipts {
        generation
            .portal_file_chooser
            .as_mut()
            .expect("the ticket matched a pending request")
            .pick_check = Some(PickCheck {
            walk,
            receipts: Some(Box::new(ReceiptsPick {
                window_request: request,
                selection,
                receipts,
            })),
            links: Vec::new(),
            write: false,
            own_files_more: 0,
            own_files_strongest: None,
        });
        write_generation_state(state, generation);
        return DesktopAction::None;
    }
    let chooser = generation
        .portal_file_chooser
        .take()
        .expect("the ticket matched a pending request");
    let filter = application_question_filter(&chooser, &selection);
    generation.portal_questions.push(WaitingPortalQuestion {
        broker_request: chooser.broker_request,
        application_id: chooser.application_id,
        application_instance: chooser.application_instance,
        origin: chooser.origin,
        parent: None,
        kind: WaitingQuestionKind::Held {
            answer: Box::new(HeldAnswer {
                request_handle: chooser.request_handle,
                asker: chooser.asker,
                kind: chooser.request.kind,
                selection,
                filter,
                walk,
                phase: HeldPhase::Walking,
            }),
        },
    });
    write_generation_state(state, generation);
    chooser_accepted(request)
}

/// Do not stat paths here (network folders block the draw thread); existence is settled when
/// opening.
pub(super) fn chosen_selection(
    chooser: &PortalFileChooser,
    paths: &[Vec<u8>],
    choices: &[(String, String)],
    filter: usize,
    replacing: &[Vec<u8>],
) -> Option<portal::FileChooserSelection> {
    if paths.is_empty() || paths.iter().any(|path| path_from_bytes(path).is_none()) {
        return None;
    }
    let paths = match &chooser.request.kind {
        portal::FileChooserKind::OpenFile { multiple, .. } => {
            if !multiple && paths.len() != 1 {
                return None;
            }
            paths.to_vec()
        }
        portal::FileChooserKind::SaveFile => {
            if paths.len() != 1 {
                return None;
            }
            paths.to_vec()
        }
        // The window answers the folder; the names were the asking program's
        // and stay this desktop's to join, so a window cannot rename them.
        portal::FileChooserKind::SaveFiles { files } => {
            if paths.len() != 1 {
                return None;
            }
            let folder = path_from_bytes(&paths[0])?;
            files
                .iter()
                .map(|name| path_bytes(&folder.join(OsStr::from_bytes(name))))
                .collect::<Option<Vec<_>>>()?
        }
    };
    // Only a save can approve replacing something, and only a destination it
    // is actually about to write.
    let overwrite_approved = if replacing.is_empty() {
        Vec::new()
    } else if matches!(
        chooser.request.kind,
        portal::FileChooserKind::OpenFile { .. }
    ) || replacing.iter().any(|path| !paths.contains(path))
    {
        return None;
    } else {
        let mut approved = replacing.to_vec();
        approved.dedup();
        if approved.len() != replacing.len() {
            return None;
        }
        approved
    };
    let selected_choices = chooser
        .request
        .choices
        .iter()
        .map(|choice| {
            let answered = choices
                .iter()
                .find(|(id, _)| *id == choice.id)
                .map(|(_, value)| value.as_str())
                .filter(|value| {
                    if choice.options.is_empty() {
                        matches!(*value, "true" | "false")
                    } else {
                        choice.options.iter().any(|(id, _)| id == value)
                    }
                });
            (
                choice.id.clone(),
                answered.unwrap_or(choice.selected.as_str()).to_owned(),
            )
        })
        .collect();
    let current_filter = chooser
        .request
        .filters
        .get(filter)
        .cloned()
        .or_else(|| chooser.request.current_filter.clone());
    Some(portal::FileChooserSelection {
        paths,
        choices: selected_choices,
        current_filter,
        overwrite_approved,
    })
}

/// Mutator conversation-backup save service: shares the File Explorer window, ticket auth, and
/// single-pending-question slot used by portal Save as.
pub(super) const SAVE_FILE_SERVICE: &str = "save_file";
pub(super) const SAVE_FILE_SERVICE_VERSION: u32 = 1;

/// The request handle the Mutator's question is kept under. It names no
/// portal session; it is only the key every pending question is held by, and
/// one question stands at a time.
pub(super) const MUTATOR_SAVE_QUESTION_HANDLE: &str =
    "/org/freedesktop/portal/desktop/request/mutator/save_file";

/// Legacy folder-only Mutator handle preserved across desktop reloads so an open pre-upgrade
/// question can still be held and retired, or answered with EARLIER_QUESTION_CHOSEN.
pub(super) const EARLIER_MUTATOR_FOLDER_QUESTION_HANDLE: &str =
    "/org/freedesktop/portal/desktop/request/mutator/choose_folder";

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SaveFileServiceRequest {
    pub(super) service: String,
    pub(super) version: u32,
    pub(super) title: String,
    pub(super) accept: String,
    /// Exact absolute path bytes of the folder the window opens in; empty
    /// opens it in the home folder.
    pub(super) folder: Vec<u8>,
    pub(super) name: String,
    /// The kinds of file the window offers, the first shown first. A name
    /// typed without one of a kind's extensions is given that kind's.
    pub(super) filters: Vec<SaveFileFilter>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SaveFileFilter {
    pub(super) label: String,
    /// Filename patterns such as `*.zip`.
    pub(super) patterns: Vec<String>,
}

#[derive(Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(tag = "result", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum SaveFileServiceReply {
    /// Exact absolute path bytes of the file the person chose to save as.
    /// `replace` says the person was told a file of that name is already
    /// there and agreed to replace it; without it nothing may be replaced.
    Chosen {
        version: u32,
        file: Vec<u8>,
        replace: bool,
    },
    Cancelled {
        version: u32,
    },
    Unavailable {
        version: u32,
        reason: String,
    },
}

pub(super) fn save_file_reply(request: u64, reply: SaveFileServiceReply) -> DesktopAction {
    json_service_reply(request, reply)
}

fn save_file_unavailable(request: u64, reason: &str) -> DesktopAction {
    save_file_reply(
        request,
        SaveFileServiceReply::Unavailable {
            version: SAVE_FILE_SERVICE_VERSION,
            reason: reason.to_owned(),
        },
    )
}

const INVALID_SAVE_QUESTION: &str =
    "Mutator sent an invalid save question. Close and reopen Mutator, then try again.";
pub(super) const ANOTHER_QUESTION_OPEN: &str =
    "Another question is already open on the desktop. Answer or close it, then try again.";
/// What a folder chosen in a question an earlier desktop put answers. That
/// Mutator reads this the way it reads every refusal, and the Mutator that
/// came with this desktop asks for a file instead.
pub(super) const EARLIER_QUESTION_CHOSEN: &str =
    "SeedDesk was updated while you were choosing. Nothing was saved; export again.";

fn mutator_question_chosen(
    chooser: &PortalFileChooser,
    selection: portal::FileChooserSelection,
) -> DesktopAction {
    if chooser.request.kind != portal::FileChooserKind::SaveFile {
        return save_file_unavailable(chooser.broker_request, EARLIER_QUESTION_CHOSEN);
    }
    // A save has exactly one answer, which `chosen_selection` has already held
    // to that, and may replace only what it answers.
    let file = selection.paths.into_iter().next().unwrap_or_default();
    let replace = selection.overwrite_approved.contains(&file);
    save_file_reply(
        chooser.broker_request,
        SaveFileServiceReply::Chosen {
            version: SAVE_FILE_SERVICE_VERSION,
            file,
            replace,
        },
    )
}

pub(super) fn file_question_refused(
    asker: FileQuestionAsker,
    request: u64,
    reason: portal::Refusal,
) -> DesktopAction {
    match asker {
        FileQuestionAsker::DisplayColor => DesktopAction::None,
        FileQuestionAsker::Portal => portal_refusal(request, reason),
        FileQuestionAsker::Mutator => match reason {
            portal::Refusal::Cancelled => save_file_reply(
                request,
                SaveFileServiceReply::Cancelled {
                    version: SAVE_FILE_SERVICE_VERSION,
                },
            ),
            portal::Refusal::Locked => save_file_unavailable(
                request,
                "The desktop is locked. Unlock it, then try again.",
            ),
            portal::Refusal::Limit => save_file_unavailable(request, ANOTHER_QUESTION_OPEN),
            portal::Refusal::Unsupported => save_file_unavailable(
                request,
                "SeedDesk's File Explorer is not available to choose where to save. Restore File Explorer, then try again.",
            ),
            portal::Refusal::SourceGone => save_file_unavailable(
                request,
                "SeedDesk could not place File Explorer because no display is available. Reconnect a display, then try again.",
            ),
            portal::Refusal::Transport => save_file_unavailable(
                request,
                "File Explorer did not open to choose where to save. Try again.",
            ),
            portal::Refusal::InvalidArgument | portal::Refusal::InvalidState => {
                save_file_unavailable(request, INVALID_SAVE_QUESTION)
            }
        },
        FileQuestionAsker::Application => match reason {
            portal::Refusal::Cancelled => file_question_reply(
                request,
                &FileQuestionServiceReply::Cancelled {
                    version: FILE_QUESTION_SERVICE_VERSION,
                },
            ),
            portal::Refusal::Locked => file_question_unavailable(
                request,
                "The desktop is locked. Unlock it, then try again.",
            ),
            portal::Refusal::Limit => file_question_unavailable(request, ANOTHER_QUESTION_OPEN),
            portal::Refusal::Unsupported => file_question_unavailable(
                request,
                "SeedDesk's File Explorer is not available to choose a file. Restore File Explorer, then try again.",
            ),
            portal::Refusal::SourceGone => file_question_unavailable(
                request,
                "SeedDesk could not place File Explorer because no display is available. Reconnect a display, then try again.",
            ),
            portal::Refusal::Transport => file_question_unavailable(
                request,
                "File Explorer did not open to choose a file. Try again.",
            ),
            portal::Refusal::InvalidArgument | portal::Refusal::InvalidState => {
                file_question_unavailable(request, INVALID_FILE_QUESTION)
            }
        },
    }
}

/// Handles Mutator's save-file request under portal rules (single dialog, bounded metadata, none
/// while locked, ticket auth); the broker holds the request open until answered or Mutator
/// disconnects.
pub(super) fn handle_save_file_service_request(
    state: &mut DesktopState,
    request: u64,
    application_instance: DesktopApplicationInstance,
    origin: DesktopServiceOrigin,
    body: Vec<u8>,
    descriptor: bool,
) -> DesktopAction {
    let Ok(call) = serde_json::from_slice::<SaveFileServiceRequest>(&body) else {
        return save_file_unavailable(request, INVALID_SAVE_QUESTION);
    };
    if descriptor
        || call.service != SAVE_FILE_SERVICE
        || call.version != SAVE_FILE_SERVICE_VERSION
        || call.accept.is_empty()
    {
        return save_file_unavailable(request, INVALID_SAVE_QUESTION);
    }
    let question = portal::FileChooserRequest {
        parent_window: String::new(),
        title: call.title,
        // Escape '_' as '__' because portal accept_label treats '_' as a mnemonic.
        accept_label: Some(call.accept.replace('_', "__")),
        modal: true,
        kind: portal::FileChooserKind::SaveFile,
        filters: call
            .filters
            .into_iter()
            .map(|filter| portal::FileChooserFilter {
                label: filter.label,
                rules: filter
                    .patterns
                    .into_iter()
                    .map(|pattern| portal::FileChooserFilterRule { kind: 0, pattern })
                    .collect(),
            })
            .collect(),
        current_filter: None,
        choices: Vec::new(),
        current_folder: (!call.folder.is_empty()).then_some(call.folder),
        current_file: None,
        current_name: (!call.name.is_empty()).then_some(call.name),
    };
    if !valid_policy_file_chooser_request(&question) {
        return save_file_unavailable(request, INVALID_SAVE_QUESTION);
    }
    let mut generation = owned_generation_state(state);
    // A question waiting is portal work, held to the portal policy version
    // this desktop speaks, exactly as a program's question is: work an older
    // desktop left in another version is not added to.
    if generation.has_portal_work()
        && generation.portal_policy_version != portal::POLICY_WIRE_VERSION
    {
        return save_file_unavailable(request, ANOTHER_QUESTION_OPEN);
    }
    if generation.locked() {
        return save_file_unavailable(request, "The desktop is locked. Unlock it, then try again.");
    }
    if let Some(action) = queue_file_question(
        state,
        request,
        MUTATOR_APPLICATION_ID,
        application_instance,
        &origin,
        WaitingFileQuestion {
            request_handle: MUTATOR_SAVE_QUESTION_HANDLE.to_owned(),
            request: question.clone(),
            asker: FileQuestionAsker::Mutator,
            places: Vec::new(),
            place_source_key: String::new(),
            selection_receipts: false,
            place_sources: Vec::new(),
        },
    ) {
        return action;
    }
    match begin_portal_file_chooser(
        state,
        FileChooserStart {
            broker_request: request,
            request_handle: MUTATOR_SAVE_QUESTION_HANDLE.to_owned(),
            application_id: MUTATOR_APPLICATION_ID.to_owned(),
            application_instance,
            origin,
            request: question,
            asker: FileQuestionAsker::Mutator,
            places: Vec::new(),
        },
    ) {
        Ok((chooser, launch)) => {
            generation.portal_policy_version = portal::POLICY_WIRE_VERSION;
            generation.portal_file_chooser = Some(chooser);
            write_generation_state(state, generation);
            launch
        }
        Err(reason) => file_question_refused(FileQuestionAsker::Mutator, request, reason),
    }
}

/// Shared file-chooser service for SeedDesk's own apps: apps draw no chooser of their own, routing
/// all open/save questions through File Explorer under the same ticket and single-slot rules as
/// portal requests.
pub(super) const FILE_QUESTION_SERVICE: &str = "file_question";
pub(super) const FILE_QUESTION_SERVICE_VERSION: u32 = 1;

/// The request handle an application's question is kept under. It names no
/// portal session; one question stands at a time.
pub(super) const APPLICATION_QUESTION_HANDLE: &str =
    "/org/freedesktop/portal/desktop/request/application/file_question";

/// How many places of its own an application may offer, and how many items
/// one may hold. The whole question still has to fit one relay message.
pub(super) const MAX_FILE_QUESTION_PLACES: usize = 4;
pub(super) const MAX_FILE_QUESTION_ITEMS: usize = 256;

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum FileQuestionAsking {
    OpenFile,
    OpenFolder,
    SaveFile,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct FileQuestionServiceRequest {
    pub(super) service: String,
    pub(super) version: u32,
    pub(super) asking: FileQuestionAsking,
    /// Whether several files are one answer. Only an open may ask for them.
    pub(super) multiple: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) selection_receipts: bool,
    /// The window's heading; empty for the plain one.
    pub(super) title: String,
    /// The word on the button that finishes; empty for the plain one.
    pub(super) accept: String,
    /// Exact absolute path bytes of the folder the window opens in; empty
    /// opens it in the home folder.
    pub(super) folder: Vec<u8>,
    pub(super) name: String,
    /// The kinds of file offered, in the standard portal form: `(0, "*.txt")`
    /// is a filename pattern and `(1, "image/png")` a media type.
    pub(super) filters: Vec<FileQuestionFilter>,
    pub(super) active_filter: usize,
    /// Lists of items the application keeps itself, offered beside the
    /// filesystem.
    pub(super) places: Vec<FileQuestionPlace>,
    #[serde(default)]
    pub(super) key: String,
    #[serde(default)]
    pub(super) place_sources: Vec<FileQuestionPlaceSource>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct FileQuestionFilter {
    pub(super) label: String,
    pub(super) rules: Vec<(u32, String)>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(tag = "result", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum FileQuestionServiceReply {
    Ready {
        version: u32,
    },
    RetryPlace {
        version: u32,
        place: usize,
    },
    /// Exact absolute path bytes in listed order (one for save/folder); replace lists files the
    /// user explicitly confirmed overwriting (nothing else may be replaced), and filter is the
    /// active filter index.
    Chosen {
        version: u32,
        files: Vec<Vec<u8>>,
        replace: Vec<Vec<u8>>,
        filter: usize,
    },
    /// The producer still holds these opened objects. Only an authenticated
    /// acquisition of this exact selection lets it release them.
    Selected {
        version: u32,
        selection: u64,
        files: Vec<Vec<u8>>,
        filter: usize,
        receipts: Vec<FileQuestionReceipt>,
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

pub(super) fn file_question_reply(request: u64, reply: &FileQuestionServiceReply) -> DesktopAction {
    json_service_reply(request, reply)
}

pub(super) fn file_question_unavailable(request: u64, reason: &str) -> DesktopAction {
    file_question_reply(
        request,
        &FileQuestionServiceReply::Unavailable {
            version: FILE_QUESTION_SERVICE_VERSION,
            reason: reason.to_owned(),
        },
    )
}

const INVALID_FILE_QUESTION: &str =
    "This app asked for a file in a way SeedDesk does not accept. Close and reopen it, then try again.";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PlaceSourceUpdate {
    service: String,
    version: u32,
    place_update: SourceUpdate,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SourceUpdate {
    key: String,
    place: usize,
    revision: u64,
    status: Option<String>,
    retry: bool,
    busy: bool,
    value: Option<FileQuestionPlace>,
}

fn valid_place_status(status: &str) -> bool {
    status.len() <= 16 * 1024
        && status
            .chars()
            .all(|character| !character.is_control() || matches!(character, '\n' | '\t'))
}

pub(super) fn valid_place_sources(sources: &[FileQuestionPlaceSource], places: usize) -> bool {
    let mut seen = std::collections::HashSet::new();
    sources.len() <= places
        && sources.iter().all(|source| {
            source.place < places
                && seen.insert(source.place)
                && source.status.as_deref().is_none_or(valid_place_status)
        })
}

fn update_place_source(
    state: &mut DesktopState,
    request: u64,
    application_id: &str,
    instance: DesktopApplicationInstance,
    origin: &DesktopServiceOrigin,
    call: PlaceSourceUpdate,
    descriptor: bool,
) -> DesktopAction {
    if descriptor
        || call.service != FILE_QUESTION_SERVICE
        || call.version != FILE_QUESTION_SERVICE_VERSION
    {
        return file_question_unavailable(request, INVALID_FILE_QUESTION);
    }
    let update = call.place_update;
    let mut generation = owned_generation_state(state);
    let Some(chooser) = generation.portal_file_chooser.as_mut().filter(|chooser| {
        chooser.asker == FileQuestionAsker::Application
            && chooser.application_id == application_id
            && chooser.application_instance == instance
            && &chooser.origin == origin
            && !update.key.is_empty()
            && chooser.place_source_key == update.key
    }) else {
        return file_question_unavailable(request, "That file request is no longer waiting.");
    };
    let Some(source) = chooser
        .place_sources
        .iter_mut()
        .find(|source| source.place == update.place)
    else {
        return file_question_unavailable(request, INVALID_FILE_QUESTION);
    };
    if update.revision >= source.revision {
        let refusal = if update
            .value
            .as_ref()
            .is_some_and(|value| !valid_file_question_places(std::slice::from_ref(value)))
        {
            Some("The list update exceeds the desktop's text or item limits, or contains a name it cannot display.")
        } else if update.value.as_ref().is_some_and(|value| {
            chooser
                .places
                .get(update.place)
                .is_none_or(|place| place.label != value.label)
        }) {
            Some("The update describes a different list than the one this chooser opened.")
        } else if update
            .status
            .as_deref()
            .is_some_and(|status| !valid_place_status(status))
        {
            Some("The list's explanation is too long or contains a character the desktop cannot display.")
        } else {
            None
        };
        if let Some(reason) = refusal {
            // Retain existing rows and settle Checking status on refusal, since owner and source
            // identity are already authenticated.
            source.status = Some(format!(
                "1 unreadable: The list could not be updated. {reason}"
            ));
            source.retry = true;
            source.busy = false;
            source.revision = update.revision;
            chooser.places_reconcile = true;
            let notification = places_notification(state, chooser);
            write_generation_state(state, generation);
            return desktop_actions(
                [file_question_unavailable(request, reason)]
                    .into_iter()
                    .chain(notification),
            );
        }
        let reconcile = update.value.is_none() && update.retry && !update.busy;
        if let Some(value) = update.value {
            let Some(place) = chooser.places.get_mut(update.place) else {
                return file_question_unavailable(request, INVALID_FILE_QUESTION);
            };
            *place = value;
        }
        *source = FileQuestionPlaceSource {
            place: update.place,
            status: update.status,
            retry: update.retry,
            busy: update.busy,
            revision: update.revision,
        };
        chooser.places_reconcile = reconcile;
        let notification = places_notification(state, chooser);
        write_generation_state(state, generation);
        return desktop_actions([chooser_accepted(request)].into_iter().chain(notification));
    }
    chooser_accepted(request)
}

fn places_notification(state: &DesktopState, chooser: &PortalFileChooser) -> Option<DesktopAction> {
    chooser
        .places_watcher
        .map(|request| DesktopAction::SendDesktopServiceEvent {
            request,
            body: serde_json::to_vec(&ChooserServiceReply::Asked {
                version: FILE_CHOOSER_SERVICE_VERSION,
                question: Box::new(chooser_question(state, chooser)),
            })
            .expect("serialize place notification"),
        })
}

pub(super) fn valid_file_question_places(places: &[FileQuestionPlace]) -> bool {
    places.len() <= MAX_FILE_QUESTION_PLACES
        && places.iter().all(|place| {
            bounded_text(&place.label, false)
                && bounded_text(&place.when_empty, true)
                && place.items.len() <= MAX_FILE_QUESTION_ITEMS
                && place.items.iter().all(|item| {
                    bounded_text(&item.id, false)
                        && bounded_text(&item.label, false)
                        && bounded_text(&item.detail, true)
                })
        })
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum FileQuestionReceiptKind {
    File,
    Directory,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct FileQuestionReceipt {
    pub(super) path: Vec<u8>,
    pub(super) device: u64,
    pub(super) inode: u64,
    pub(super) kind: FileQuestionReceiptKind,
}

pub(super) fn valid_selection_receipt_state(chooser: &PortalFileChooser) -> bool {
    (!chooser.selection_receipts
        || (chooser.asker == FileQuestionAsker::Application
            && matches!(
                chooser.request.kind,
                portal::FileChooserKind::OpenFile { .. }
            )
            && bounded_text(&chooser.place_source_key, false)))
        && chooser.acquiring.is_none_or(|producer| {
            chooser.selection_receipts
                && producer != 0
                && producer != chooser.broker_request
                && chooser.window.is_some()
                && chooser.transfer.is_none()
        })
        && chooser.confirming.is_none_or(|consumer| {
            chooser.acquiring.is_some_and(|producer| {
                consumer != 0 && consumer != producer && consumer != chooser.broker_request
            })
        })
}

fn valid_selection_receipts(
    chooser: &PortalFileChooser,
    paths: &[Vec<u8>],
    receipts: &[FileQuestionReceipt],
) -> bool {
    if !chooser.selection_receipts {
        return receipts.is_empty();
    }
    let portal::FileChooserKind::OpenFile { directory, .. } = chooser.request.kind else {
        return false;
    };
    chooser.asker == FileQuestionAsker::Application
        && !paths.is_empty()
        && paths.len() == receipts.len()
        && paths.iter().zip(receipts).all(|(path, receipt)| {
            receipt.path == *path
                && path_from_bytes(path).is_some()
                && receipt.kind
                    == if directory {
                        FileQuestionReceiptKind::Directory
                    } else {
                        FileQuestionReceiptKind::File
                    }
        })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FileQuestionAcquired {
    service: String,
    version: u32,
    operation: String,
    key: String,
    selection: u64,
}

fn acquired_selection(
    state: &mut DesktopState,
    request: u64,
    application_id: &str,
    instance: DesktopApplicationInstance,
    origin: &DesktopServiceOrigin,
    call: FileQuestionAcquired,
    descriptor: bool,
) -> DesktopAction {
    if descriptor
        || call.service != FILE_QUESTION_SERVICE
        || call.version != FILE_QUESTION_SERVICE_VERSION
        || call.operation != "acquired"
        || call.selection == 0
    {
        return file_question_unavailable(request, INVALID_FILE_QUESTION);
    }
    let mut generation = owned_generation_state(state);
    if !generation
        .portal_file_chooser
        .as_ref()
        .is_some_and(|chooser| {
            chooser.selection_receipts
                && chooser.asker == FileQuestionAsker::Application
                && chooser.application_id == application_id
                && chooser.application_instance == instance
                && &chooser.origin == origin
                && !call.key.is_empty()
                && chooser.place_source_key == call.key
                && chooser.acquiring == Some(call.selection)
                && chooser.confirming.is_none()
        })
    {
        return file_question_unavailable(
            request,
            "That selected-object acquisition is no longer waiting.",
        );
    }
    // Challenge the producer AFTER the consumer opens all files; its response is the overlap
    // barrier before publishing success.
    let chooser = generation
        .portal_file_chooser
        .as_mut()
        .expect("matched acquisition");
    chooser.confirming = Some(request);
    let producer = call.selection;
    write_generation_state(state, generation);
    DesktopAction::SendDesktopServiceEvent {
        request: producer,
        body: serde_json::to_vec(&ChooserServiceReply::ConfirmAcquired {
            version: FILE_CHOOSER_SERVICE_VERSION,
            selection: producer,
            acquisition: request,
        })
        .expect("serialize acquisition challenge"),
    }
}

pub(super) fn application_question_filter(
    chooser: &PortalFileChooser,
    selection: &portal::FileChooserSelection,
) -> usize {
    selection
        .current_filter
        .as_ref()
        .and_then(|current| {
            chooser
                .request
                .filters
                .iter()
                .position(|filter| filter == current)
        })
        .unwrap_or(0)
}

/// Whether `application_id` is one of the applications this desktop's
/// catalog holds, which are the ones that ask over this service. Every other
/// program asks through the portal.
pub(super) fn catalogued_application(application_id: &str) -> bool {
    application_id != MUTATOR_APPLICATION_ID
        && catalog_applications()
            .iter()
            .any(|application| application.id == application_id)
}

/// Handles an app's file-question request under portal rules (single dialog, bounded metadata, none
/// while locked, ticket auth); the broker holds the request open and retires the question if the
/// app disconnects.
pub(super) fn handle_file_question_service_request(
    state: &mut DesktopState,
    request: u64,
    application_id: String,
    application_instance: DesktopApplicationInstance,
    origin: DesktopServiceOrigin,
    body: Vec<u8>,
    descriptor: bool,
) -> DesktopAction {
    if let Ok(acquired) = serde_json::from_slice::<FileQuestionAcquired>(&body) {
        return acquired_selection(
            state,
            request,
            &application_id,
            application_instance,
            &origin,
            acquired,
            descriptor,
        );
    }
    if let Ok(update) = serde_json::from_slice::<PlaceSourceUpdate>(&body) {
        return update_place_source(
            state,
            request,
            &application_id,
            application_instance,
            &origin,
            update,
            descriptor,
        );
    }
    let Ok(call) = serde_json::from_slice::<FileQuestionServiceRequest>(&body) else {
        return file_question_unavailable(request, INVALID_FILE_QUESTION);
    };
    if descriptor
        || call.service != FILE_QUESTION_SERVICE
        || call.version != FILE_QUESTION_SERVICE_VERSION
        || call.multiple
            && !matches!(
                call.asking,
                FileQuestionAsking::OpenFile | FileQuestionAsking::OpenFolder
            )
        || call.selection_receipts
            && (!matches!(
                call.asking,
                FileQuestionAsking::OpenFile | FileQuestionAsking::OpenFolder
            ) || !bounded_text(&call.key, false))
        || !valid_file_question_places(&call.places)
        || !valid_place_sources(&call.place_sources, call.places.len())
        || !call.place_sources.is_empty() && !bounded_text(&call.key, false)
    {
        return file_question_unavailable(request, INVALID_FILE_QUESTION);
    }
    let filters = call
        .filters
        .into_iter()
        .map(|filter| portal::FileChooserFilter {
            label: filter.label,
            rules: filter
                .rules
                .into_iter()
                .map(|(kind, pattern)| portal::FileChooserFilterRule { kind, pattern })
                .collect(),
        })
        .collect::<Vec<_>>();
    let question = portal::FileChooserRequest {
        parent_window: String::new(),
        title: call.title,
        // Escape '_' as '__' because portal accept_label treats '_' as a mnemonic.
        accept_label: (!call.accept.is_empty()).then(|| call.accept.replace('_', "__")),
        modal: true,
        kind: match call.asking {
            FileQuestionAsking::OpenFile => portal::FileChooserKind::OpenFile {
                multiple: call.multiple,
                directory: false,
            },
            FileQuestionAsking::OpenFolder => portal::FileChooserKind::OpenFile {
                multiple: false,
                directory: true,
            },
            FileQuestionAsking::SaveFile => portal::FileChooserKind::SaveFile,
        },
        current_filter: filters.get(call.active_filter).cloned(),
        filters,
        choices: Vec::new(),
        current_folder: (!call.folder.is_empty()).then_some(call.folder),
        current_file: None,
        current_name: (!call.name.is_empty()).then_some(call.name),
    };
    if !valid_policy_file_chooser_request(&question) {
        return file_question_unavailable(request, INVALID_FILE_QUESTION);
    }
    let mut generation = owned_generation_state(state);
    // A question waiting is portal work, held to the portal policy version
    // this desktop speaks, exactly as a program's question is.
    if generation.has_portal_work()
        && generation.portal_policy_version != portal::POLICY_WIRE_VERSION
    {
        return file_question_unavailable(request, ANOTHER_QUESTION_OPEN);
    }
    if generation.locked() {
        return file_question_unavailable(
            request,
            "The desktop is locked. Unlock it, then try again.",
        );
    }
    if let Some(action) = queue_file_question(
        state,
        request,
        &application_id,
        application_instance,
        &origin,
        WaitingFileQuestion {
            request_handle: APPLICATION_QUESTION_HANDLE.to_owned(),
            request: question.clone(),
            asker: FileQuestionAsker::Application,
            places: call.places.clone(),
            place_source_key: call.key.clone(),
            selection_receipts: call.selection_receipts,
            place_sources: call.place_sources.clone(),
        },
    ) {
        return action;
    }
    match begin_portal_file_chooser(
        state,
        FileChooserStart {
            broker_request: request,
            request_handle: APPLICATION_QUESTION_HANDLE.to_owned(),
            application_id,
            application_instance,
            origin,
            request: question,
            asker: FileQuestionAsker::Application,
            places: call.places,
        },
    ) {
        Ok((mut chooser, launch)) => {
            chooser.selection_receipts = call.selection_receipts;
            chooser.place_source_key = call.key;
            if validate_file_chooser_question(state, &chooser).is_err() {
                return file_question_unavailable(request, INVALID_FILE_QUESTION);
            }
            chooser.place_sources = call.place_sources;
            let ready = (!chooser.place_sources.is_empty()).then(|| {
                DesktopAction::SendDesktopServiceEvent {
                    request,
                    body: serde_json::to_vec(&FileQuestionServiceReply::Ready {
                        version: FILE_QUESTION_SERVICE_VERSION,
                    })
                    .expect("serialize place ready"),
                }
            });
            generation.portal_policy_version = portal::POLICY_WIRE_VERSION;
            generation.portal_file_chooser = Some(chooser);
            write_generation_state(state, generation);
            ready.map_or(launch.clone(), |ready| desktop_actions([ready, launch]))
        }
        Err(reason) => file_question_refused(FileQuestionAsker::Application, request, reason),
    }
}

/// Retires a pending request if its File Explorer window crashed or was killed before reporting
/// cancellation, so the waiting caller is not stranded.
pub(super) fn portal_file_chooser_window_exited(
    generation: &mut GenerationState,
    application_id: &str,
    application_instance: DesktopApplicationInstance,
) -> Option<DesktopAction> {
    if application_id != FILE_EXPLORER_APPLICATION_ID {
        return None;
    }
    generation
        .portal_file_selection_receipts
        .retain(|receipt| receipt.window != application_instance);
    if !generation
        .portal_file_chooser
        .as_ref()
        .is_some_and(|chooser| chooser.window == Some(application_instance))
    {
        return None;
    }
    let chooser = generation.portal_file_chooser.take()?;
    if chooser
        .transfer
        .as_ref()
        .is_some_and(|transfer| transfer.phase == FileSelectionPhase::Accepted)
    {
        return None;
    }
    Some(retire_file_question(chooser, portal::Refusal::Cancelled))
}

/// Retire the question and its final-status waiter together. A helper between
/// pulls still needs the cancellation answer after the chooser itself is gone.
pub(super) fn retire_file_question(
    mut chooser: PortalFileChooser,
    reason: portal::Refusal,
) -> DesktopAction {
    if let (portal::Refusal::Cancelled, Some(transfer)) = (
        reason,
        chooser
            .transfer
            .as_ref()
            .filter(|transfer| transfer.phase == FileSelectionPhase::Submitted),
    ) {
        RETIRED_SELECTIONS.with(|retired| {
            retired.borrow_mut().push(RetiredSelection {
                instance: chooser.application_instance,
                handle: chooser.request_handle.clone(),
                transfer: transfer.id.clone(),
            })
        });
    }
    let mut actions = vec![file_question_refused(
        chooser.asker,
        chooser.broker_request,
        reason,
    )];
    if let Some(consumer) = chooser.confirming.take() {
        actions.push(file_question_unavailable(
            consumer,
            "This selected-object question was closed.",
        ));
    }
    if let Some(producer) = chooser.acquiring.take() {
        actions.push(chooser_unavailable(
            producer,
            "This selected-object question was closed.",
        ));
    }
    if let Some(pick) = chooser.pick_check.take().and_then(|check| check.receipts) {
        actions.push(chooser_unavailable(
            pick.window_request,
            "This file question was closed.",
        ));
    }
    if let Some(watcher) = chooser.places_watcher.take() {
        actions.push(chooser_unavailable(
            watcher,
            "This file question was closed.",
        ));
    }
    if let Some(waiter) = chooser
        .transfer
        .as_mut()
        .and_then(|transfer| transfer.status_request.take())
    {
        actions.push(chooser_unavailable(
            waiter,
            "This file question was closed.",
        ));
    }
    desktop_actions(actions)
}

/// Asks a retired question's window to close so no orphaned dialog remains; if withdrawn after
/// launch claimed the ticket but before its window arrived, queues it for
/// close_arrived_question_windows.
pub(super) fn close_the_question_window(
    state: &DesktopState,
    generation: &mut GenerationState,
    window: Option<DesktopApplicationInstance>,
) -> Vec<DesktopAction> {
    let Some(window) = window else {
        return Vec::new();
    };
    let closes = question_window_closes(state, window);
    if closes.is_empty() {
        let pending = &mut generation.portal_withdrawn_question_windows;
        if !pending.contains(&window) {
            if pending.len() >= MAX_WITHDRAWN_QUESTION_WINDOWS {
                pending.remove(0);
            }
            pending.push(window);
        }
    }
    closes
}

/// How many launches whose question was withdrawn before their window arrived
/// are remembered at once. One question stands at a time, so this is only a
/// bound on state a reload carries.
pub(super) const MAX_WITHDRAWN_QUESTION_WINDOWS: usize = 8;

/// How many accepted paged file-selection receipts are remembered while their
/// File Explorer launches exit.
pub(super) const MAX_ACCEPTED_FILE_SELECTION_RECEIPTS: usize = MAX_WITHDRAWN_QUESTION_WINDOWS;

pub(super) fn remember_accepted_file_selection(
    generation: &mut GenerationState,
    ticket: String,
    window: DesktopApplicationInstance,
    transfer: String,
) {
    let receipts = &mut generation.portal_file_selection_receipts;
    let receipt = AcceptedFileSelection {
        ticket,
        window,
        transfer,
    };
    if !receipts.contains(&receipt) {
        if receipts.len() >= MAX_ACCEPTED_FILE_SELECTION_RECEIPTS {
            receipts.remove(0);
        }
        receipts.push(receipt);
    }
}

/// Links the File Explorer window to the asking window for stacking and minimize/restore
/// (window_family); necessary because File Explorer is a separate program whose client state cannot
/// declare that link.
pub(super) fn standing_question_over(
    state: &DesktopState,
) -> Option<(u64, DesktopApplicationInstance)> {
    let generation = generation_state(state);
    let chooser = generation.portal_file_chooser.as_ref()?;
    Some((chooser.parent_window?, chooser.window?))
}

pub(super) fn is_question_window(
    window: &DesktopWindow,
    instance: DesktopApplicationInstance,
) -> bool {
    window.application_id.as_deref() == Some(FILE_EXPLORER_APPLICATION_ID)
        && window.application_instance == Some(instance)
}

fn question_window_closes(
    state: &DesktopState,
    window: DesktopApplicationInstance,
) -> Vec<DesktopAction> {
    state
        .windows
        .iter()
        .filter(|canonical| is_question_window(canonical, window))
        .map(|canonical| DesktopAction::RequestWindow {
            window: canonical.id,
            request: WindowRequest::Close,
        })
        .collect()
}

/// Asks a newly arrived window to close once if its question was already withdrawn; launches that
/// exit without ever mapping a window are cleaned up by forget_withdrawn_question_window.
pub(super) fn close_arrived_question_windows(state: &mut DesktopState) -> DesktopAction {
    if generation_state(state)
        .portal_withdrawn_question_windows
        .is_empty()
    {
        return DesktopAction::None;
    }
    let pending = generation_state(state)
        .portal_withdrawn_question_windows
        .clone();
    let mut actions = Vec::new();
    let mut arrived = Vec::new();
    for window in pending {
        let closes = question_window_closes(state, window);
        if !closes.is_empty() {
            actions.extend(closes);
            arrived.push(window);
        }
    }
    if arrived.is_empty() {
        return DesktopAction::None;
    }
    update_generation_state(state, |generation| {
        generation
            .portal_withdrawn_question_windows
            .retain(|window| !arrived.contains(window));
    });
    desktop_actions(actions)
}

pub(super) fn forget_withdrawn_question_window(
    generation: &mut GenerationState,
    application_id: &str,
    application_instance: DesktopApplicationInstance,
) {
    if application_id == FILE_EXPLORER_APPLICATION_ID {
        generation
            .portal_withdrawn_question_windows
            .retain(|window| *window != application_instance);
    }
}

fn file_question_now_micros() -> u64 {
    u64::try_from(seeddesk_core::clock::behaviour_monotonic().as_micros()).unwrap_or(u64::MAX)
}

/// Times out and retires a chooser request only if no File Explorer launch ever claimed its ticket;
/// the wait stops once claimed.
pub(super) fn advance_portal_file_chooser(state: &mut DesktopState, elapsed: u64) -> DesktopAction {
    let mut generation = owned_generation_state(state);
    let Some(chooser) = generation.portal_file_chooser.as_mut() else {
        return DesktopAction::None;
    };
    if chooser.window.is_some() || chooser.claim_wait_micros == 0 {
        return DesktopAction::None;
    }
    let now = file_question_now_micros();
    // Clamp elapsed to time since first wake, as this question may join an already-running wake
    // sequence.
    let since = chooser.claim_measured_micros.replace(now).unwrap_or(now);
    let elapsed = elapsed.min(now.saturating_sub(since));
    chooser.claim_wait_micros = chooser.claim_wait_micros.saturating_sub(elapsed);
    if chooser.claim_wait_micros != 0 {
        write_generation_state(state, generation);
        return DesktopAction::None;
    }
    let chooser = generation
        .portal_file_chooser
        .take()
        .expect("the pending request was just borrowed");
    write_generation_state(state, generation);
    file_question_refused(
        chooser.asker,
        chooser.broker_request,
        portal::Refusal::Transport,
    )
}

// Payloads stay in generation memory (not reload state); interrupted transfers refuse explicitly
// rather than accepting a subset.
#[derive(Clone, Debug, PartialEq, Eq)]
struct SelectionPage {
    paths: Vec<Vec<u8>>,
    replacing: Vec<Vec<u8>>,
}
struct SelectionStaging {
    ticket: String,
    transfer: String,
    pages: std::collections::BTreeMap<usize, SelectionPage>,
    choices: Vec<(String, String)>,
    filter: usize,
    ready: Option<portal::FileChooserSelection>,
    /// A confined program's selection while its pages are walked: it becomes
    /// `ready` only after the walk and the card.
    checking: Option<portal::FileChooserSelection>,
    path_count: usize,
    replacing_count: usize,
    first_path: Option<Vec<u8>>,
    input_pages: usize,
    output_pages: usize,
    last_pull: Option<portal::PolicyReply>,
}
struct RetiredSelection {
    instance: DesktopApplicationInstance,
    handle: String,
    transfer: String,
}
thread_local! {
    static SELECTION_STAGING: std::cell::RefCell<Option<SelectionStaging>> = const { std::cell::RefCell::new(None) };
    // No selection content is retained. Each receipt is consumed by the
    // helper's next matching call; generation exit frees any abandoned one.
    static RETIRED_SELECTIONS: std::cell::RefCell<Vec<RetiredSelection>> = const { std::cell::RefCell::new(Vec::new()) };
}

fn discard_selection_staging(held: &mut Option<SelectionStaging>) {
    if let Some(staging) = held.take() {
        let _ = std::thread::Builder::new()
            .name("chooser-transfer-cleanup".into())
            .spawn(move || drop(staging));
    }
}

pub(super) fn retain_selection_staging(generation: &GenerationState) {
    SELECTION_STAGING.with(|held| {
        let mut held = held.borrow_mut();
        if held.as_ref().is_some_and(|staging| {
            !generation
                .portal_file_chooser
                .as_ref()
                .is_some_and(|chooser| {
                    chooser.ticket == staging.ticket
                        && chooser.transfer.as_ref().is_some_and(|transfer| {
                            transfer.id == staging.transfer
                                && matches!(
                                    transfer.phase,
                                    FileSelectionPhase::Receiving | FileSelectionPhase::Submitted
                                )
                        })
                })
        }) {
            discard_selection_staging(&mut held);
        }
    });
}
#[cfg(test)]
pub(super) fn staged_selection_transfer() -> Option<String> {
    SELECTION_STAGING.with(|held| {
        held.borrow()
            .as_ref()
            .map(|staging| staging.transfer.clone())
    })
}
#[cfg(test)]
pub(super) fn forget_selection_staging() {
    SELECTION_STAGING.with(|held| discard_selection_staging(&mut held.borrow_mut()));
    RETIRED_SELECTIONS.with(|retired| retired.borrow_mut().clear());
}

fn transfer_pending(request: u64, id: &str) -> DesktopAction {
    chooser_reply(
        request,
        &ChooserServiceReply::Pending {
            version: FILE_CHOOSER_SERVICE_VERSION,
            transfer: id.into(),
        },
    )
}
fn transfer_ready(chooser: &PortalFileChooser) -> Option<portal::PolicyReply> {
    SELECTION_STAGING.with(|held| {
        let held = held.borrow();
        let staging = held.as_ref().filter(|s| {
            s.ticket == chooser.ticket
                && chooser
                    .transfer
                    .as_ref()
                    .is_some_and(|t| t.id == s.transfer)
        })?;
        Some(portal::PolicyReply::FileSelectionReady {
            transfer: staging.transfer.clone(),
            selection: staging.ready.clone()?,
        })
    })
}
fn selection_unavailable(request: u64, detail: &str) -> DesktopAction {
    eprintln!("seeddesk-desktop: file selection refused: {detail}");
    chooser_unavailable(
        request,
        "SeedDesk could not take this selection. Confirm again.",
    )
}
fn selection_operation(
    generation: &mut GenerationState,
    request: u64,
    operation: ChooserOperation,
) -> DesktopAction {
    let checks_standing = chooser_checks_standing(generation);
    let chooser = generation
        .portal_file_chooser
        .as_mut()
        .expect("authenticated chooser");
    if matches!(operation, ChooserOperation::Capabilities) {
        return chooser_reply(
            request,
            &ChooserServiceReply::Capabilities {
                version: FILE_CHOOSER_SERVICE_VERSION,
                paged_selection: chooser.paged_selection,
            },
        );
    }
    if chooser.selection_receipts {
        return selection_unavailable(request, "Selected-object receipts require a direct answer within the private relay message limit.");
    }
    if !chooser.paged_selection {
        return selection_unavailable(
            request,
            "This SeedDesk cannot transfer a selection in pages.",
        );
    }
    match operation {
        ChooserOperation::Begin {
            transfer,
            choices,
            filter,
        } => {
            if !valid_file_selection_transfer_id(&transfer) {
                return selection_unavailable(
                    request,
                    "That selection transfer has no valid identity.",
                );
            }
            if let Some(active) = &chooser.transfer {
                if active.id == transfer {
                    return SELECTION_STAGING.with(|held| {
                        if held.borrow().as_ref().is_some_and(|s| {
                            s.transfer == transfer
                                && s.ticket == chooser.ticket
                                && s.choices == choices
                                && s.filter == filter
                        }) {
                            transfer_pending(request, &transfer)
                        } else {
                            selection_unavailable(
                                request,
                                "That selection transfer changed its answer.",
                            )
                        }
                    });
                }
                if matches!(
                    active.phase,
                    FileSelectionPhase::Submitted | FileSelectionPhase::Accepted
                ) {
                    return selection_unavailable(
                        request,
                        "Another selection transfer is still waiting.",
                    );
                }
            }
            chooser.transfer = Some(FileSelectionTransfer {
                id: transfer.clone(),
                phase: FileSelectionPhase::Receiving,
                status_request: None,
            });
            SELECTION_STAGING.with(|held| {
                let mut held = held.borrow_mut();
                discard_selection_staging(&mut held);
                *held = Some(SelectionStaging {
                    ticket: chooser.ticket.clone(),
                    transfer: transfer.clone(),
                    pages: std::collections::BTreeMap::new(),
                    choices,
                    filter,
                    ready: None,
                    checking: None,
                    path_count: 0,
                    replacing_count: 0,
                    first_path: None,
                    input_pages: 0,
                    output_pages: 0,
                    last_pull: None,
                })
            });
            transfer_pending(request, &transfer)
        }
        ChooserOperation::Append {
            transfer,
            sequence,
            paths,
            replacing,
        } => {
            if !chooser
                .transfer
                .as_ref()
                .is_some_and(|t| t.id == transfer && t.phase == FileSelectionPhase::Receiving)
            {
                return selection_unavailable(
                    request,
                    "That selection transfer is not accepting pages.",
                );
            }
            if paths.is_empty() && replacing.is_empty()
                || paths
                    .iter()
                    .chain(&replacing)
                    .any(|p| path_from_bytes(p).is_none())
            {
                return selection_unavailable(request, "That selection page has an invalid path.");
            }
            SELECTION_STAGING.with(|held| {
                let mut held = held.borrow_mut();
                let Some(staging) = held
                    .as_mut()
                    .filter(|s| s.ticket == chooser.ticket && s.transfer == transfer)
                else {
                    return selection_unavailable(
                        request,
                        "The desktop reloaded during this transfer. Confirm the selection again.",
                    );
                };
                let page = SelectionPage { paths, replacing };
                if let Some(existing) = staging.pages.get(&sequence) {
                    if existing != &page {
                        return selection_unavailable(
                            request,
                            "A repeated selection page changed its answer.",
                        );
                    }
                } else {
                    if sequence != staging.pages.len() {
                        return selection_unavailable(
                            request,
                            "A selection page arrived out of order.",
                        );
                    }
                    let replacement_limit = match &chooser.request.kind {
                        portal::FileChooserKind::SaveFile => 1,
                        portal::FileChooserKind::SaveFiles { files } => files.len(),
                        _ => 0,
                    };
                    if staging.replacing_count.saturating_add(page.replacing.len())
                        > replacement_limit
                    {
                        return selection_unavailable(
                            request,
                            "That selection page approves unrelated replacements.",
                        );
                    }
                    staging.path_count += page.paths.len();
                    staging.replacing_count += page.replacing.len();
                    if staging.first_path.is_none() {
                        staging.first_path = page.paths.first().cloned();
                    }
                    staging.pages.insert(sequence, page);
                }
                chooser_reply(
                    request,
                    &ChooserServiceReply::Acknowledged {
                        version: FILE_CHOOSER_SERVICE_VERSION,
                        transfer,
                        sequence,
                    },
                )
            })
        }
        ChooserOperation::Submit { transfer, pages } => {
            let confined = chooser.origin.confined_application.is_some();
            let Some(active) = chooser.transfer.as_ref().filter(|t| t.id == transfer) else {
                return selection_unavailable(
                    request,
                    "That selection transfer is no longer waiting.",
                );
            };
            if active.phase != FileSelectionPhase::Receiving {
                if SELECTION_STAGING.with(|held| {
                    held.borrow()
                        .as_ref()
                        .is_some_and(|s| s.input_pages != pages)
                }) {
                    return selection_unavailable(
                        request,
                        "The submitted selection changed its page count.",
                    );
                }
                return match &active.phase {
                    FileSelectionPhase::Accepted => chooser_accepted(request),
                    FileSelectionPhase::Refused { reason } => chooser_unavailable(request, reason),
                    _ => transfer_pending(request, &transfer),
                };
            }
            if confined && checks_standing >= MAX_CHOOSER_CHECKS {
                return chooser_unavailable(request, CHECKS_FULL);
            }
            let prepared = SELECTION_STAGING.with(|held| {
                let mut held = held.borrow_mut();
                let staging = held
                    .as_mut()
                    .filter(|s| s.ticket == chooser.ticket && s.transfer == transfer)?;
                if pages != staging.pages.len() {
                    return None;
                }
                let first = staging.first_path.as_ref()?;
                let multiple = matches!(
                    chooser.request.kind,
                    portal::FileChooserKind::OpenFile { multiple: true, .. }
                );
                // Append already validates each path. Cardinality and metadata
                // are settled here without rescanning or copying a large list.
                if !multiple && staging.path_count != 1 {
                    return None;
                }
                if matches!(
                    chooser.request.kind,
                    portal::FileChooserKind::OpenFile { .. }
                ) && staging.replacing_count != 0
                {
                    return None;
                }
                let replacing: Vec<_> = staging
                    .pages
                    .values()
                    .flat_map(|p| p.replacing.iter().cloned())
                    .collect();
                let mut selection = chosen_selection(
                    chooser,
                    std::slice::from_ref(first),
                    &staging.choices,
                    staging.filter,
                    &replacing,
                )?;
                // Derived SaveFiles destinations are bounded by the program's
                // original request; the person's multiple Open paths stay paged.
                if !multiple {
                    staging.pages.clear();
                    for (sequence, path) in selection.paths.drain(..).enumerate() {
                        staging.pages.insert(
                            sequence,
                            SelectionPage {
                                paths: vec![path],
                                replacing: Vec::new(),
                            },
                        );
                    }
                    for path in selection.overwrite_approved.drain(..) {
                        let sequence = staging.pages.len();
                        staging.pages.insert(
                            sequence,
                            SelectionPage {
                                paths: Vec::new(),
                                replacing: vec![path],
                            },
                        );
                    }
                } else {
                    selection.paths.clear();
                }
                selection.overwrite_approved.clear();
                let reply = portal::PolicyReply::FileSelectionReady {
                    transfer: transfer.clone(),
                    selection: selection.clone(),
                };
                if portal::encode_policy_reply(reply.clone()).ok()?.len()
                    > seeddesk_core::desktop_protocol::MAX_DESKTOP_SERVICE_MESSAGE_BYTES
                {
                    return None;
                }
                staging.input_pages = pages;
                staging.output_pages = staging.pages.len();
                // A confined program's pages are walked before the selection
                // is ready; the paths stay staged and the walk gets a copy of
                // the places to walk.
                let places = if confined {
                    staging.checking = Some(selection);
                    Some(walk_places(
                        &chooser.request.kind,
                        staging.pages.values().flat_map(|page| &page.paths),
                    )?)
                } else {
                    staging.ready = Some(selection);
                    None
                };
                Some((reply, places))
            });
            let Some((reply, places)) = prepared else {
                return selection_unavailable(
                    request,
                    "SeedDesk could not use the complete selection. Confirm it again.",
                );
            };
            if let Some(places) = places {
                let Some(walk) = start_walk(places) else {
                    SELECTION_STAGING.with(|held| {
                        if let Some(staging) = held.borrow_mut().as_mut() {
                            staging.checking = None;
                        }
                    });
                    return chooser_unavailable(request, CHECKS_FULL);
                };
                chooser.pick_check = Some(PickCheck {
                    walk,
                    receipts: None,
                    links: Vec::new(),
                    write: false,
                    own_files_more: 0,
                    own_files_strongest: None,
                });
                chooser.transfer.as_mut().expect("transfer checked").phase =
                    FileSelectionPhase::Submitted;
                return transfer_pending(request, &transfer);
            }
            chooser.transfer.as_mut().expect("transfer checked").phase =
                FileSelectionPhase::Submitted;
            let pending = transfer_pending(request, &transfer);
            if chooser.selection_waiter {
                chooser.selection_waiter = false;
                desktop_actions([portal_reply(chooser.broker_request, reply), pending])
            } else {
                pending
            }
        }
        ChooserOperation::Status { transfer } => selection_status(chooser, request, &transfer),
        _ => unreachable!("paged operations only"),
    }
}
fn selection_status(chooser: &mut PortalFileChooser, request: u64, id: &str) -> DesktopAction {
    let Some(transfer) = chooser.transfer.as_mut().filter(|t| t.id == id) else {
        return selection_unavailable(request, "That selection transfer is no longer waiting.");
    };
    if matches!(
        transfer.phase,
        FileSelectionPhase::Receiving | FileSelectionPhase::Submitted
    ) && !SELECTION_STAGING.with(|held| {
        held.borrow()
            .as_ref()
            .is_some_and(|s| s.ticket == chooser.ticket && s.transfer == id)
    }) {
        transfer.phase = FileSelectionPhase::Refused {
            reason: "SeedDesk could not take this selection. Confirm again.".into(),
        };
    }
    match &transfer.phase {
        FileSelectionPhase::Accepted => chooser_accepted(request),
        FileSelectionPhase::Receiving => selection_unavailable(
            request,
            "This selection was not submitted. Confirm it again.",
        ),
        FileSelectionPhase::Refused { reason } => chooser_unavailable(request, reason),
        FileSelectionPhase::Submitted => {
            // Superseding status_request is safe; timed-out callers withdraw their prior request.
            transfer.status_request = Some(request);
            DesktopAction::None
        }
    }
}

/// Replaces every staged path and approval of a checked selection with its
/// real one, answering the rows requiring confirmation and whether the pick
/// grants write access.
pub(super) fn walk_staged_pages(
    state: &DesktopState,
    chooser: &PortalFileChooser,
    walked: &[WalkedPlace],
) -> Result<(PickRows, bool), &'static str> {
    SELECTION_STAGING.with(|held| {
        let mut held = held.borrow_mut();
        let staging = held
            .as_mut()
            .filter(|staging| {
                staging.ticket == chooser.ticket
                    && staging.checking.is_some()
                    && chooser
                        .transfer
                        .as_ref()
                        .is_some_and(|transfer| transfer.id == staging.transfer)
            })
            .ok_or("SeedDesk could not take this selection. Confirm again.")?;
        let write = chooser_pick_is_write(
            &chooser.request.kind,
            &staging
                .checking
                .as_ref()
                .expect("checked staging selection")
                .choices,
        );
        let rows = walk_pages(
            state,
            chooser.origin.confined_application.as_deref(),
            &chooser.request.kind,
            write,
            staging
                .pages
                .values_mut()
                .map(|page| (&mut page.paths, &mut page.replacing)),
            walked,
        )?;
        Ok((rows, write))
    })
}

/// Makes a checked paged selection ready and hands it to a waiting helper;
/// a helper that comes later takes it through `ResumeFileChooser`.
pub(super) fn release_checked_selection(chooser: &mut PortalFileChooser) -> DesktopAction {
    chooser.pick_check = None;
    let released = SELECTION_STAGING.with(|held| {
        let mut held = held.borrow_mut();
        let staging = held.as_mut().filter(|staging| {
            staging.ticket == chooser.ticket
                && chooser
                    .transfer
                    .as_ref()
                    .is_some_and(|transfer| transfer.id == staging.transfer)
        })?;
        staging.ready = Some(staging.checking.take()?);
        Some(())
    });
    if released.is_none() {
        return refuse_checked_selection(
            chooser,
            "SeedDesk could not take this selection. Confirm again.",
        );
    }
    match transfer_ready(chooser) {
        Some(reply) if chooser.selection_waiter => {
            chooser.selection_waiter = false;
            portal_reply(chooser.broker_request, reply)
        }
        _ => DesktopAction::None,
    }
}

/// Ends a checked paged selection with `reason`, as a selection the helper
/// could not prepare ends: the window shows why and the person can choose
/// again.
pub(super) fn refuse_checked_selection(
    chooser: &mut PortalFileChooser,
    reason: &str,
) -> DesktopAction {
    chooser.pick_check = None;
    SELECTION_STAGING.with(|held| discard_selection_staging(&mut held.borrow_mut()));
    let Some(transfer) = chooser.transfer.as_mut() else {
        return DesktopAction::None;
    };
    transfer.phase = FileSelectionPhase::Refused {
        reason: reason.to_owned(),
    };
    transfer
        .status_request
        .take()
        .map_or(DesktopAction::None, |waiter| {
            chooser_unavailable(waiter, reason)
        })
}

pub(super) fn selection_policy(
    generation: &mut GenerationState,
    request: u64,
    application_id: &str,
    instance: DesktopApplicationInstance,
    call: portal::PolicyCall,
) -> DesktopAction {
    let retired = match &call {
        portal::PolicyCall::PullFileSelection {
            request_handle,
            transfer,
            ..
        }
        | portal::PolicyCall::FailFileSelection {
            request_handle,
            transfer,
            ..
        }
        | portal::PolicyCall::CompleteFileSelection {
            request_handle,
            transfer,
            ..
        } => {
            RETIRED_SELECTIONS.with(|retired| {
                let mut retired = retired.borrow_mut();
                // Revocation follows the immutable launch, including after
                // its program name can no longer be read.
                let found = retired.iter().position(|receipt| {
                    receipt.instance == instance
                        && receipt.handle == *request_handle
                        && receipt.transfer == *transfer
                });
                if let Some(index) = found {
                    retired.remove(index);
                    true
                } else {
                    false
                }
            })
        }
        _ => false,
    };
    if retired {
        return portal_refusal(request, portal::Refusal::Cancelled);
    }
    if generation.locked() {
        return portal_refusal(request, portal::Refusal::Locked);
    }
    let handle = match &call {
        portal::PolicyCall::ResumeFileChooser { request_handle }
        | portal::PolicyCall::PullFileSelection { request_handle, .. }
        | portal::PolicyCall::FailFileSelection { request_handle, .. }
        | portal::PolicyCall::CompleteFileSelection { request_handle, .. } => request_handle,
        _ => unreachable!(),
    };
    let Some(chooser) = generation.portal_file_chooser.as_mut().filter(|c| {
        c.paged_selection
            && c.request_handle == *handle
            && c.application_id == application_id
            && c.application_instance == instance
    }) else {
        return portal_refusal(request, portal::Refusal::InvalidState);
    };
    match call {
        portal::PolicyCall::ResumeFileChooser { .. } => {
            if chooser
                .transfer
                .as_ref()
                .is_some_and(|t| t.phase == FileSelectionPhase::Accepted)
            {
                return portal_refusal(request, portal::Refusal::InvalidState);
            }
            chooser.broker_request = request;
            if let Some(reply) = transfer_ready(chooser).filter(|_| {
                chooser
                    .transfer
                    .as_ref()
                    .is_some_and(|t| t.phase == FileSelectionPhase::Submitted)
            }) {
                chooser.selection_waiter = false;
                portal_reply(request, reply)
            } else {
                chooser.selection_waiter = true;
                DesktopAction::None
            }
        }
        portal::PolicyCall::PullFileSelection {
            transfer,
            page,
            offset,
            ..
        } => {
            if !chooser
                .transfer
                .as_ref()
                .is_some_and(|t| t.id == transfer && t.phase == FileSelectionPhase::Submitted)
            {
                return portal_refusal(request, portal::Refusal::InvalidState);
            }
            SELECTION_STAGING.with(|held| {
                let mut held = held.borrow_mut();
                let Some(staging) = held
                    .as_mut()
                    .filter(|s| s.ticket == chooser.ticket && s.transfer == transfer)
                else {
                    return portal_refusal(request, portal::Refusal::InvalidState);
                };
                if let Some(portal::PolicyReply::FileSelectionPage {
                    page: previous_page,
                    offset: previous_offset,
                    next_page,
                    next_offset,
                    ..
                }) = &staging.last_pull
                {
                    if (page, offset) == (*previous_page, *previous_offset) {
                        return portal_reply(
                            request,
                            staging.last_pull.clone().expect("last page"),
                        );
                    }
                    if (page, offset) != (*next_page, *next_offset) {
                        return portal_refusal(request, portal::Refusal::InvalidArgument);
                    }
                } else if (page, offset) != (0, 0) {
                    return portal_refusal(request, portal::Refusal::InvalidArgument);
                }
                // Asking for the following page acknowledges the preceding
                // one. Only its bounded replay receipt remains meanwhile.
                if page > 0 {
                    staging.pages.remove(&(page - 1));
                }
                let Some(part) = staging.pages.get(&page) else {
                    return portal_refusal(request, portal::Refusal::InvalidArgument);
                };
                let count = part.paths.len() + part.replacing.len();
                if offset >= count {
                    return portal_refusal(request, portal::Refusal::InvalidArgument);
                }
                let mut paths = Vec::new();
                let mut replacing = Vec::new();
                let mut content = 0;
                let mut next_page = page;
                let mut next_offset = offset;
                for index in offset..count {
                    let path = if index < part.paths.len() {
                        &part.paths[index]
                    } else {
                        &part.replacing[index - part.paths.len()]
                    };
                    let list = if index < part.paths.len() {
                        &mut paths
                    } else {
                        &mut replacing
                    };
                    let added = serde_json::to_vec(path).expect("byte path").len()
                        + usize::from(!list.is_empty());
                    let (candidate_page, candidate_offset) = if index + 1 == count {
                        (page + 1, 0)
                    } else {
                        (page, index + 1)
                    };
                    let empty = portal::PolicyReply::FileSelectionPage {
                        transfer: transfer.clone(),
                        page,
                        offset,
                        next_page: candidate_page,
                        next_offset: candidate_offset,
                        paths: Vec::new(),
                        replacing: Vec::new(),
                        done: candidate_page == staging.output_pages,
                    };
                    let overhead = portal::encode_policy_reply(empty)
                        .expect("page metadata")
                        .len();
                    if overhead + content + added
                        > seeddesk_core::desktop_protocol::MAX_DESKTOP_SERVICE_MESSAGE_BYTES
                    {
                        break;
                    }
                    list.push(path.clone());
                    content += added;
                    next_page = candidate_page;
                    next_offset = candidate_offset;
                }
                if paths.is_empty() && replacing.is_empty() {
                    return portal_refusal(request, portal::Refusal::Limit);
                }
                let reply = portal::PolicyReply::FileSelectionPage {
                    transfer,
                    page,
                    offset,
                    next_page,
                    next_offset,
                    paths,
                    replacing,
                    done: next_page == staging.output_pages,
                };
                staging.last_pull = Some(reply.clone());
                portal_reply(request, reply)
            })
        }
        portal::PolicyCall::FailFileSelection {
            transfer, reason, ..
        } => {
            let Some(active) = chooser.transfer.as_mut().filter(|t| {
                t.id == transfer
                    && matches!(
                        t.phase,
                        FileSelectionPhase::Submitted | FileSelectionPhase::Refused { .. }
                    )
            }) else {
                return portal_refusal(request, portal::Refusal::InvalidState);
            };
            active.phase = FileSelectionPhase::Refused { reason: match reason {
                portal::Refusal::Limit => "This selection is too large to hand to the program in one answer.",
                _ => "SeedDesk could not prepare this selection for the program. Check the files and confirm again.",
            }.into() };
            SELECTION_STAGING.with(|held| discard_selection_staging(&mut held.borrow_mut()));
            let mut actions = vec![portal_reply(request, portal::PolicyReply::Accepted)];
            if let Some(waiter) = active.status_request.take() {
                if let FileSelectionPhase::Refused { reason } = &active.phase {
                    actions.push(chooser_unavailable(waiter, reason));
                }
            }
            desktop_actions(actions)
        }
        portal::PolicyCall::CompleteFileSelection { transfer, .. } => {
            let matched = chooser
                .transfer
                .as_ref()
                .is_some_and(|t| t.id == transfer && t.phase == FileSelectionPhase::Submitted);
            if !matched
                || !SELECTION_STAGING.with(|held| {
                    held.borrow()
                        .as_ref()
                        .is_some_and(|s| s.ticket == chooser.ticket && s.transfer == transfer)
                })
            {
                return portal_refusal(request, portal::Refusal::InvalidState);
            }
            let mut chooser = generation
                .portal_file_chooser
                .take()
                .expect("matched pending chooser");
            let waiter = chooser
                .transfer
                .as_mut()
                .and_then(|active| active.status_request.take());
            SELECTION_STAGING.with(|held| discard_selection_staging(&mut held.borrow_mut()));
            if let Some(window) = chooser.window {
                remember_accepted_file_selection(generation, chooser.ticket, window, transfer);
            }
            let mut actions = vec![portal_reply(request, portal::PolicyReply::Accepted)];
            if let Some(waiter) = waiter {
                actions.push(chooser_accepted(waiter));
            }
            desktop_actions(actions)
        }
        _ => unreachable!(),
    }
}
