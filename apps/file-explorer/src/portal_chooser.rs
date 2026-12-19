//! Portal file-chooser UI: receives requests and returns selections over the authenticated
//! application-service relay.
//! This window only reports which file was chosen; all access authority remains with the desktop
//! and portal.

use seeddesk_app_file_browser::file_question::{SelectedFiles, SelectionKind, SelectionReceipt};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// The environment slot a launch started to answer a desktop request arrives
/// with. It is generic on purpose: the ticket says which question it is.
pub const DESKTOP_REQUEST_ENV: &str = "SEEDDESK_DESKTOP_REQUEST";
/// What a ticket for *this* question begins with. A ticket for anything else
/// is not this window's business, and an ordinary launch has none at all.
pub const TICKET_PREFIX: &str = "file-chooser:";
/// The service name the relay body carries, and the revision of this
/// conversation. A desktop older or newer than this window answers by its
/// number rather than by guessing.
const SERVICE: &str = "file_chooser";
const VERSION: u32 = 1;

#[must_use]
pub fn ticket_in(value: &str) -> Option<&str> {
    value
        .strip_prefix(TICKET_PREFIX)
        .filter(|ticket| !ticket.is_empty())
        .map(|_| value)
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Asking {
    /// One file, or several when `multiple` is set.
    OpenFile,
    OpenFolder,
    SaveFile,
    /// A folder to write a set of already named files into.
    SaveFiles,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Filter {
    pub label: String,
    /// Portal filter rules: (0, glob pattern) or (1, media type).
    pub rules: Vec<(u32, String)>,
}

/// One extra question the asking program attached to the file question.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Choice {
    pub id: String,
    pub label: String,
    /// Empty means a plain yes-or-no whose selection is `"true"` or
    /// `"false"`; otherwise one of these `(id, label)` pairs is selected.
    pub options: Vec<(String, String)>,
    pub selected: String,
}

impl Choice {
    #[must_use]
    pub fn is_yes_or_no(&self) -> bool {
        self.options.is_empty()
    }

    #[must_use]
    pub fn is_yes(&self) -> bool {
        self.selected == "true"
    }

    /// Where the selected option stands in the list, or the first place when
    /// the selection names none of them.
    #[must_use]
    pub fn selected_index(&self) -> usize {
        self.options
            .iter()
            .position(|(id, _)| *id == self.selected)
            .unwrap_or(0)
    }

    #[must_use]
    pub fn selected_label(&self) -> &str {
        self.options
            .get(self.selected_index())
            .map_or("", |(_, label)| label.as_str())
    }

    pub fn select(&mut self, index: usize) {
        if let Some((id, _)) = self.options.get(index) {
            self.selected.clone_from(id);
        }
    }

    /// Move to the next option, or turn a yes-or-no over.
    pub fn advance(&mut self) {
        self.step(1);
    }

    /// Move to the previous one. A yes-or-no has only the two, so this turns
    /// it over as well.
    pub fn retreat(&mut self) {
        self.step(-1);
    }

    fn step(&mut self, by: isize) {
        if self.options.is_empty() {
            self.selected = if self.selected == "true" {
                "false"
            } else {
                "true"
            }
            .to_owned();
            return;
        }
        let count = self.options.len();
        let next = (self.selected_index() as isize + by).rem_euclid(count as isize) as usize;
        self.select(next);
    }
}

/// One place the asking application keeps itself, offered beside the
/// filesystem: Notepad's own saved files, the files an app opened lately.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Place {
    pub label: String,
    pub when_empty: String,
    pub items: Vec<Item>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Item {
    pub id: String,
    pub label: String,
    pub detail: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Question {
    pub title: String,
    /// The word on the button that finishes, without a mnemonic marker.
    pub accept: String,
    /// One plain sentence naming who is asking. The person is about to hand a
    /// file to a program, so which program it is belongs on the screen.
    pub asking_line: String,
    pub asking: Asking,
    pub multiple: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub selection_receipts: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub confirm_broad_folder: bool,
    /// Real paths of SeedDesk's own places, for confined askers only.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub seeddesk_places: Vec<Vec<u8>>,
    /// Kept places this confined asker already has permission for.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub kept_places: Vec<Vec<u8>>,
    /// The names a [`Asking::SaveFiles`] request will write into the folder
    /// that is chosen, exactly as the asking program supplied them. The
    /// desktop joins them to that folder itself; they are here so the person
    /// can be told which of them a folder already holds.
    #[serde(default)]
    pub save_files: Vec<Vec<u8>>,
    pub folder: Vec<u8>,
    /// The name a save starts with. Empty when there is no suggestion.
    pub name: String,
    pub filters: Vec<Filter>,
    /// Which of `filters` to start on. Out of range means the first.
    pub active_filter: usize,
    pub choices: Vec<Choice>,
    /// The asking application's own places. Only one of SeedDesk's own
    /// applications offers any.
    #[serde(default)]
    pub places: Vec<Place>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub place_sources: Vec<PlaceSource>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PlaceSource {
    pub place: usize,
    pub status: Option<String>,
    pub retry: bool,
    pub busy: bool,
    pub revision: u64,
}

impl Question {
    /// The named start folder. Its availability is checked by the browser's
    /// listing reader after the chooser exists.
    #[must_use]
    pub fn folder_path(&self) -> PathBuf {
        use std::os::unix::ffi::OsStrExt;
        PathBuf::from(std::ffi::OsStr::from_bytes(&self.folder))
    }
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
struct Call<'a> {
    service: &'static str,
    version: u32,
    ticket: &'a str,
    operation: Operation<'a>,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
enum Operation<'a> {
    Claim,
    RefreshPlaces {
        #[serde(skip_serializing_if = "is_false")]
        reconcile: bool,
    },
    WatchPlaces,
    RetryPlace {
        place: usize,
    },
    Capabilities,
    Begin {
        transfer: &'a str,
        choices: &'a [(String, String)],
        filter: usize,
    },
    Append {
        transfer: &'a str,
        sequence: usize,
        paths: &'a [Vec<u8>],
        replacing: &'a [Vec<u8>],
    },
    Submit {
        transfer: &'a str,
        pages: usize,
    },
    Status {
        transfer: &'a str,
    },
    Choose {
        paths: &'a [Vec<u8>],
        choices: &'a [(String, String)],
        filter: usize,
        replacing: &'a [Vec<u8>],
        #[serde(skip_serializing_if = "no_receipts")]
        receipts: &'a [SelectionReceipt],
    },
    ConfirmAcquired {
        selection: u64,
        acquisition: u64,
    },
    ChooseItem {
        place: usize,
        id: &'a str,
    },
    Cancel,
}

#[derive(Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(tag = "result", rename_all = "snake_case", deny_unknown_fields)]
enum Reply {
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
        question: Box<Question>,
    },
    Accepted {
        version: u32,
    },
    Unavailable {
        version: u32,
        reason: String,
    },
}

pub fn claim(ticket: &str) -> Result<Question, String> {
    claim_with(ticket, seeddesk_app_file_browser::desktop_service::call)
}

fn no_receipts(receipts: &&[SelectionReceipt]) -> bool {
    receipts.is_empty()
}

fn is_false(value: &bool) -> bool {
    !*value
}

fn reconcile_places_with(
    ticket: &str,
    call: impl FnOnce(&[u8]) -> Result<Vec<u8>, String>,
) -> Result<Question, String> {
    match exchange(ticket, Operation::RefreshPlaces { reconcile: true }, call)? {
        Reply::Asked { question, .. } => Ok(*question),
        Reply::Unavailable { reason, .. } => Err(reason),
        _ => Err(crate::chooser_locale::text("SeedDesk did not return the updated lists.").into()),
    }
}
pub fn reconcile_places(ticket: &str) -> Result<Question, String> {
    reconcile_places_with(ticket, seeddesk_app_file_browser::desktop_service::call)
}

pub fn watch_places(
    ticket: &str,
) -> Result<seeddesk_app_file_browser::desktop_service::Subscription, String> {
    let body = serde_json::to_vec(&Call {
        service: SERVICE,
        version: VERSION,
        ticket,
        operation: Operation::WatchPlaces,
    })
    .map_err(|error| {
        crate::chooser_locale::detail("The list watch could not be prepared.", &error.to_string())
    })?;
    seeddesk_app_file_browser::desktop_service::subscribe(&body)
}

pub fn place_notification(body: &[u8]) -> Result<Question, String> {
    match serde_json::from_slice::<Reply>(body).map_err(|error| {
        crate::chooser_locale::detail(
            "SeedDesk's list update could not be read.",
            &error.to_string(),
        )
    })? {
        Reply::Asked {
            version: VERSION,
            question,
        } => Ok(*question),
        Reply::Unavailable { reason, .. } => Err(reason),
        _ => Err(crate::chooser_locale::text("SeedDesk did not return the updated lists.").into()),
    }
}

pub fn retry_place(ticket: &str, place: usize) -> Result<(), String> {
    accepted(exchange(
        ticket,
        Operation::RetryPlace { place },
        seeddesk_app_file_browser::desktop_service::call,
    )?)
}

fn claim_with(
    ticket: &str,
    call: impl FnOnce(&[u8]) -> Result<Vec<u8>, String>,
) -> Result<Question, String> {
    match exchange(ticket, Operation::Claim, call)? {
        Reply::Asked { question, .. } => Ok(*question),
        Reply::Unavailable { reason, .. } => Err(reason),
        _ => Err(crate::chooser_locale::text(
            "SeedDesk answered something else about this file request.",
        )
        .to_owned()),
    }
}

/// `replacing` names only the destinations the user was prompted about and agreed to overwrite;
/// empty otherwise.
pub fn choose(
    ticket: &str,
    paths: &[Vec<u8>],
    choices: &[(String, String)],
    filter: usize,
    replacing: &[Vec<u8>],
) -> Result<(), Failure> {
    choose_with(
        ticket,
        paths,
        choices,
        filter,
        replacing,
        seeddesk_app_file_browser::desktop_service::call_for_answer,
    )
}

/// Run on the existing acceptance worker. Files remain open through the
/// producer's post-acquisition confirmation and the final desktop answer.
/// The ordinary paged path stays unchanged.
pub fn choose_selected(
    ticket: &str,
    paths: &[Vec<u8>],
    choices: &[(String, String)],
    filter: usize,
    kind: SelectionKind,
) -> Result<(), Failure> {
    let mut line = None;
    choose_selected_with(
        ticket,
        paths,
        choices,
        filter,
        kind,
        |exchange| match exchange {
            SelectionExchange::Submit(body) => {
                line = Some(
                    seeddesk_app_file_browser::desktop_service::subscribe(body).map_err(
                        seeddesk_app_file_browser::desktop_service::NoAnswer::StillWorking,
                    )?,
                );
                line.as_mut()
                    .expect("submitted choice")
                    .next_message()
                    .map(<[u8]>::to_vec)
                    .map_err(seeddesk_app_file_browser::desktop_service::NoAnswer::StillWorking)
            }
            SelectionExchange::Confirm(body) => {
                seeddesk_app_file_browser::desktop_service::call_for_answer(body)
            }
            SelectionExchange::Wait => line
                .as_mut()
                .expect("submitted choice")
                .next_message()
                .map(<[u8]>::to_vec)
                .map_err(seeddesk_app_file_browser::desktop_service::NoAnswer::StillWorking),
        },
    )
}

enum SelectionExchange<'a> {
    Submit(&'a [u8]),
    Confirm(&'a [u8]),
    Wait,
}

fn choose_selected_with(
    ticket: &str,
    paths: &[Vec<u8>],
    choices: &[(String, String)],
    filter: usize,
    kind: SelectionKind,
    mut exchange: impl FnMut(
        SelectionExchange<'_>,
    )
        -> Result<Vec<u8>, seeddesk_app_file_browser::desktop_service::NoAnswer>,
) -> Result<(), Failure> {
    use std::os::unix::ffi::OsStringExt;
    let paths_on_disk = paths
        .iter()
        .map(|bytes| PathBuf::from(std::ffi::OsString::from_vec(bytes.clone())))
        .collect::<Vec<_>>();
    let selected = SelectedFiles::capture(&paths_on_disk, kind, filter).map_err(|error| {
        Failure::Refused(format!(
            "The selected objects could not be accepted: {error}"
        ))
    })?;
    let result = terminal(
        ticket,
        Operation::Choose {
            paths,
            choices,
            filter,
            replacing: &[],
            receipts: selected.files(),
        },
        |body| confirm_selection_with(ticket, body, &mut exchange),
    );
    drop(selected);
    result
}

fn confirm_selection_with(
    ticket: &str,
    body: &[u8],
    exchange: &mut impl FnMut(
        SelectionExchange<'_>,
    )
        -> Result<Vec<u8>, seeddesk_app_file_browser::desktop_service::NoAnswer>,
) -> Result<Vec<u8>, seeddesk_app_file_browser::desktop_service::NoAnswer> {
    use seeddesk_app_file_browser::desktop_service::NoAnswer;
    let challenge = exchange(SelectionExchange::Submit(body))?;
    let (selection, acquisition) = match serde_json::from_slice::<Reply>(&challenge) {
        Ok(Reply::ConfirmAcquired {
            version: VERSION,
            selection,
            acquisition,
        }) if selection != 0 && acquisition != 0 && selection != acquisition => {
            (selection, acquisition)
        }
        Ok(Reply::Unavailable {
            version: VERSION, ..
        }) => return Ok(challenge),
        _ => {
            return Err(NoAnswer::StillWorking(
                "The producer was not asked to confirm its retained files after acquisition."
                    .into(),
            ))
        }
    };
    // Keep SelectedFiles alive through ConfirmAcquired so the desktop does not observe producer
    // closure early.
    let confirmation = packet(
        ticket,
        Operation::ConfirmAcquired {
            selection,
            acquisition,
        },
    )
    .map_err(|error| NoAnswer::StillWorking(error.to_string()))?;
    let answer = exchange(SelectionExchange::Confirm(&confirmation))?;
    match serde_json::from_slice::<Reply>(&answer) {
        Ok(Reply::Accepted { version: VERSION }) => exchange(SelectionExchange::Wait),
        Ok(Reply::Unavailable {
            version: VERSION, ..
        }) => Ok(answer),
        _ => Err(NoAnswer::StillWorking(
            "The selected-object confirmation was not acknowledged.".into(),
        )),
    }
}

pub fn choose_item(ticket: &str, place: usize, id: &str) -> Result<(), Failure> {
    terminal(
        ticket,
        Operation::ChooseItem { place, id },
        seeddesk_app_file_browser::desktop_service::call_for_answer,
    )
}

pub fn cancel(ticket: &str) -> Result<(), Failure> {
    terminal(
        ticket,
        Operation::Cancel,
        seeddesk_app_file_browser::desktop_service::call_for_answer,
    )
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Failure {
    Refused(String),
    #[cfg(test)]
    Uncertain(String),
    OwnedRefused(seeddesk_app_file_browser::regional::OwnedMessage),
    OwnedUncertain(seeddesk_app_file_browser::regional::OwnedMessage),
}

impl Failure {
    pub fn refused_message(key: &'static str) -> Self {
        Self::OwnedRefused(crate::chooser_locale::owned(key))
    }
    pub fn uncertain_message(key: &'static str) -> Self {
        Self::OwnedUncertain(crate::chooser_locale::owned(key))
    }
    pub fn uncertain(&self) -> bool {
        #[cfg(test)]
        if matches!(self, Self::Uncertain(_)) {
            return true;
        }
        matches!(self, Self::OwnedUncertain(_))
    }
    pub fn owned_message(&self) -> Option<&seeddesk_app_file_browser::regional::OwnedMessage> {
        match self {
            Self::OwnedRefused(message) | Self::OwnedUncertain(message) => Some(message),
            _ => None,
        }
    }
    pub fn reason(&self) -> std::borrow::Cow<'_, str> {
        match self {
            Self::Refused(reason) => std::borrow::Cow::Borrowed(reason),
            #[cfg(test)]
            Self::Uncertain(reason) => std::borrow::Cow::Borrowed(reason),
            Self::OwnedRefused(message) | Self::OwnedUncertain(message) => std::borrow::Cow::Owned(
                seeddesk_app_file_browser::regional::render_message(message)
                    .unwrap_or_else(|error| error),
            ),
        }
    }
}
impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Refused(reason) => f.write_str(reason),
            #[cfg(test)]
            Self::Uncertain(reason) => f.write_str(reason),
            Self::OwnedRefused(message) | Self::OwnedUncertain(message) => f.write_str(
                &message
                    .render(seeddesk_app_file_browser::regional::Language::English)
                    .unwrap_or_else(|error| error),
            ),
        }
    }
}

const MAX_RELAY_BODY: usize = 64 * 1024;
const TOO_LARGE: &str = "This selection is too large to hand to the program in one answer. Choose fewer files and try again.";
const RETRY_ANSWER: &str = "SeedDesk did not answer in time; confirm again.";

fn unconfirmed(terminal: bool, reason: &str) -> Failure {
    eprintln!("file-explorer: unanswered selection request: {reason}");
    if terminal {
        Failure::uncertain_message("SeedDesk did not confirm this answer. It may still be working.")
    } else {
        Failure::refused_message(RETRY_ANSWER)
    }
}

fn terminal(
    ticket: &str,
    operation: Operation<'_>,
    call: impl FnOnce(&[u8]) -> Result<Vec<u8>, seeddesk_app_file_browser::desktop_service::NoAnswer>,
) -> Result<(), Failure> {
    let receipt_selection =
        matches!(&operation, Operation::Choose { receipts, .. } if !receipts.is_empty());
    let grants_consent = matches!(
        operation,
        Operation::Choose { .. } | Operation::ChooseItem { .. }
    );
    let body = serde_json::to_vec(&Call {
        service: SERVICE,
        version: VERSION,
        ticket,
        operation,
    })
    .map_err(|_| {
        Failure::refused_message("File Explorer could not prepare its answer to this file request.")
    })?;
    if body.len() > MAX_RELAY_BODY {
        return Err(if receipt_selection {
            Failure::Refused("This selected-object answer exceeds the private chooser relay's 64 KiB message limit. No selection was returned; request separate batches.".into())
        } else {
            Failure::refused_message(TOO_LARGE)
        });
    }
    let answer = call(&body).map_err(|reason| unconfirmed(grants_consent, &reason.to_string()))?;
    match serde_json::from_slice::<Reply>(&answer) {
        Ok(Reply::Accepted { version }) if version == VERSION => Ok(()),
        Ok(Reply::Unavailable { version, reason }) if version == VERSION => {
            Err(Failure::Refused(reason))
        }
        _ => Err(unconfirmed(
            grants_consent,
            "unexpected terminal acknowledgement",
        )),
    }
}

fn packet(ticket: &str, operation: Operation<'_>) -> Result<Vec<u8>, Failure> {
    let body = serde_json::to_vec(&Call {
        service: SERVICE,
        version: VERSION,
        ticket,
        operation,
    })
    .map_err(|_| Failure::refused_message("File Explorer could not prepare this selection."))?;
    if body.len() > MAX_RELAY_BODY {
        return Err(Failure::refused_message(TOO_LARGE));
    }
    Ok(body)
}
fn paged_exchange(
    ticket: &str,
    operation: Operation<'_>,
    call: &mut impl FnMut(
        &[u8],
    ) -> Result<Vec<u8>, seeddesk_app_file_browser::desktop_service::NoAnswer>,
) -> Result<Reply, Failure> {
    let terminal = matches!(
        operation,
        Operation::Submit { .. } | Operation::Status { .. }
    );
    let capabilities = matches!(operation, Operation::Capabilities);
    let body = packet(ticket, operation)?;
    let answer = call(&body).map_err(|reason| unconfirmed(terminal, &reason.to_string()))?;
    let reply: Reply = serde_json::from_slice(&answer)
        .map_err(|reason| unconfirmed(terminal, &reason.to_string()))?;
    let version = match &reply {
        Reply::Asked { version, .. }
        | Reply::ConfirmAcquired { version, .. }
        | Reply::Accepted { version }
        | Reply::Unavailable { version, .. }
        | Reply::Capabilities { version, .. }
        | Reply::Acknowledged { version, .. }
        | Reply::Pending { version, .. } => *version,
    };
    if version != VERSION {
        return Err(unconfirmed(terminal, "unexpected selection reply version"));
    }
    match reply {
        Reply::Unavailable { reason, .. } if !capabilities => Err(Failure::Refused(reason)),
        reply => Ok(reply),
    }
}
pub(super) fn choose_with(
    ticket: &str,
    paths: &[Vec<u8>],
    choices: &[(String, String)],
    filter: usize,
    replacing: &[Vec<u8>],
    mut call: impl FnMut(&[u8]) -> Result<Vec<u8>, seeddesk_app_file_browser::desktop_service::NoAnswer>,
) -> Result<(), Failure> {
    let paged = match paged_exchange(ticket, Operation::Capabilities, &mut call)? {
        Reply::Capabilities {
            paged_selection, ..
        } => paged_selection,
        // Only an explicit Unavailable refusal permits legacy fallback; unexpected replies must
        // fail.
        Reply::Unavailable { .. } => false,
        _ => return Err(unconfirmed(false, "unexpected capabilities reply")),
    };
    if !paged {
        return terminal(
            ticket,
            Operation::Choose {
                paths,
                choices,
                filter,
                replacing,
                receipts: &[],
            },
            call,
        );
    }
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let transfer = format!(
        "{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    );
    match paged_exchange(
        ticket,
        Operation::Begin {
            transfer: &transfer,
            choices,
            filter,
        },
        &mut call,
    )? {
        Reply::Pending { transfer: id, .. } if id == transfer => {}
        _ => return Err(unconfirmed(false, "unexpected Begin acknowledgement")),
    }
    let mut sequence = 0;
    for (items, approvals) in [(paths, false), (replacing, true)] {
        let mut offset = 0;
        while offset < items.len() {
            let empty = packet(
                ticket,
                Operation::Append {
                    transfer: &transfer,
                    sequence,
                    paths: &[],
                    replacing: &[],
                },
            )?
            .len();
            let mut size = empty;
            let mut end = offset;
            while end < items.len() {
                let added = serde_json::to_vec(&items[end]).expect("byte path").len()
                    + usize::from(end != offset);
                if size + added > MAX_RELAY_BODY {
                    break;
                }
                size += added;
                end += 1;
            }
            if end == offset {
                return Err(Failure::refused_message(TOO_LARGE));
            }
            let page = &items[offset..end];
            let operation = Operation::Append {
                transfer: &transfer,
                sequence,
                paths: if approvals { &[] } else { page },
                replacing: if approvals { page } else { &[] },
            };
            match paged_exchange(ticket, operation, &mut call)? {
                Reply::Acknowledged {
                    transfer: id,
                    sequence: ack,
                    ..
                } if id == transfer && ack == sequence => {}
                _ => return Err(unconfirmed(false, "unexpected Append acknowledgement")),
            }
            sequence += 1;
            offset = end;
        }
    }
    // Submit is non-idempotent: never retry on an uncertain reply; poll Status instead.
    match paged_exchange(
        ticket,
        Operation::Submit {
            transfer: &transfer,
            pages: sequence,
        },
        &mut call,
    ) {
        Ok(Reply::Accepted { .. }) => return Ok(()),
        Ok(Reply::Pending { transfer: id, .. }) if id == transfer => {}
        Err(error) if error.uncertain() => {}
        Err(error) => return Err(error),
        _ => {
            return Err(Failure::uncertain_message(
                "SeedDesk did not confirm this selection submission.",
            ))
        }
    }
    loop {
        // Status socket timeout cancels only that query, not the selection, so polling can
        // continue.
        let body = packet(
            ticket,
            Operation::Status {
                transfer: &transfer,
            },
        )?;
        let answer = match call(&body) {
            Ok(answer) => answer,
            Err(seeddesk_app_file_browser::desktop_service::NoAnswer::StillWorking(_)) => continue,
            Err(seeddesk_app_file_browser::desktop_service::NoAnswer::Unreachable(_)) => {
                return Err(Failure::uncertain_message(
                    "SeedDesk did not confirm this selection outcome.",
                ))
            }
        };
        match serde_json::from_slice::<Reply>(&answer) {
            Ok(Reply::Accepted { version }) if version == VERSION => return Ok(()),
            Ok(Reply::Unavailable { version, reason }) if version == VERSION => {
                return Err(Failure::Refused(reason))
            }
            _ => {
                return Err(Failure::uncertain_message(
                    "SeedDesk did not confirm this selection outcome.",
                ))
            }
        }
    }
}

fn accepted(reply: Reply) -> Result<(), String> {
    match reply {
        Reply::Accepted { .. } => Ok(()),
        Reply::Unavailable { reason, .. } => Err(reason),
        _ => Err(crate::chooser_locale::text(
            "SeedDesk answered something else about this file request.",
        )
        .to_owned()),
    }
}

fn exchange(
    ticket: &str,
    operation: Operation<'_>,
    call: impl FnOnce(&[u8]) -> Result<Vec<u8>, String>,
) -> Result<Reply, String> {
    let body = serde_json::to_vec(&Call {
        service: SERVICE,
        version: VERSION,
        ticket,
        operation,
    })
    .map_err(|error| {
        eprintln!("file-explorer: cannot prepare a file-request message: {error}");
        crate::chooser_locale::text(
            "File Explorer could not prepare its answer to this file request.",
        )
        .to_owned()
    })?;
    let answer = call(&body).map_err(|reason| {
        eprintln!("file-explorer: the desktop refused a file-request message: {reason}");
        crate::chooser_locale::text("SeedDesk could not be reached about this file request.")
            .to_owned()
    })?;
    let reply = serde_json::from_slice::<Reply>(&answer).map_err(|error| {
        eprintln!("file-explorer: invalid answer to a file-request message: {error}");
        crate::chooser_locale::text(
            "SeedDesk answered this file request in a way File Explorer does not understand.",
        )
        .to_owned()
    })?;
    let version = match &reply {
        Reply::Asked { version, .. }
        | Reply::ConfirmAcquired { version, .. }
        | Reply::Accepted { version }
        | Reply::Unavailable { version, .. }
        | Reply::Capabilities { version, .. }
        | Reply::Acknowledged { version, .. }
        | Reply::Pending { version, .. } => *version,
    };
    if version != VERSION {
        return Err(crate::chooser_locale::text(
            "This SeedDesk answers file requests differently than File Explorer expects.",
        )
        .to_owned());
    }
    Ok(reply)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn place_refresh_accepts_only_its_snapshot_and_retry_requires_a_control_acknowledgement() {
        let expected = question();
        let snapshot = Reply::Asked {
            version: VERSION,
            question: Box::new(expected.clone()),
        };
        let read = reconcile_places_with("source-ticket", |body| {
            let sent: serde_json::Value = serde_json::from_slice(body).unwrap();
            assert_eq!(sent["ticket"], "source-ticket");
            assert_eq!(sent["operation"]["operation"], "refresh_places");
            assert_eq!(sent["operation"]["reconcile"], true);
            Ok(serde_json::to_vec(&snapshot).unwrap())
        })
        .unwrap();
        assert_eq!(read, expected);
        assert_eq!(
            place_notification(&serde_json::to_vec(&snapshot).unwrap()).unwrap(),
            expected
        );
        let watch = serde_json::to_value(Call {
            service: SERVICE,
            version: VERSION,
            ticket: "source-ticket",
            operation: Operation::WatchPlaces,
        })
        .unwrap();
        assert_eq!(watch["operation"]["operation"], "watch_places");
        let reconciliation = serde_json::to_value(Call {
            service: SERVICE,
            version: VERSION,
            ticket: "source-ticket",
            operation: Operation::RefreshPlaces { reconcile: true },
        })
        .unwrap();
        assert_eq!(reconciliation["operation"]["reconcile"], true);
        for reply in [
            Reply::Capabilities {
                version: VERSION,
                paged_selection: true,
            },
            Reply::Acknowledged {
                version: VERSION,
                transfer: "other-operation".into(),
                sequence: 0,
            },
            Reply::Pending {
                version: VERSION,
                transfer: "other-operation".into(),
            },
            Reply::Accepted { version: VERSION },
        ] {
            assert!(reconcile_places_with("source-ticket", |_| Ok(
                serde_json::to_vec(&reply).unwrap()
            ))
            .is_err());
            if !matches!(reply, Reply::Accepted { .. }) {
                assert!(
                    accepted(reply).is_err(),
                    "selection progress never acknowledges a source Retry"
                );
            }
        }
        let refused = Reply::Unavailable {
            version: VERSION,
            reason: "The source owner has closed.".into(),
        };
        assert_eq!(
            reconcile_places_with("source-ticket", |_| Ok(
                serde_json::to_vec(&refused).unwrap()
            )),
            Err("The source owner has closed.".into())
        );
        assert_eq!(
            accepted(refused),
            Err("The source owner has closed.".into())
        );
        assert_eq!(accepted(Reply::Accepted { version: VERSION }), Ok(()));
    }

    fn question() -> Question {
        Question {
            title: "Open a file".to_owned(),
            accept: "Open".to_owned(),
            asking_line: "Asked for by firefox (process 42).".to_owned(),
            asking: Asking::OpenFile,
            multiple: true,
            selection_receipts: false,
            confirm_broad_folder: false,
            seeddesk_places: Vec::new(),
            kept_places: Vec::new(),
            save_files: Vec::new(),
            folder: b"/home/person".to_vec(),
            name: String::new(),
            filters: vec![Filter {
                label: "Text documents".to_owned(),
                rules: vec![(0, "*.txt".to_owned())],
            }],
            active_filter: 0,
            choices: vec![Choice {
                id: "encoding".to_owned(),
                label: "Encoding".to_owned(),
                options: vec![
                    ("utf8".to_owned(), "Unicode".to_owned()),
                    ("latin1".to_owned(), "Latin-1".to_owned()),
                ],
                selected: "utf8".to_owned(),
            }],
            places: Vec::new(),
            place_sources: Vec::new(),
        }
    }

    #[test]
    fn paged_choices_fill_actual_packets_and_resolve_a_lost_submit_acknowledgement() {
        for count in [31, 32, 33, 100] {
            let paths: Vec<_> = (0..count)
                .map(|i| {
                    let mut path = format!("/folder/{i:03}/").into_bytes();
                    path.extend(vec![255; 2000]);
                    path
                })
                .collect();
            let mut received = Vec::new();
            let mut sequence = 0;
            let mut transfer = String::new();
            let mut submitted = false;
            choose_with("file-chooser:abcd", &paths, &[], 0, &[], |body| {
                assert!(body.len() <= MAX_RELAY_BODY);
                let call: serde_json::Value = serde_json::from_slice(body).unwrap();
                let op = &call["operation"];
                let reply = match op["operation"].as_str().unwrap() {
                    "capabilities" => Reply::Capabilities {
                        version: VERSION,
                        paged_selection: true,
                    },
                    "begin" => {
                        transfer = op["transfer"].as_str().unwrap().into();
                        Reply::Pending {
                            version: VERSION,
                            transfer: transfer.clone(),
                        }
                    }
                    "append" => {
                        assert_eq!(op["sequence"], sequence);
                        sequence += 1;
                        received.extend(
                            serde_json::from_value::<Vec<Vec<u8>>>(op["paths"].clone()).unwrap(),
                        );
                        Reply::Acknowledged {
                            version: VERSION,
                            transfer: transfer.clone(),
                            sequence: sequence - 1,
                        }
                    }
                    "submit" => {
                        assert!(!submitted);
                        submitted = true;
                        assert_eq!(op["pages"], sequence);
                        return Err(
                            seeddesk_app_file_browser::desktop_service::NoAnswer::StillWorking(
                                "lost acknowledgement".into(),
                            ),
                        );
                    }
                    "status" => {
                        assert!(submitted);
                        Reply::Accepted { version: VERSION }
                    }
                    _ => panic!("unexpected operation"),
                };
                Ok(serde_json::to_vec(&reply).unwrap())
            })
            .unwrap();
            assert_eq!(received, paths);
            assert!(sequence > 1);
        }
    }

    #[test]
    fn single_packet_boundaries_and_old_generation_refusals_preserve_exact_paths() {
        let ticket = "file-chooser:abcd";
        for limit in [MAX_RELAY_BODY - 1, MAX_RELAY_BODY, MAX_RELAY_BODY + 1] {
            let mut paths: Vec<_> = (0..4)
                .map(|_| {
                    let mut p = vec![255; 4096];
                    p[0] = b'/';
                    p
                })
                .collect();
            let size = |paths: &[Vec<u8>]| {
                serde_json::to_vec(&Call {
                    service: SERVICE,
                    version: VERSION,
                    ticket,
                    operation: Operation::Choose {
                        paths,
                        choices: &[],
                        filter: 0,
                        replacing: &[],
                        receipts: &[],
                    },
                })
                .unwrap()
                .len()
            };
            while size(&paths) > limit + 3 {
                paths.last_mut().unwrap().pop();
            }
            let mut index = 1;
            while size(&paths) > limit {
                paths[0][index] = b'a';
                index += 1;
            }
            assert_eq!(size(&paths), limit);
            let mut sent = 0;
            let result = choose_with(ticket, &paths, &[], 0, &[], |body| {
                let call: serde_json::Value = serde_json::from_slice(body).unwrap();
                if call["operation"]["operation"] == "capabilities" {
                    return Ok(serde_json::to_vec(&Reply::Unavailable {
                        version: VERSION,
                        reason: "older generation".into(),
                    })
                    .unwrap());
                }
                sent += 1;
                assert!(body.len() <= MAX_RELAY_BODY);
                assert_eq!(
                    call["operation"]["paths"],
                    serde_json::to_value(&paths).unwrap()
                );
                Ok(serde_json::to_vec(&Reply::Accepted { version: VERSION }).unwrap())
            });
            if limit <= MAX_RELAY_BODY {
                assert_eq!(result, Ok(()));
                assert_eq!(sent, 1);
            } else {
                assert!(result
                    .as_ref()
                    .err()
                    .is_some_and(|error| !error.uncertain()));
                assert_eq!(sent, 0);
            }
        }
    }

    #[test]
    fn only_a_file_question_ticket_is_this_windows_business() {
        assert_eq!(ticket_in("file-chooser:abcd"), Some("file-chooser:abcd"));
        assert_eq!(ticket_in("file-chooser:"), None);
        assert_eq!(ticket_in("print:abcd"), None);
        assert_eq!(ticket_in(""), None);
    }

    #[test]
    fn terminal_refusals_and_uncertain_outcomes_are_distinct_and_large_bodies_are_not_sent() {
        let ticket = "file-chooser:abcd";
        for count in [31, 32, 33] {
            let paths = (0..count)
                .map(|i| format!("/tmp/file-{i}").into_bytes())
                .collect::<Vec<_>>();
            assert_eq!(
                terminal(
                    ticket,
                    Operation::Choose {
                        paths: &paths,
                        choices: &[],
                        filter: 0,
                        replacing: &[],
                        receipts: &[],
                    },
                    |body| {
                        let sent: serde_json::Value = serde_json::from_slice(body).unwrap();
                        assert_eq!(sent["operation"]["paths"].as_array().unwrap().len(), count);
                        Ok(serde_json::to_vec(&Reply::Accepted { version: VERSION }).unwrap())
                    }
                ),
                Ok(())
            );
        }
        assert_eq!(
            terminal(ticket, Operation::Cancel, |_| Ok(serde_json::to_vec(
                &Reply::Unavailable {
                    version: VERSION,
                    reason: "Refused".into()
                }
            )
            .unwrap())),
            Err(Failure::Refused("Refused".into()))
        );
        assert!(matches!(
            terminal(ticket, Operation::Cancel, |_| Err(
                seeddesk_app_file_browser::desktop_service::NoAnswer::StillWorking(
                    "lost reply".into()
                )
            )),
            Err(Failure::Refused(_) | Failure::OwnedRefused(_))
        ));
        assert!(matches!(
            terminal(
                ticket,
                Operation::ChooseItem {
                    place: 0,
                    id: "one"
                },
                |_| Err(
                    seeddesk_app_file_browser::desktop_service::NoAnswer::StillWorking(
                        "lost reply".into()
                    )
                )
            ),
            Err(Failure::Uncertain(_) | Failure::OwnedUncertain(_))
        ));
        let paths = vec![vec![255; 17000]];
        assert!(matches!(
            terminal(
                ticket,
                Operation::Choose {
                    paths: &paths,
                    choices: &[],
                    filter: 0,
                    replacing: &[],
                    receipts: &[],
                },
                |_| panic!("a known oversized request is not sent")
            ),
            Err(Failure::Refused(_) | Failure::OwnedRefused(_))
        ));
    }

    #[test]
    fn unanswered_negotiation_and_staging_are_retryable_without_legacy_submission() {
        use seeddesk_app_file_browser::desktop_service::NoAnswer;
        for lost in ["capabilities", "begin", "append"] {
            let mut calls = Vec::new();
            let result = choose_with(
                "file-chooser:abcd",
                &[b"/one".to_vec()],
                &[],
                0,
                &[],
                |body| {
                    let call: serde_json::Value = serde_json::from_slice(body).unwrap();
                    let op = &call["operation"];
                    let name = op["operation"].as_str().unwrap();
                    calls.push(name.to_owned());
                    if name == lost {
                        return Err(NoAnswer::StillWorking("unanswered".into()));
                    }
                    let reply = match name {
                        "capabilities" => Reply::Capabilities {
                            version: VERSION,
                            paged_selection: true,
                        },
                        "begin" => Reply::Pending {
                            version: VERSION,
                            transfer: op["transfer"].as_str().unwrap().into(),
                        },
                        _ => panic!("an unanswered stage must stop this attempt"),
                    };
                    Ok(serde_json::to_vec(&reply).unwrap())
                },
            );
            assert_eq!(result, Err(Failure::refused_message(RETRY_ANSWER)));
            assert_eq!(calls.last().unwrap(), lost);
            assert!(!calls
                .iter()
                .any(|name| name == "choose" || name == "submit"));
        }
    }

    #[test]
    fn a_claim_carries_the_ticket_and_answers_the_question() {
        let answered = claim_with("file-chooser:abcd", |body| {
            let sent = serde_json::from_slice::<serde_json::Value>(body).unwrap();
            assert_eq!(sent["service"], "file_chooser");
            assert_eq!(sent["version"], 1);
            assert_eq!(sent["ticket"], "file-chooser:abcd");
            assert_eq!(sent["operation"]["operation"], "claim");
            Ok(serde_json::to_vec(&Reply::Asked {
                version: VERSION,
                question: Box::new(question()),
            })
            .unwrap())
        })
        .unwrap();
        assert_eq!(answered, question());
        assert_eq!(answered.folder_path(), PathBuf::from("/home/person"));
    }

    #[test]
    fn a_refusal_is_reported_in_the_desktops_own_words() {
        let refused = claim_with("file-chooser:abcd", |_| {
            Ok(serde_json::to_vec(&Reply::Unavailable {
                version: VERSION,
                reason: "That file request is no longer waiting.".to_owned(),
            })
            .unwrap())
        })
        .unwrap_err();
        assert_eq!(refused, "That file request is no longer waiting.");
    }

    #[test]
    fn an_answer_from_another_revision_is_refused_rather_than_guessed() {
        let refused = claim_with("file-chooser:abcd", |_| {
            Ok(serde_json::to_vec(&Reply::Asked {
                version: VERSION + 1,
                question: Box::new(question()),
            })
            .unwrap())
        })
        .unwrap_err();
        assert!(refused.contains("differently"), "{refused}");
    }

    #[test]
    fn an_item_of_the_apps_own_is_answered_by_its_place_and_id() {
        let reply = exchange(
            "file-chooser:abcd",
            Operation::ChooseItem {
                place: 1,
                id: "note-7",
            },
            |body| {
                let sent = serde_json::from_slice::<serde_json::Value>(body).unwrap();
                assert_eq!(
                    sent["operation"],
                    serde_json::json!({"operation": "choose_item", "place": 1, "id": "note-7"})
                );
                Ok(serde_json::to_vec(&Reply::Accepted { version: VERSION }).unwrap())
            },
        )
        .unwrap();
        assert_eq!(accepted(reply), Ok(()));

        let mut sent = serde_json::to_value(question()).unwrap();
        sent.as_object_mut().unwrap().remove("places");
        let older: Question = serde_json::from_value(sent).unwrap();
        assert!(older.places.is_empty());
    }

    #[test]
    fn confirm_broad_folder_round_trips_and_defaults_to_false() {
        let mut broad = question();
        broad.asking = Asking::OpenFolder;
        broad.confirm_broad_folder = true;
        broad.seeddesk_places = vec![b"/home/person/SeedDesk".to_vec()];
        broad.kept_places = vec![b"/home/person".to_vec()];
        let encoded = serde_json::to_value(&broad).unwrap();
        assert_eq!(encoded["confirm_broad_folder"], true);
        let decoded: Question = serde_json::from_value(encoded).unwrap();
        assert!(decoded.confirm_broad_folder);
        assert_eq!(decoded.seeddesk_places, broad.seeddesk_places);
        assert_eq!(decoded.kept_places, broad.kept_places);

        let plain = serde_json::to_value(question()).unwrap();
        assert!(plain.get("confirm_broad_folder").is_none());
        assert!(plain.get("seeddesk_places").is_none());
        assert!(plain.get("kept_places").is_none());
        let defaulted: Question = serde_json::from_value(plain).unwrap();
        assert!(!defaulted.confirm_broad_folder);
        assert!(defaulted.seeddesk_places.is_empty());
        assert!(defaulted.kept_places.is_empty());
    }

    #[test]
    fn a_choice_reads_out_and_turns_over() {
        let mut plain = Choice {
            id: "readonly".to_owned(),
            label: "Read only".to_owned(),
            options: Vec::new(),
            selected: "false".to_owned(),
        };
        assert!(plain.is_yes_or_no());
        assert!(!plain.is_yes());
        plain.advance();
        assert_eq!(plain.selected, "true");
        assert!(plain.is_yes());
        plain.retreat();
        assert!(!plain.is_yes(), "a yes-or-no turns over either way");

        let mut listed = question().choices.remove(0);
        assert!(!listed.is_yes_or_no());
        assert_eq!(listed.selected_label(), "Unicode");
        assert_eq!(listed.selected_index(), 0);
        listed.advance();
        assert_eq!(listed.selected, "latin1");
        assert_eq!(listed.selected_index(), 1);
        listed.advance();
        assert_eq!(listed.selected, "utf8", "round the end is the first again");
        listed.retreat();
        assert_eq!(listed.selected, "latin1");

        listed.select(0);
        assert_eq!(listed.selected_label(), "Unicode");
        listed.select(2);
        assert_eq!(listed.selected, "utf8");
        listed.selected = "ebcdic".to_owned();
        assert_eq!(listed.selected_index(), 0);
        assert_eq!(listed.selected_label(), "Unicode");
    }
}

#[cfg(test)]
#[path = "selection_receipt_tests.rs"]
mod selection_receipt_tests;
