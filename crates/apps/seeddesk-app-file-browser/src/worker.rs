//! The thread that does everything the window must not wait for.
//!
//! Unlocking a volume is a conversation with system services and can wait for
//! the desktop's session-wide authentication agent. Copying a directory or
//! handling a large archive is slower still. None of that may stop the window
//! from drawing, so all of it happens here and reaches the window as events.

use crate::explorer_locale as ui;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::time::{Duration, Instant};

use seeddesk_wait::Changes;

use crate::app::{Outcome, Request};
use crate::archive::{self, Extraction};
use crate::conflict::{Answer, Conflict, Operation, Resolver};
use crate::devices;
use crate::files;
use crate::recovery::{History, Journal};
use crate::removable_devices_protocol as dev;
use crate::transfer::Step;
mod foreground;
mod git_lane;
mod moves;

/// The system's refusals to start a program that are worth saying in words.
/// Everything else is rare enough to be quoted as the system stated it.
const ENOENT: i32 = 2;
const ENOEXEC: i32 = 8;
const EACCES: i32 = 13;
/// The one refusal that is a "not yet" rather than a "no": somebody still has
/// the file open to write to it, and no program may run while that is true.
const ETXTBSY: i32 = 26;

/// Named constant rather than inline text because callers waiting out a known writer match on this
/// exact refusal after [`BUSY_PATIENCE`] expires.
const STILL_BEING_WRITTEN: &str = "something is still writing it, so it cannot be run yet";

/// Wait up to 500 ms on ETXTBSY so recently copied/unpacked executables succeed once the writer
/// closes, without hanging if a writer stays open.
const BUSY_PATIENCE: Duration = Duration::from_millis(500);

/// The argument that makes this executable a launch helper rather than a
/// window. It starts and reaps one program, inheriting the window's bus.
pub const LAUNCH_ARGUMENT: &str = "--seeddesk-launch";

/// Single-line stdout protocol between the launch helper and window; nothing else is written there,
/// so the window reads only the first line.
const LAUNCH_STARTED: &str = "started";
const LAUNCH_REFUSED: &str = "refused ";
const SILENT_LAUNCH: &str = "nothing came back from the attempt to start it";
const NOT_A_PROGRAM: &str = "it is not in a form this machine can run";
const RUN_REFUSED: &str = "the system would not let it be run";
const NOTHING_TO_RUN: &str = "it is no longer there, or the program it names to run it with is not";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    ListingReady(crate::listing_worker::Replies),
    ListingInputs(crate::listing_worker::InputNotices),
    PermanentDeletePrepared {
        request: u64,
        paths: crate::deletion::Paths,
        result: Result<crate::deletion::PreparedDeletion, ui::Presented>,
    },
    HolderCancellation {
        identity: u64,
        result: Box<Result<dev::Reply, String>>,
    },
    Properties(crate::file_properties::Found),
    FilePermissionsInspected {
        inspection: u64,
        path: PathBuf,
        result: Result<crate::file_permissions::Selection, String>,
    },
    FilePermissionsApplied {
        inspection: u64,
        result: Result<crate::file_permissions::Selection, String>,
    },
    RemoteImport(crate::gvfs_protocol::Import),
    RemoteDiscovered {
        identity: u64,
        service: String,
        result: Result<crate::remote_places::Discovery, String>,
    },
    RemoteCompleted {
        identity: u64,
        result: Result<crate::remote_places::Completed, String>,
    },
    RemoteListed {
        request: u64,
        path: PathBuf,
        object: crate::gvfs_protocol::ObjectRef,
        result: Result<crate::remote_places::Listing, String>,
    },
    CrossVolumeNeedsConsent {
        from: Vec<PathBuf>,
        into: PathBuf,
    },
    /// Something has the name an item of the running operation needs. The file worker waits until
    /// the question is answered or every copy of it is dropped, which stops the operation.
    Conflict(Box<crate::app::Question>),
    SearchBatch {
        generation: u64,
        entries: Vec<files::Entry>,
        pruned: Vec<PathBuf>,
        coverage: crate::file_search::Coverage,
        complete: bool,
        first: bool,
    },
    SearchFailed {
        generation: u64,
        reason: crate::file_search::Problem,
    },
    WorkerStopped(WorkerSource),
    DeviceHistoryReleased {
        identity: u64,
    },
    DeviceOperation {
        identity: u64,
        result: Box<Result<dev::Reply, String>>,
    },
    DeviceControl(Box<Result<dev::Reply, String>>),
    RequestUndelivered(Box<Request>),
    FileOperation {
        identity: u64,
        event: Box<Event>,
    },
    Network(Result<crate::network_locations_protocol::Reply, String>),
    NetworkOwned {
        identity: crate::network::SubmissionId,
        reply: Result<crate::network_locations_protocol::Reply, String>,
    },
    ReplacementsInspected {
        request: u64,
        folder: PathBuf,
        existing: Result<Vec<PathBuf>, String>,
    },
    /// The answer to [`Request::InspectOwnedPath`] or
    /// [`Request::RefuseOwnedPathInspection`], under the question's `request`.
    OwnedPathInspected {
        request: u64,
        path: PathBuf,
        exists: Result<bool, String>,
        directory: bool,
    },
    ListingCapacity {
        request: u64,
        waiting: bool,
    },
    /// One reading of a directory. `Ok` can still be partial: see
    /// [`files::Listing::complete`].
    DirectoryListed {
        request: u64,
        path: PathBuf,
        entries: Result<files::Listing, String>,
    },
    /// What one link in the directory listed under `request` points at,
    /// looked at after the listing so its target held up nothing else.
    LinkFacts {
        request: u64,
        entry: files::Entry,
    },
    NavigationInspected {
        request: u64,
        path: PathBuf,
        directory: Result<bool, String>,
    },
    PreviewRead {
        request: u64,
        path: PathBuf,
        result: Result<String, crate::app::PreviewFailure>,
    },
    DestinationInspected {
        request: u64,
        path: PathBuf,
        exists: Result<bool, String>,
    },
    /// The answer to [`Request::FindFreeName`]; nothing where the folder could not say.
    FreeNameFound {
        request: u64,
        name: Option<String>,
    },
    LinkResolved {
        request: u64,
        entry: files::Entry,
    },
    TransferProgress(Transfer),
    History(bool),
    TrashListed {
        request: u64,
        listing: crate::trash::Listing,
    },
    /// The session's live device model, and whatever the request that carried
    /// it back had to say. Boxed because a whole model is far larger than
    /// every other event.
    Removable(Box<Result<dev::Reply, String>>),
    SpaceMeasured {
        request: u64,
        path: PathBuf,
        space: Option<devices::Space>,
    },
    /// Git status for [`Request::Git`] (`None` outside a repo); emitted in up to three phases:
    /// immediate disk state, Git's answer, and subsequent change updates.
    Git {
        request: u64,
        path: PathBuf,
        reading: Option<Box<crate::git::Reading>>,
    },
    PlacesDiscovered(crate::places::Discovered),
    Pinned(crate::pinned::Found),
    CouldNotOpen {
        path: PathBuf,
        reason: String,
    },
    /// That file was not opened: its type disagrees with what the window
    /// knows of it, and the person is asked first.
    AskBeforeOpening {
        path: PathBuf,
        question: crate::open_file::Question,
    },
    /// 7-Zip found a protected archive. A wrong answer is distinguished so
    /// the same secret field can explain why it is asking again.
    ArchivePasswordNeeded {
        archive: PathBuf,
        into: PathBuf,
        wrong: bool,
    },
    /// The desktop answered the request to open a terminal in a directory,
    /// naming what opened.
    TerminalOpened(Result<String, String>),
    OpenWithProgramsOwned {
        request: u64,
        path: PathBuf,
        result: Result<crate::open_with::Programs, String>,
    },
    OpenedWith {
        path: PathBuf,
        result: Result<crate::open_with::Opened, String>,
    },
    /// Whole-percentage progress emitted only when total work is known upfront (archives or fixed
    /// item lists); other operations leave the UI indeterminate.
    Progress {
        percent: u8,
    },
    /// How many files and folders a permanent deletion has removed so far. How many there are
    /// in all is not known without walking them all first, so it is never claimed.
    Deleted {
        entries: u64,
    },
    Done(Outcome),
}

/// Which part of a transfer is running.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransferPhase {
    /// An ordinary copy, done once its bytes are written.
    Copying,
    /// The first half of a move between filesystems.
    CopyingToMove,
    /// Its second half: the copy is compared with the original.
    Verifying,
}

/// How far a copy, or a move that copies, has got across all its items.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Transfer {
    pub phase: TransferPhase,
    /// Bytes written so far.
    pub bytes: u64,
    /// Bytes compared so far; a plain copy compares none.
    pub verified: u64,
    /// Bytes all items hold together, when every one could be measured.
    pub bytes_total: Option<u64>,
    /// The entry being worked on, by its own name.
    pub name: Option<String>,
}

impl Transfer {
    /// Every byte moved or compared: what a speed is measured over.
    pub const fn worked(&self) -> u64 {
        self.bytes.saturating_add(self.verified)
    }

    /// The bytes this phase has been through.
    pub const fn done(&self) -> u64 {
        match self.phase {
            TransferPhase::Verifying => self.verified,
            TransferPhase::Copying | TransferPhase::CopyingToMove => self.bytes,
        }
    }

    /// The whole operation in percent, a move's comparing counting as much as
    /// its copying. `None` while there is nothing to measure it against.
    pub fn percent(&self) -> Option<u8> {
        let total = self.bytes_total.filter(|total| *total > 0)?;
        let (done, all) = match self.phase {
            TransferPhase::Copying => (self.bytes.min(total), u128::from(total)),
            TransferPhase::CopyingToMove | TransferPhase::Verifying => (
                self.bytes
                    .min(total)
                    .saturating_add(self.verified.min(total)),
                u128::from(total) * 2,
            ),
        };
        u8::try_from(u128::from(done) * 100 / all).ok()
    }
}

/// What the worker sends its events through. The window's event loop is woken
/// by it, which is why it is the loop's channel rather than a plain one.
pub type Events = dyn Fn(Event) -> bool + Send;

// The forwarding sink is borrowed and invoked only on this worker thread.
type LocalEvents<'a> = dyn Fn(Event) -> bool + 'a;

/// Run the file worker on this thread until its channel closes, for tests. What the router would
/// hand to the checks executor beside it is answered here in turn, so that one thread serves a
/// whole window; checks have [`check_answer`], and the rest have lanes of their own.
#[cfg(any(test, feature = "test-support"))]
pub fn run(commands: &Receiver<Request>, send: &Events) {
    let started = Started::default();
    run_cancellable(
        &|| loop {
            let request = commands.recv().ok()?;
            // The window's own folder has a lane as well, which this stands in for.
            if !is_light(&request) && !reads_folders(&request) {
                return Some(request);
            }
            if answer_light(request, &started).is_some_and(|event| !send(event)) {
                return None;
            }
        },
        send,
        &std::sync::atomic::AtomicBool::new(false),
        &std::sync::Mutex::new(crate::remote_places::CopyFence::default()),
        &Readings::default(),
    );
}

fn run_cancellable(
    commands: &dyn Fn() -> Option<Request>,
    send: &LocalEvents<'_>,
    cancelled: &std::sync::atomic::AtomicBool,
    copy_fence: &std::sync::Mutex<crate::remote_places::CopyFence>,
    readings: &Readings,
) {
    let mut history = crate::recovery::History::default();
    loop {
        let Some(request) = commands() else {
            return;
        };
        let operation_cancel = match &request {
            Request::FileOperation(operation) => Some(operation.cancellation()),
            _ => None,
        };
        let cancelled = operation_cancel.as_deref().unwrap_or(cancelled);
        let (identity, request) = match request {
            Request::FileOperation(operation) => {
                let (identity, request) = operation.into_parts();
                (Some(identity), request)
            }
            request => (None, request),
        };
        let owned_send = |event| {
            send(match identity {
                Some(identity) => Event::FileOperation {
                    identity,
                    event: Box::new(event),
                },
                None => event,
            })
        };
        let send: &LocalEvents<'_> = &owned_send;
        if matches!(
            request,
            Request::Copy { .. }
                | Request::CopyMany { .. }
                | Request::CrossVolumeMove { .. }
                | Request::Create { folder: false, .. }
        ) {
            // Refresh the shared session model on the file worker so a clipboard
            // path arriving before the first Watch cannot bypass native Import,
            // and a new file in a writable share is written through its owner.
            if let Ok(reply) = dev::call(&dev::Request::List) {
                if let Some(snapshot) = &reply.snapshot.gvfs {
                    copy_fence.lock().unwrap().observe(snapshot);
                }
            }
            let fence = copy_fence.lock().unwrap().clone();
            let sources = match &request {
                Request::Copy { from, .. } => std::slice::from_ref(from),
                Request::CopyMany { from, .. } | Request::CrossVolumeMove { from, .. } => {
                    from.as_slice()
                }
                _ => &[],
            };
            if fence.rejects(&request)
                || sources.iter().any(|from| {
                    std::fs::canonicalize(from).is_ok_and(|path| fence.projected(&path))
                })
            {
                if !send(Event::Done(failed(ui::text("Use Import for a remote file. Copying device folders as a whole is unavailable.").into()))) { return; }
                continue;
            }
        }
        match moves::question(&request) {
            Ok(Some(question)) => {
                if !send(question) {
                    return;
                }
                continue;
            }
            Err(reason) => {
                if !send(Event::Done(failed_presented(reason))) {
                    return;
                }
                continue;
            }
            Ok(None) => {}
        }
        let event = match request {
            Request::PreparePermanentDelete(command) => {
                let (request, paths, result) = command.run();
                Event::PermanentDeletePrepared {
                    request,
                    paths,
                    result,
                }
            }
            Request::ApplyFilePermissions {
                inspection,
                selection,
                mode,
            } => {
                let result = selection.apply(mode);
                let outcome = match &result {
                    Ok(_) => done_owned(ui::key("permissions.updated")),
                    Err(reason) => failed(reason.clone()),
                };
                if !send(Event::FilePermissionsApplied { inspection, result }) {
                    return;
                }
                Event::Done(outcome)
            }
            Request::Pull {
                object,
                destination,
            } => {
                let result =
                    crate::remote_places::pull(&object, &destination, cancelled, |status| {
                        send(Event::RemoteImport(status.clone()))
                    });
                let outcome = match result {
                    Ok(status) => match status.state {
                        crate::gvfs_protocol::ImportState::Complete if status.published => Outcome {
                            message: ui::format("import.done", &[("name", &files::display_name(&destination)), ("size", &files::format_size(status.bytes))]),
                            failed: false, open: destination.parent().map(Path::to_path_buf),
                            ..Outcome::default()
                        },
                        crate::gvfs_protocol::ImportState::Cancelled => failed(with_path("import.cancelled", &status.partial, "")),
                        crate::gvfs_protocol::ImportState::Failed { failure } if status.published => failed(with_path("import.unconfirmed", &status.destination, &failure.message)),
                        crate::gvfs_protocol::ImportState::Failed { failure } => failed(with_path("import.failed", &status.partial, &failure.message)),
                        _ => failed(ui::text("The import did not confirm completion. Check the local folder before trying again.").into()),
                    },
                    Err(reason) => failed(ui::format_or_detail("import.unknown", &[("reason", &reason)], "Import completion could not be confirmed", reason.clone())),
                };
                Event::Done(outcome)
            }
            Request::CrossVolumeMove { from, into } => {
                if identity.is_none() {
                    Event::Done(failed_presented(
                        ui::key("This move needs an explicit confirmation in File Explorer. Nothing was changed.").into(),
                    ))
                } else {
                    if !moves::run(&from, &into, &mut history, send, cancelled) {
                        return;
                    }
                    continue;
                }
            }
            Request::FileOperation(_) => unreachable!("nested file operation was not admitted"),
            Request::ReleaseDeviceHistory { identity } => {
                readings.settle();
                history = crate::recovery::History::default();
                Event::DeviceHistoryReleased { identity }
            }
            Request::ClearHistory => {
                readings.settle();
                history = crate::recovery::History::default();
                Event::History(false)
            }
            Request::Copy { from, into } => {
                let share = copy_fence.lock().unwrap().changeable_destination(&into);
                if !copy_items(
                    &[from],
                    &into,
                    share.as_ref(),
                    &mut history,
                    send,
                    cancelled,
                ) {
                    return;
                }
                continue;
            }
            Request::CopyMany { from, into } => {
                let share = copy_fence.lock().unwrap().changeable_destination(&into);
                if !copy_items(&from, &into, share.as_ref(), &mut history, send, cancelled) {
                    return;
                }
                continue;
            }
            Request::Create {
                directory,
                name,
                folder,
            } => {
                let share = copy_fence
                    .lock()
                    .unwrap()
                    .changeable_destination(&directory);
                let result = match (folder, share) {
                    (true, _) => files::create_directory_presented(&directory, &name),
                    // A new file's contents are written, even empty ones.
                    (false, Some(share)) => {
                        crate::share_write::create_empty(&directory, &share, &name)
                    }
                    (false, None) => files::create_file_presented(&directory, &name),
                };
                Event::Done(match result {
                    Ok(path) => done_owned(ui::owned(
                        "Created {name}.",
                        &[("name", &files::display_name(&path))],
                    )),
                    Err(error) => failed_presented(error),
                })
            }
            Request::CreateArchive { from, destination } => {
                let count = from.len();
                let name = files::display_name(&destination);
                Event::Done(
                    match archive::create_cancellable_presented(
                        &from,
                        &destination,
                        &mut |percent| {
                            send(Event::Progress { percent });
                        },
                        cancelled,
                    ) {
                        Ok(_) => {
                            done_owned(ui::counted("archive.completed", count, &[("name", &name)]))
                        }
                        Err(reason) => failed_presented(reason),
                    },
                )
            }
            Request::ExtractArchive {
                archive: path,
                into,
                password,
            } => {
                let wrong = password.is_some();
                let name = files::display_name(&path);
                let was_available = history.available();
                let mut ask = |conflict: &Conflict| ask_window(send, conflict);
                let mut resolver = Resolver::new(Operation::Extract, &mut ask);
                let mut journal = Journal::new(&mut history);
                let extracted = archive::extract_resolved(
                    &path,
                    &into,
                    password.as_deref(),
                    &mut |percent| {
                        send(Event::Progress { percent });
                    },
                    cancelled,
                    &mut resolver,
                    &mut journal,
                );
                let notes = what_was_resolved(&resolver, &mut journal, "undo.batch.partial.copied");
                journal.finish();
                if history.available() != was_available
                    && !send(Event::History(history.available()))
                {
                    return;
                }
                match extracted {
                    Ok(Extraction::Done(open)) => Event::Done(finish_history_outcome(
                        Outcome::localized(
                            ui::owned("Extracted {name}.", &[("name", &name)]),
                            false,
                            Some(open),
                            None,
                        ),
                        Vec::new(),
                        notes,
                        true,
                    )),
                    Ok(Extraction::Skipped) => Event::Done(finish_history_outcome(
                        Outcome::default(),
                        Vec::new(),
                        notes,
                        false,
                    )),
                    Ok(Extraction::PasswordNeeded) => Event::ArchivePasswordNeeded {
                        archive: path,
                        into,
                        wrong,
                    },
                    Err(reason) => Event::Done(failed_presented(reason)),
                }
            }
            other => {
                // Cancel work if the window channel closes (`listening`), and check
                // `history.available()` before and after since any operation can change Undo state.
                let was_available = history.available();
                let listening = std::sync::atomic::AtomicBool::new(true);
                let say = |event| {
                    if listening.load(Ordering::Relaxed) && !send(event) {
                        listening.store(false, Ordering::Relaxed);
                        // Nobody is left to read the rest of it.
                        cancelled.store(true, Ordering::Relaxed);
                    }
                };
                let mut said = None;
                let outcome = perform_controlled(
                    other,
                    &mut history,
                    Control {
                        cancelled,
                        ask: Some(&mut |conflict| ask_window(send, conflict)),
                        progress: &mut |percent| say(Event::Progress { percent }),
                        deleted: &mut |entries| {
                            let now = Instant::now();
                            if said.is_none_or(|last| {
                                now.saturating_duration_since(last) >= ByteProgress::EVERY
                            }) {
                                said = Some(now);
                                say(Event::Deleted { entries });
                            }
                        },
                    },
                );
                if !listening.load(Ordering::Relaxed)
                    || (was_available != history.available()
                        && !send(Event::History(history.available())))
                {
                    return;
                }
                Event::Done(outcome)
            }
        };
        if !send(event) {
            return;
        }
    }
}

/// Work that changes no file and that somebody is waiting for: the folders of the sidebar, the
/// Trash list, and opening or starting something. A copy that takes an hour holds none of it up.
fn is_light(request: &Request) -> bool {
    matches!(
        request,
        Request::ListDirectory {
            owner: crate::app::ListOwner::Tree,
            ..
        } | Request::RemoteListing {
            owner: crate::app::ListOwner::Tree,
            ..
        } | Request::InspectReplacements { .. }
            | Request::TrashList { .. }
            | Request::Open { .. }
            | Request::Run { .. }
            | Request::OpenWithProgramsOwned { .. }
            | Request::OpenWith { .. }
            | Request::OpenSeedTerm { .. }
            | Request::ComparePictures(_)
    )
}

/// The programs this window started and has not seen end.
type Started = std::sync::Arc<std::sync::Mutex<Vec<Child>>>;

fn answer_light(request: Request, started: &Started) -> Option<Event> {
    Some(match request {
        Request::RemoteListing {
            request,
            path,
            object,
            ..
        } => {
            let result =
                crate::remote_places::list(&path, &object, &|| false).and_then(|listing| {
                    listing.ok_or(ui::text("The folder listing was cancelled.").into())
                });
            Event::RemoteListed {
                request,
                path,
                object,
                result,
            }
        }
        Request::InspectReplacements {
            request,
            folder,
            names,
        } => {
            let existing = inspect_replacements(&folder, &names, |path| {
                std::fs::symlink_metadata(path).map(|_| ())
            });
            Event::ReplacementsInspected {
                request,
                folder,
                existing,
            }
        }
        Request::ListDirectory { request, path, .. } => {
            // A folder-tree branch must know which links are folders.
            let entries = files::list_detailed(&path, files::LinkPolicy::Follow);
            Event::DirectoryListed {
                request,
                path,
                entries,
            }
        }
        Request::Open {
            path,
            activation_token,
            checks,
        } => match crate::open_file::open_checked(&path, activation_token.as_deref(), checks) {
            Ok(Some(question)) => Event::AskBeforeOpening { path, question },
            Ok(None) => Event::Done(done_owned(ui::owned(
                "Opened {name}.",
                &[("name", &files::display_name(&path))],
            ))),
            Err(reason) => Event::CouldNotOpen { path, reason },
        },
        Request::Run {
            path,
            activation_token,
        } => {
            let name = files::display_name(&path);
            Event::Done(match start_program(&path, activation_token.as_deref()) {
                Ok(program) => {
                    let mut running = started.lock().unwrap();
                    collect(&mut running);
                    running.push(program);
                    drop(running);
                    done_owned(ui::owned("Started {name}.", &[("name", &name)]))
                }
                Err(reason) => {
                    let reason = launch_reason(&reason);
                    failed(ui::format_or_detail(
                        "{name} did not start: {reason}",
                        &[("name", &name), ("reason", reason)],
                        "File operation failed",
                        format!("{name}\n{reason}"),
                    ))
                }
            })
        }
        Request::ComparePictures(paths) => Event::Done(match compare_pictures(&paths) {
            Ok(()) => done_owned(ui::key("Opened pictures in Notepad.")),
            Err(reason) => failed(reason),
        }),
        Request::OpenSeedTerm { directory } => {
            Event::TerminalOpened(crate::open_terminal::open_seedterm(&directory))
        }
        Request::TrashList { request } => Event::TrashListed {
            request,
            listing: crate::trash::list(),
        },
        Request::OpenWithProgramsOwned { request, path } => Event::OpenWithProgramsOwned {
            request,
            result: crate::open_with::programs(&path),
            path,
        },
        Request::OpenWith {
            path,
            mime_type,
            program,
            always,
        } => Event::OpenedWith {
            result: crate::open_with::open(&path, &mime_type, &program, always),
            path,
        },
        _ => return None,
    })
}

/// What a light request is told when nothing could be started for it.
fn light_unstarted(request: Request) -> Option<Event> {
    let reason = ui::text("check.unstarted").to_owned();
    Some(match request {
        Request::ListDirectory { request, path, .. } => Event::DirectoryListed {
            request,
            path,
            entries: Err(reason),
        },
        Request::RemoteListing {
            request,
            path,
            object,
            ..
        } => Event::RemoteListed {
            request,
            path,
            object,
            result: Err(reason),
        },
        Request::InspectReplacements {
            request, folder, ..
        } => Event::ReplacementsInspected {
            request,
            folder,
            existing: Err(reason),
        },
        Request::TrashList { request } => Event::TrashListed {
            request,
            listing: crate::trash::Listing {
                failures: vec![reason],
                unreadable: vec![crate::trash::UnreadableLocation::All],
                ..crate::trash::Listing::default()
            },
        },
        Request::Open { path, .. } => Event::CouldNotOpen { path, reason },
        Request::OpenWithProgramsOwned { request, path } => Event::OpenWithProgramsOwned {
            request,
            path,
            result: Err(reason),
        },
        Request::OpenWith { path, .. } => Event::OpenedWith {
            path,
            result: Err(reason),
        },
        Request::OpenSeedTerm { .. } => Event::TerminalOpened(Err(reason)),
        Request::Run { .. } | Request::ComparePictures(_) => Event::Done(failed(reason)),
        _ => return None,
    })
}

/// The folders and Trash lists being read now. Undo lets go of a drive so that it can be put
/// away, which waits for the readings that were already under way, as it did when they shared
/// the file worker.
#[derive(Default)]
struct Readings {
    state: std::sync::Mutex<(u64, std::collections::BTreeSet<u64>)>,
    changed: std::sync::Condvar,
}

/// One reading under way, until it is dropped.
struct Reading {
    readings: std::sync::Arc<Readings>,
    serial: u64,
}

impl Readings {
    fn begin(self: &std::sync::Arc<Self>) -> Reading {
        let mut state = self.state.lock().unwrap();
        state.0 += 1;
        let serial = state.0;
        state.1.insert(serial);
        Reading {
            readings: std::sync::Arc::clone(self),
            serial,
        }
    }

    /// Wait for every reading that began before this call.
    fn settle(&self) {
        let mut state = self.state.lock().unwrap();
        let before = state.0;
        while state.1.first().is_some_and(|serial| *serial <= before) {
            state = self.changed.wait(state).unwrap();
        }
    }
}

impl Drop for Reading {
    fn drop(&mut self) {
        self.readings.state.lock().unwrap().1.remove(&self.serial);
        self.readings.changed.notify_all();
    }
}

fn reads_folders(request: &Request) -> bool {
    matches!(
        request,
        Request::ListDirectory { .. } | Request::RemoteListing { .. } | Request::TrashList { .. }
    )
}

/// Adds up what a transfer's engine reports and tells the window at most
/// every [`Self::EVERY`].
pub(super) struct ByteProgress {
    state: Transfer,
    last: Option<Instant>,
    every: Duration,
    pub(super) listening: bool,
}

impl ByteProgress {
    const EVERY: Duration = Duration::from_millis(100);

    pub(super) fn new(phase: TransferPhase) -> Self {
        Self {
            state: Transfer {
                phase,
                bytes: 0,
                verified: 0,
                bytes_total: None,
                name: None,
            },
            last: None,
            every: Self::EVERY,
            listening: true,
        }
    }

    /// The same, telling the window every single report.
    #[cfg(test)]
    pub(super) fn unthrottled(phase: TransferPhase) -> Self {
        Self {
            every: Duration::ZERO,
            ..Self::new(phase)
        }
    }

    /// Everything the operation will write, once all of it was measured.
    pub(super) fn measured(&mut self, total: Option<u64>) {
        self.state.bytes_total = total;
        // The next report is the first that can say how much is left.
        self.last = None;
    }

    /// Whether the bytes themselves say how far the operation is, so that the
    /// count of finished items need not.
    pub(super) fn counts_bytes(&self) -> bool {
        self.state.percent().is_some()
    }

    pub(super) fn record(
        &mut self,
        step: Step<'_>,
        send: &LocalEvents<'_>,
        cancelled: &std::sync::atomic::AtomicBool,
    ) -> bool {
        let state = &mut self.state;
        let shown = |name: &std::ffi::OsStr| {
            crate::hidden_characters::on_one_line(&name.to_string_lossy()).into_owned()
        };
        match step {
            Step::Check => {}
            Step::Copying(name) => {
                if state.phase == TransferPhase::Verifying {
                    state.phase = TransferPhase::CopyingToMove;
                }
                state.name = Some(shown(name));
            }
            Step::Wrote(bytes) => state.bytes = state.bytes.saturating_add(bytes),
            Step::Discarded(bytes) => state.bytes = state.bytes.saturating_sub(bytes),
            Step::Skipped(bytes) => {
                state.bytes_total = state.bytes_total.map(|total| total.saturating_sub(bytes));
            }
            Step::Verifying(name) => {
                state.phase = TransferPhase::Verifying;
                state.name = Some(shown(name));
            }
            Step::Compared(bytes) => state.verified = state.verified.saturating_add(bytes),
        }
        let now = Instant::now();
        if self
            .last
            .is_none_or(|last| now.saturating_duration_since(last) >= self.every)
        {
            self.listening = send(Event::TransferProgress(self.state.clone()));
            self.last = Some(now);
        }
        self.listening && !cancelled.load(Ordering::Relaxed)
    }
}

/// Put one question to the window and wait for its answer, however long the person takes. A window
/// that closed, or that stopped the operation, answers nothing.
fn ask_window(send: &LocalEvents<'_>, conflict: &Conflict) -> Option<Answer> {
    let (question, answer) = crate::app::Question::new(conflict.clone());
    if !send(Event::Conflict(Box::new(question))) {
        return None;
    }
    answer.recv().ok().flatten()
}

/// What the answers of a finished operation left to say: what was left out, and that what was
/// replaced can be brought back.
pub(super) fn what_was_resolved(
    resolver: &Resolver<'_>,
    journal: &mut Journal<'_>,
    partial: &'static str,
) -> Vec<ui::Presented> {
    let mut notes = std::mem::take(&mut journal.notes);
    if resolver.skipped > 0 {
        notes.push(ui::counted("conflict.skipped", resolver.skipped, &[]).into());
    }
    if journal.replaced() {
        notes.push(ui::key("conflict.undo").into());
    }
    if journal.dropped() > 0 {
        // How many of its latest items Undo can still put back.
        notes.push(ui::counted(partial, journal.len(), &[]).into());
    }
    notes
}

/// Copies `from` into `into`. A writable network share or phone, named by
/// `share`, receives file contents through its owner's native write.
fn copy_items(
    from: &[PathBuf],
    into: &Path,
    share: Option<&crate::gvfs_protocol::ObjectRef>,
    history: &mut History,
    send: &LocalEvents<'_>,
    cancelled: &std::sync::atomic::AtomicBool,
) -> bool {
    let was_available = history.available();
    let mut ask = |conflict: &Conflict| ask_window(send, conflict);
    let mut resolver = Resolver::new(Operation::Copy, &mut ask);
    let mut journal = Journal::new(history);
    let outcome = copy_each(
        from,
        into,
        share,
        &mut resolver,
        &mut journal,
        send,
        cancelled,
    );
    journal.finish();
    let Some(outcome) = outcome else {
        return false;
    };
    (history.available() == was_available || send(Event::History(history.available())))
        && send(Event::Done(outcome))
}

/// The outcome, or nothing when nobody listens any more.
fn copy_each(
    from: &[PathBuf],
    into: &Path,
    share: Option<&crate::gvfs_protocol::ObjectRef>,
    resolver: &mut Resolver<'_>,
    journal: &mut Journal<'_>,
    send: &LocalEvents<'_>,
    cancelled: &std::sync::atomic::AtomicBool,
) -> Option<Outcome> {
    let mut progress_state = ByteProgress::new(TransferPhase::Copying);
    let mut completed = 0;
    let mut last_landed = None;
    // Each destination filesystem is learnt once per batch.
    let mut plans = files::CopyPlans::default();
    // Every item is measured before the first is copied, so the meter knows
    // the whole of it. One that cannot be measured leaves no total: its own
    // copy says why.
    let total = from
        .iter()
        .map(|source| {
            plans.measure(source, &mut |step| {
                progress_state.record(step, send, cancelled)
            })
        })
        .sum::<Option<u64>>();
    if !progress_state.listening {
        return None;
    }
    progress_state.measured(total);
    // What completed copies could not keep; said after the outcome however
    // the batch ends, never instead of it.
    let mut cleanup = Vec::new();
    let mut metadata_noted = false;
    let mut listed = ShareNames::default();
    for (index, source) in from.iter().enumerate() {
        resolver.more = index + 1 < from.len();
        if cancelled.load(Ordering::Relaxed) {
            cleanup.extend(what_was_resolved(
                resolver,
                journal,
                "undo.batch.partial.copied",
            ));
            return Some(failed_presented(with_copy_cleanup(
                ui::contextual(
                    ui::counted(
                        "copy.partial",
                        from.len(),
                        &[("completed", &crate::regional::integer(completed))],
                    ),
                    ui::Presented::from(ui::key("Copy cancelled.")),
                ),
                cleanup,
            )));
        }
        if from.len() > 1
            && !progress_state.counts_bytes()
            && !send(Event::Progress {
                percent: share_of(index, from.len()),
            })
        {
            return None;
        }
        let mut progress = |step: Step<'_>| progress_state.record(step, send, cancelled);
        let result = match share {
            Some(destination) => {
                // The share's owner writes whole items and names none inside.
                progress(Step::copying(source));
                crate::share_write::upload_resolved(
                    source,
                    into,
                    destination,
                    &mut |source, folder, into, fresh| {
                        listed.resolve(resolver, source, folder, into, fresh)
                    },
                    &mut |bytes| progress(Step::Wrote(bytes)),
                )
                .map(|landed| {
                    landed.map(|landed| files::Finished {
                        destination: landed,
                        metadata_kept: true,
                        notes: Vec::new(),
                    })
                })
            }
            None => {
                files::copy_resolved(source, into, &mut progress, &mut plans, resolver, journal)
            }
        };
        if !progress_state.listening {
            return None;
        }
        // A copy that failed stops the batch: what follows is not started.
        match result {
            Ok(None) => {}
            Ok(Some(finished)) => {
                completed += 1;
                last_landed = Some(finished.destination);
                note_metadata(&mut cleanup, &mut metadata_noted, finished.metadata_kept);
                cleanup.extend(finished.notes);
            }
            Err(error) => {
                cleanup.extend(what_was_resolved(
                    resolver,
                    journal,
                    "undo.batch.partial.copied",
                ));
                return Some(failed_presented(with_copy_cleanup(
                    ui::contextual(
                        ui::counted(
                            "copy.partial",
                            from.len(),
                            &[("completed", &crate::regional::integer(completed))],
                        ),
                        error,
                    ),
                    cleanup,
                )));
            }
        }
    }
    cleanup.extend(what_was_resolved(
        resolver,
        journal,
        "undo.batch.partial.copied",
    ));
    if completed == 0 {
        // Everything was left out, so what was left out is all there is to say.
        return Some(finish_history_outcome(
            Outcome::default(),
            Vec::new(),
            cleanup,
            false,
        ));
    }
    let detail = last_landed.as_deref().unwrap_or(into).display().to_string();
    let message = if from.len() == 1 {
        ui::format_presented(
            "Copied to {destination}.",
            &[(
                "destination",
                &files::display_name(last_landed.as_deref().unwrap_or(into)),
            )],
            "File operation finished",
            detail,
        )
    } else {
        ui::counted_presented(
            "completed.copied.into",
            completed,
            &[("destination", &files::display_name(into))],
            "File operation finished",
            detail,
        )
    };
    Some(done_owned(with_copy_cleanup(message, cleanup)))
}

/// What stands in the folders of a network share or phone an upload goes to, as their owner lists
/// them: nothing there is ever looked at through the bridge.
#[derive(Default)]
struct ShareNames(std::collections::HashMap<PathBuf, Vec<files::Entry>>);

impl ShareNames {
    /// Whether `source` can take its name in `folder`, asking the person when it is taken.
    /// `fresh` is for a name the share itself said was taken.
    fn resolve(
        &mut self,
        resolver: &mut Resolver<'_>,
        source: &Path,
        folder: &crate::gvfs_protocol::ObjectRef,
        into: &Path,
        fresh: bool,
    ) -> Result<crate::share_write::Place, String> {
        use crate::conflict::{Choice, Kind, Replacement, Side};
        use crate::share_write::Place;
        if fresh || !self.0.contains_key(into) {
            let listing = crate::remote_places::list(into, folder, &|| false)?
                .ok_or(ui::text("The folder listing was cancelled."))?;
            self.0.insert(into.to_owned(), listing.entries);
        }
        let name = files::display_name(source);
        let Some(existing) = self.0[into].iter().find(|entry| entry.name == name) else {
            // A share that calls a name taken without listing it still gets a free one.
            return Ok(if fresh { Place::Number } else { Place::Free });
        };
        let metadata = std::fs::symlink_metadata(source).map_err(|error| error.to_string())?;
        let source = Side::of(source.to_owned(), &metadata);
        let kind = if existing.is_directory() {
            Kind::Directory
        } else {
            Kind::File
        };
        let conflict = Conflict {
            operation: resolver.operation,
            can_merge: source.kind == Kind::Directory && kind == Kind::Directory,
            // Shares keep no Trash.
            replacement: Replacement::NoTrash,
            more: resolver.more,
            source,
            existing: Side {
                path: into.join(&name),
                kind,
                size: (kind == Kind::File).then_some(existing.size),
                modified: existing.modified,
            },
        };
        match resolver.resolve(&conflict) {
            None => Err(ui::text("Copy cancelled.").into()),
            Some(Choice::KeepBoth) => Ok(Place::Number),
            Some(Choice::Merge) => Ok(Place::Merge),
            Some(Choice::Skip | Choice::Replace) => Ok(Place::Skip),
        }
    }
}

/// A copy outcome followed by what its completed copies could not keep.
/// Those copies are complete, so the notes never turn a completed outcome
/// into a failed one.
fn with_copy_cleanup(outcome: ui::Presented, notes: Vec<ui::Presented>) -> ui::Presented {
    notes.into_iter().fold(outcome, ui::combine)
}

/// Say once per operation that a destination could not keep permissions or
/// modification times, the first time a completed copy reports it.
fn note_metadata(notes: &mut Vec<ui::Presented>, noted: &mut bool, kept: bool) {
    if !kept && !*noted {
        *noted = true;
        notes.push(ui::key("metadata.not_kept").into());
    }
}

pub(super) fn finish_history_outcome(
    outcome: Outcome,
    warnings: Vec<ui::Presented>,
    notes: Vec<ui::Presented>,
    keep_lead: bool,
) -> Outcome {
    if warnings.is_empty() && notes.is_empty() {
        return outcome;
    }
    let has_warnings = !warnings.is_empty();
    let failed = outcome.failed || has_warnings;
    let lead = (failed || keep_lead).then(|| outcome.presentation());
    let open = (!has_warnings).then_some(outcome.open).flatten();
    let parts = lead
        .into_iter()
        .chain(warnings)
        .chain(notes)
        .flat_map(ui::Presented::into_parts)
        .collect();
    Outcome {
        brief: !failed,
        ..Outcome::localized(ui::Presented::from_parts(parts), failed, open, None)
    }
}

/// How a running request is stopped and followed.
pub(crate) struct Control<'a> {
    pub cancelled: &'a std::sync::atomic::AtomicBool,
    /// Whom a taken name is asked about; nobody means that a free one is taken instead.
    pub ask: Option<&'a mut crate::conflict::Ask<'a>>,
    pub progress: &'a mut crate::Progress<'a>,
    /// Every entry a permanent deletion removed, counted over all its items.
    pub deleted: &'a mut (dyn FnMut(u64) + 'a),
}

#[cfg(test)]
pub(crate) fn perform_with_history(
    request: Request,
    history: &mut crate::recovery::History,
    progress: &mut crate::Progress<'_>,
) -> Outcome {
    perform_controlled(
        request,
        history,
        Control {
            cancelled: &std::sync::atomic::AtomicBool::new(false),
            ask: None,
            progress: &mut |percent| progress(percent),
            deleted: &mut |_| {},
        },
    )
}

pub(crate) fn perform_controlled(
    request: Request,
    history: &mut crate::recovery::History,
    control: Control<'_>,
) -> Outcome {
    use crate::recovery::Record;
    let Control {
        cancelled,
        ask,
        progress,
        deleted,
    } = control;
    let request = match request {
        Request::Move { from, into } => {
            return move_each(&[from], &into, history, ask, cancelled, progress)
        }
        Request::MoveMany { from, into } => {
            return move_each(&from, &into, history, ask, cancelled, progress)
        }
        request => request,
    };
    let mut entries = 0;
    let mut removed = || {
        entries += 1;
        deleted(entries);
    };
    // A single rename or move whose Undo could not be kept says only that:
    // its usual report promises Ctrl+Z.
    let single = matches!(request, Request::Rename { .. });
    let mut warnings: Vec<ui::Presented> = Vec::new();
    // What Undo could not keep. The work itself was done, so these are
    // said briefly rather than reported as a failure.
    let mut notes: Vec<ui::Presented> = Vec::new();
    // What a batch too large to undo completely says once, after its last
    // item: how many of its latest items Undo can still put back.
    let partial = match request {
        Request::Rename { .. } | Request::RenameMany { .. } => "undo.batch.partial.renamed",
        _ => "undo.batch.partial.trash",
    };
    let mut batch = crate::recovery::Batch::default();
    let mut moved = |path: &Path,
                     operation: &mut dyn FnMut() -> Result<
        (PathBuf, Option<crate::trash::Item>),
        ui::Presented,
    >| {
        batch.reserve(history);
        let prepared = Record::prepare(path);
        let (landed, item) = operation()?;
        if let Some(problem) = item.as_ref().and_then(|item| item.problem_source()) {
            warnings.push(problem);
        }
        if landed != path {
            match prepared.and_then(|p| Record::finish(p, landed, item)) {
                Ok(record) => batch.push(record),
                Err(e) if notes.len() < 8 => notes.push(ui::Presented::with_detail(
                    ui::key("undo.unavailable.detail"),
                    format!("{}\n{}", path.display(), e),
                )),
                Err(_) => (),
            }
        }
        Ok(())
    };
    let outcome = match request {
        Request::Undo => match history.undo(|done, total| progress(share_of(done, total))) {
            Ok(count) => done_owned(ui::counted("undo.completed", count, &[])),
            Err(e) => failed_presented(e),
        },
        Request::Rename { path, name } => match moved(&path, &mut || {
            files::rename_presented(&path, &name).map(|p| (p, None))
        }) {
            Ok(()) => done_owned(ui::owned(
                "Renamed to {name}. Undo: Ctrl+Z.",
                &[("name", &(name).to_string())],
            )),
            Err(e) => failed_presented(e),
        },
        // Preflight all destinations before touching any entry to avoid partial-batch renames; each
        // individual rename still refuses to overwrite against TOCTOU races.
        Request::RenameMany { renames } => match renames
            .iter()
            .find(|(path, name)| files::rename_target_taken(path, name))
        {
            Some((_, name)) => failed_presented(ui::format_presented(
                "Something here is already called {name}.",
                &[("name", &(name).to_string())],
                "File operation failed",
                name.clone(),
            )),
            None => perform_many(
                &renames,
                Completion::Renamed,
                None,
                cancelled,
                progress,
                |(path, name)| {
                    moved(path, &mut || {
                        files::rename_presented(path, name).map(|p| (p, None))
                    })
                },
            ),
        },
        Request::Delete { path } => {
            let one = [path];
            perform_many(
                &one,
                Completion::MovedToTrash,
                None,
                cancelled,
                progress,
                |path| {
                    moved(path, &mut || {
                        crate::trash::put_presented(path).map(|i| (i.entry.path.clone(), Some(i)))
                    })
                },
            )
        }
        Request::DeleteMany { paths } => perform_many(
            &paths,
            Completion::MovedToTrash,
            None,
            cancelled,
            progress,
            |path| {
                moved(path, &mut || {
                    crate::trash::put_presented(path).map(|i| (i.entry.path.clone(), Some(i)))
                })
            },
        ),
        Request::PermanentDelete { prepared } => perform_many(
            prepared.targets(),
            Completion::PermanentlyDeleted,
            None,
            cancelled,
            progress,
            |target| {
                let result = target.remove(&mut crate::deletion::Watch {
                    cancelled,
                    removed: &mut removed,
                });
                // A failed recursive removal can still unlink a completed
                // prefix. Held-root metadata proves exactly what was removed.
                history.retire_deleted_roots();
                result
            },
        ),
        Request::Restore { items, into } => perform_many(
            &items,
            Completion::Restored,
            into.as_deref(),
            cancelled,
            progress,
            |item| -> Result<(), ui::Presented> {
                let restored = crate::trash::restore_presented(item, into.as_deref())?;
                if let Some(warning) = restored.warning_presentation {
                    warnings.push(warning);
                }
                Ok(())
            },
        ),
        Request::PurgeTrash { items } => perform_many(
            &items,
            Completion::PermanentlyDeleted,
            None,
            cancelled,
            progress,
            |item| -> Result<(), ui::Presented> {
                let result = crate::trash::purge_watched(
                    item,
                    &mut crate::deletion::Watch {
                        cancelled,
                        removed: &mut removed,
                    },
                );
                history.retire_deleted_roots();
                if let Some(warning) = result? {
                    warnings.push(warning);
                }
                Ok(())
            },
        ),
        Request::CreateArchive { .. }
        | Request::ExtractArchive { .. }
        | Request::TrashList { .. } => failed(
            ui::text(
                "This operation could not start. Close and reopen File Explorer, then try again.",
            )
            .into(),
        ),
        // Every other request is answered on its own lane before it could
        // reach the file worker, so there is nothing to do here.
        _ => Outcome::default(),
    };
    if batch.dropped > 0 {
        notes.push(ui::counted(partial, batch.len(), &[]).into());
    }
    batch.finish(history);
    warnings.extend(history.take_warnings());
    finish_history_outcome(outcome, warnings, notes, !single)
}

/// Move every item within one filesystem, asking where a name is taken.
fn move_each(
    from: &[PathBuf],
    into: &Path,
    history: &mut History,
    ask: Option<&mut crate::conflict::Ask<'_>>,
    cancelled: &std::sync::atomic::AtomicBool,
    progress: &mut crate::Progress<'_>,
) -> Outcome {
    let mut resolver = match ask {
        Some(ask) => Resolver::new(Operation::Move, ask),
        None => Resolver::unasked(Operation::Move),
    };
    let mut journal = Journal::new(history);
    let mut left = from.len();
    let mut moved = 0;
    let outcome = perform_many(
        from,
        Completion::Moved,
        Some(into),
        cancelled,
        progress,
        |path| {
            left -= 1;
            resolver.more = left > 0;
            let placed =
                crate::moving::move_resolved(path, into, &mut resolver, &mut journal, cancelled)?;
            moved += usize::from(placed != crate::moving::Moved::Skipped);
            Ok::<(), ui::Presented>(())
        },
    );
    let recorded = !journal.is_empty();
    let notes = what_was_resolved(&resolver, &mut journal, "undo.batch.partial.moved");
    journal.finish();
    let warnings = history.take_warnings();
    if outcome.failed {
        return finish_history_outcome(outcome, warnings, notes, true);
    }
    // A single move whose Undo could not be kept says only that: its usual report promises
    // Ctrl+Z.
    let outcome = match (from.len(), moved) {
        (_, 0) => Outcome::default(),
        (1, _) if recorded => done_owned(ui::key("Moved. Undo: Ctrl+Z.")),
        (1, _) => done_owned(ui::counted_presented(
            "completed.moved.into",
            1,
            &[("destination", &files::display_name(into))],
            "File operation finished",
            into.display().to_string(),
        )),
        (all, moved) if moved < all => done_owned(ui::counted_presented(
            "completed.moved.into",
            moved,
            &[("destination", &files::display_name(into))],
            "File operation finished",
            into.display().to_string(),
        )),
        _ => outcome,
    };
    let keep_lead = moved > 0 && (from.len() > 1 || recorded);
    finish_history_outcome(outcome, warnings, notes, keep_lead)
}

#[derive(Clone, Copy)]
enum Completion {
    Moved,
    MovedToTrash,
    PermanentlyDeleted,
    Restored,
    Renamed,
}
impl Completion {
    fn key(self, partial: bool, into: bool) -> &'static str {
        match (self, partial, into) {
            (Self::Moved, false, false) => "completed.moved",
            (Self::Moved, false, true) => "completed.moved.into",
            (Self::Moved, true, false) => "partial.moved",
            (Self::Moved, true, true) => "partial.moved.into",
            (Self::MovedToTrash, false, false) => "completed.moved_to_trash",
            (Self::MovedToTrash, false, true) => "completed.moved_to_trash.into",
            (Self::MovedToTrash, true, false) => "partial.moved_to_trash",
            (Self::MovedToTrash, true, true) => "partial.moved_to_trash.into",
            (Self::PermanentlyDeleted, false, false) => "completed.permanently_deleted",
            (Self::PermanentlyDeleted, false, true) => "completed.permanently_deleted.into",
            (Self::PermanentlyDeleted, true, false) => "partial.permanently_deleted",
            (Self::PermanentlyDeleted, true, true) => "partial.permanently_deleted.into",
            (Self::Restored, false, false) => "completed.restored",
            (Self::Restored, false, true) => "completed.restored.into",
            (Self::Restored, true, false) => "partial.restored",
            (Self::Restored, true, true) => "partial.restored.into",
            (Self::Renamed, false, _) => "completed.renamed",
            (Self::Renamed, true, _) => "partial.renamed",
        }
    }
}

/// Stop on the first error or when told to, and report the completed prefix, leaving remaining
/// items untouched so the user can see what changed and retry.
fn perform_many<T, E: Into<ui::Presented>>(
    paths: &[T],
    completion: Completion,
    into: Option<&Path>,
    cancelled: &std::sync::atomic::AtomicBool,
    progress: &mut crate::Progress<'_>,
    mut operation: impl FnMut(&T) -> Result<(), E>,
) -> Outcome {
    let destination = into.map(files::display_name);
    let arguments = destination.as_ref().map_or_else(Vec::new, |destination| {
        vec![("destination", destination.as_str())]
    });
    let mut said = None;
    for (index, path) in paths.iter().enumerate() {
        // How much is behind rather than how much is under way: the item
        // about to be touched has not happened yet.
        let percent = share_of(index, paths.len());
        if paths.len() > 1 && said != Some(percent) {
            said = Some(percent);
            progress(percent);
        }
        let result = if cancelled.load(Ordering::Relaxed) {
            Err(ui::key("operation.stopped").into())
        } else {
            operation(path).map_err(Into::into)
        };
        if let Err(reason) = result {
            if index == 0 {
                return failed_presented(reason);
            }
            let completed = crate::regional::integer(index);
            let mut arguments = arguments.clone();
            arguments.push(("completed", &completed));
            let summary = ui::counted_presented(
                completion.key(true, into.is_some()),
                paths.len(),
                &arguments,
                "File operation failed",
                into.map_or_else(String::new, |path| path.display().to_string()),
            );
            let mut reason = ui::contextual(summary.message.expect("owned batch summary"), reason);
            if let Some(detail) = summary.detail {
                reason = reason.with_raw_prefix(detail);
            }
            return failed_presented(reason);
        }
    }
    done_owned(ui::counted_presented(
        completion.key(false, into.is_some()),
        paths.len(),
        &arguments,
        "File operation finished",
        into.map_or_else(String::new, |path| path.display().to_string()),
    ))
}

fn share_of(index: usize, total: usize) -> u8 {
    if total == 0 {
        return 100;
    }
    let done = u64::try_from(index).unwrap_or(u64::MAX);
    let total = u64::try_from(total).unwrap_or(u64::MAX);
    u8::try_from(done.saturating_mul(100) / total).unwrap_or(100)
}

/// The answer to one check a person is waiting on, worked out here and now,
/// or the request back when it is not such a check. Shared by the window's
/// checks executor and the test fixtures, so both answer alike.
#[allow(clippy::result_large_err)]
pub fn check_answer(request: Request) -> Result<Event, Request> {
    Ok(match request {
        Request::InspectNavigation { request, path } => {
            let directory = std::fs::metadata(&path)
                .map(|metadata| metadata.is_dir())
                .map_err(|error| error.to_string());
            Event::NavigationInspected {
                request,
                path,
                directory,
            }
        }
        Request::ReadPreview { request, path } => {
            let result = crate::app::preview_text(&path);
            Event::PreviewRead {
                request,
                path,
                result,
            }
        }
        Request::InspectFilePermissions { inspection, path } => {
            let result = crate::file_permissions::Selection::inspect(&path);
            Event::FilePermissionsInspected {
                inspection,
                path,
                result,
            }
        }
        Request::InspectDestination { request, path } => {
            let exists = match std::fs::symlink_metadata(&path) {
                Ok(_) => Ok(true),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
                Err(error) => Err(error.to_string()),
            };
            Event::DestinationInspected {
                request,
                path,
                exists,
            }
        }
        Request::FindFreeName {
            request,
            folder,
            name,
            numbered_before,
        } => Event::FreeNameFound {
            request,
            name: archive::free_name(&folder, &name, numbered_before),
        },
        Request::InspectOwnedPath { request, path } => {
            let (exists, directory) = inspect_path(&path);
            Event::OwnedPathInspected {
                request,
                path,
                exists,
                directory,
            }
        }
        Request::RefuseOwnedPathInspection { request, path } => Event::OwnedPathInspected {
            request,
            path,
            exists: Err(ui::text(REFUSED_PATH_INSPECTION).into()),
            directory: false,
        },
        request => return Err(request),
    })
}

fn check_unstarted(request: Request) -> Option<Event> {
    let reason = ui::text("check.unstarted").to_owned();
    Some(match request {
        Request::InspectNavigation { request, path } => Event::NavigationInspected {
            request,
            path,
            directory: Err(reason),
        },
        Request::ReadPreview { request, path } => Event::PreviewRead {
            request,
            path,
            result: Err(crate::app::PreviewFailure::External(reason)),
        },
        Request::InspectDestination { request, path } => Event::DestinationInspected {
            request,
            path,
            exists: Err(reason),
        },
        Request::InspectFilePermissions { inspection, path } => Event::FilePermissionsInspected {
            inspection,
            path,
            result: Err(reason),
        },
        Request::FindFreeName { request, .. } => Event::FreeNameFound {
            request,
            name: None,
        },
        Request::InspectOwnedPath { request, path }
        | Request::RefuseOwnedPathInspection { request, path } => Event::OwnedPathInspected {
            request,
            path,
            exists: Err(reason),
            directory: false,
        },
        _ => return None,
    })
}

fn is_check(request: &Request) -> bool {
    matches!(
        request,
        Request::InspectNavigation { .. }
            | Request::ReadPreview { .. }
            | Request::InspectDestination { .. }
            | Request::FindFreeName { .. }
            | Request::InspectFilePermissions { .. }
            | Request::InspectOwnedPath { .. }
            | Request::RefuseOwnedPathInspection { .. }
    )
}

const REFUSED_PATH_INSPECTION: &str =
    "Choose device folders through the sidebar. Import files to a local folder before saving.";

/// Whether something stands at a save destination, and whether it is a
/// directory. Only NotFound means absent: a dangling symlink is still a
/// destination that a save would replace.
fn inspect_path(path: &Path) -> (Result<bool, String>, bool) {
    let exists = match std::fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(ui::format_or_detail(
            "Could not check the destination: {error}. Nothing was saved.",
            &[("error", &(error).to_string())],
            "File operation failed",
            format!("{}", error),
        )),
    };
    let directory = std::fs::metadata(path).is_ok_and(|metadata| metadata.is_dir());
    (exists, directory)
}

/// Only NotFound means absent. A dangling symlink is still a destination
/// that a save would replace, and every other lookup failure is reported.
fn inspect_replacements(
    folder: &Path,
    names: &[std::ffi::OsString],
    mut inspect: impl FnMut(&Path) -> std::io::Result<()>,
) -> Result<Vec<PathBuf>, String> {
    let mut existing = Vec::new();
    for name in names {
        let path = folder.join(name);
        match inspect(&path) {
            Ok(()) => existing.push(path),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(ui::detail(
                    "path.check.failed.detail",
                    format!("{}\n{}", path.display(), error),
                ))
            }
        }
    }
    Ok(existing)
}

/// Why a program did not start, in the window's language. The launch helper answers in fixed
/// English sentences, which are the keys of their translations; the system's own words stay as
/// they are.
fn launch_reason(said: &str) -> &str {
    if [
        SILENT_LAUNCH,
        STILL_BEING_WRITTEN,
        NOT_A_PROGRAM,
        RUN_REFUSED,
        NOTHING_TO_RUN,
    ]
    .contains(&said)
    {
        ui::text(said)
    } else {
        said
    }
}

/// Start `path` via the [`LAUNCH_ARGUMENT`] helper (falling back to direct spawn) with the
/// inherited session bus kept alive by the window's descendant-aware holder; dropping the returned
/// `Child` never kills the program.
fn start_program(path: &Path, activation_token: Option<&str>) -> Result<Child, String> {
    let Some(launch) = launch_command(path, activation_token) else {
        return start_program_directly(path, activation_token);
    };
    match start_launched_by(launch) {
        Ok(launch) => Ok(launch),
        Err(Refused::Unstartable) => start_program_directly(path, activation_token),
        Err(Refused::InWords(reason)) => Err(reason),
    }
}

/// Build the [`LAUNCH_ARGUMENT`] helper command using the current executable; returns `None` if the
/// executable path is unavailable so the caller falls back to direct launch.
fn launch_command(path: &Path, activation_token: Option<&str>) -> Option<Command> {
    #[cfg(test)]
    if let Some(stand_in) = LAUNCH_STAND_IN.with(|stand_in| stand_in.borrow().clone()) {
        let mut launch = Command::new(stand_in);
        launch.arg(path);
        set_activation_environment(&mut launch, activation_token);
        return Some(launch);
    }
    let mut launch = Command::new(std::env::current_exe().ok()?);
    launch.arg(LAUNCH_ARGUMENT).arg(path);
    set_activation_environment(&mut launch, activation_token);
    Some(launch)
}

#[cfg(test)]
thread_local! {
    /// Set while a test stands a launch of its own up in front of the window.
    /// Never set anywhere else: what a window runs is its own executable, and
    /// a test binary is not one.
    static LAUNCH_STAND_IN: std::cell::RefCell<Option<PathBuf>> =
        const { std::cell::RefCell::new(None) };
}

/// `InWords` is a launch failure reported by the helper for the target program; `Unstartable` means
/// the helper itself failed to spawn, triggering direct-launch fallback.
#[derive(Debug)]
enum Refused {
    InWords(String),
    Unstartable,
}

fn start_launched_by(mut launch: Command) -> Result<Child, Refused> {
    let mut standing = seeddesk_tool_sandbox::descriptor_limit::for_child(&mut launch)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| Refused::Unstartable)?;
    // The answer is the launch's first line and its only one, so this reads
    // exactly one and then lets go of the pipe. What the launch does after
    // that is stand there for as long as the program runs.
    let said = standing
        .stdout
        .take()
        .map(|answer| {
            let mut line = String::new();
            let _ = BufReader::new(answer).read_line(&mut line);
            line
        })
        .unwrap_or_default();
    let said = said.trim();
    if said == LAUNCH_STARTED {
        return Ok(standing);
    }
    let _ = standing.wait();
    Err(Refused::InWords(
        said.strip_prefix(LAUNCH_REFUSED)
            .unwrap_or(SILENT_LAUNCH)
            .to_owned(),
    ))
}

/// Starts and reaps one program, independently of the window that asked.
/// The window's descendant-aware holder owns the inherited session bus.
#[must_use]
pub fn launch(path: &Path) -> i32 {
    let activation_token = take_activation_environment();
    hold(path, activation_token.as_deref(), &mut std::io::stdout())
}

/// Acknowledge startup before waiting, so the window can report the actual
/// refusal or success while this helper keeps owning and reaping the program.
fn hold(path: &Path, activation_token: Option<&str>, answer: &mut impl Write) -> i32 {
    match start_waiting_out_a_writer(path, activation_token) {
        Ok(mut program) => {
            say(answer, LAUNCH_STARTED);
            let _ = program.wait();
            0
        }
        Err(refusal) => {
            say(answer, &format!("{LAUNCH_REFUSED}{refusal}"));
            1
        }
    }
}

fn say(answer: &mut impl Write, line: &str) {
    let _ = writeln!(answer, "{line}");
    let _ = answer.flush();
}

/// Fallback direct launch when the self-executable helper cannot run; inherits the window's session
/// bus without creating a second bus.
fn start_program_directly(path: &Path, activation_token: Option<&str>) -> Result<Child, String> {
    start_waiting_out_a_writer(path, activation_token)
}

fn start_waiting_out_a_writer(
    path: &Path,
    activation_token: Option<&str>,
) -> Result<Child, String> {
    // Watched only once a writer is met, which most starts never do.
    let mut writes = None;
    start_with_retry(
        || start_program_once(path, activation_token),
        Instant::now,
        |deadline| writer_let_go(path, &mut writes, deadline),
    )
}

fn start_with_retry<T>(
    mut start: impl FnMut() -> std::io::Result<T>,
    mut clock: impl FnMut() -> Instant,
    mut writer_let_go: impl FnMut(Instant) -> bool,
) -> Result<T, String> {
    let deadline = clock() + BUSY_PATIENCE;
    loop {
        let error = match start() {
            Ok(program) => return Ok(program),
            Err(error) => error,
        };
        if error.raw_os_error() != Some(ETXTBSY) || clock() >= deadline || !writer_let_go(deadline)
        {
            return Err(match error.raw_os_error() {
                Some(ENOEXEC) => NOT_A_PROGRAM.to_owned(),
                Some(EACCES) => RUN_REFUSED.to_owned(),
                Some(ENOENT) => NOTHING_TO_RUN.to_owned(),
                Some(ETXTBSY) => STILL_BEING_WRITTEN.to_owned(),
                _ => format!("{error}"),
            });
        }
    }
}

/// Wait for a write-close event until `deadline`: starts watching on first ETXTBSY and retries once
/// immediately in case the writer closed before the watch attached; unwatchable files fail
/// immediately.
fn writer_let_go(path: &Path, writes: &mut Option<Option<Changes>>, deadline: Instant) -> bool {
    match writes {
        None => {
            *writes = Some(Changes::of(path).ok());
            true
        }
        Some(Some(changes)) => changes
            .wait(&|| deadline.checked_duration_since(Instant::now()))
            .unwrap_or(false),
        Some(None) => false,
    }
}

fn start_program_once(path: &Path, activation_token: Option<&str>) -> std::io::Result<Child> {
    let mut command = Command::new(path);
    // Somewhere to be. A program started from a folder belongs in it, which is
    // what makes a relative path typed into it mean what the window shows.
    if let Some(directory) = path.parent() {
        command.current_dir(directory);
    }
    set_activation_environment(&mut command, activation_token);
    // Restore the original RLIMIT_NOFILE only when `runs_by_itself` is true: adding a `pre_exec`
    // hook causes Rust std to use `execvp`, which executes non-ELF/non-shebang files via `/bin/sh`
    // instead of failing ENOEXEC.
    if seeddesk_tool_sandbox::descriptor_limit::raised() && runs_by_itself(path) {
        seeddesk_tool_sandbox::descriptor_limit::for_child(&mut command);
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
}

/// Whether `path` starts as a program the kernel runs without a shell: a
/// native executable or a script naming its interpreter.
fn runs_by_itself(path: &Path) -> bool {
    use std::io::Read;
    let mut start = [0u8; 4];
    std::fs::File::open(path)
        .and_then(|mut file| file.read_exact(&mut start))
        .is_ok_and(|()| start == *b"\x7fELF" || start.starts_with(b"#!"))
}

const XDG_ACTIVATION_TOKEN_ENVIRONMENT: &str = "XDG_ACTIVATION_TOKEN";
const DESKTOP_STARTUP_ID_ENVIRONMENT: &str = "DESKTOP_STARTUP_ID";
const MAX_ACTIVATION_TOKEN_BYTES: usize = 512;

fn valid_activation_token(token: &str) -> bool {
    !token.is_empty()
        && token.len() <= MAX_ACTIVATION_TOKEN_BYTES
        && !token.chars().any(char::is_control)
}

/// Put a one-use activation proof into exactly the process expected to
/// consume it. Clearing both names first prevents an ambient or already-used
/// token from crossing another process boundary.
fn set_activation_environment(command: &mut Command, activation_token: Option<&str>) {
    command
        .env_remove(XDG_ACTIVATION_TOKEN_ENVIRONMENT)
        .env_remove(DESKTOP_STARTUP_ID_ENVIRONMENT);
    if let Some(token) = activation_token.filter(|token| valid_activation_token(token)) {
        command
            .env(XDG_ACTIVATION_TOKEN_ENVIRONMENT, token)
            .env(DESKTOP_STARTUP_ID_ENVIRONMENT, token);
    }
}

/// Consume the proof before starting the program that may use it once.
fn take_activation_environment() -> Option<String> {
    let token = std::env::var(XDG_ACTIVATION_TOKEN_ENVIRONMENT).ok();
    std::env::remove_var(XDG_ACTIVATION_TOKEN_ENVIRONMENT);
    std::env::remove_var(DESKTOP_STARTUP_ID_ENVIRONMENT);
    token.filter(|token| valid_activation_token(token))
}

fn collect(started: &mut Vec<Child>) {
    started.retain_mut(|launch| matches!(launch.try_wait(), Ok(None)));
}

fn compare_pictures(paths: &[PathBuf; 2]) -> Result<(), String> {
    let body = serde_json::to_vec(&serde_json::json!({
        "service":"application_launcher", "version":1, "operation":"launch_command",
        "application":"notepad",
        "arguments":[format!("--compare-images={}", crate::drag::uri_list(paths))],
    }))
    .map_err(|error| error.to_string())?;
    let answer: serde_json::Value = serde_json::from_slice(&crate::desktop_service::call(&body)?)
        .map_err(|error| error.to_string())?;
    if answer["version"] == 1 && answer["result"] == "launched" {
        Ok(())
    } else {
        Err(answer["reason"]
            .as_str()
            .unwrap_or(ui::text("Could not open the picture comparison."))
            .to_owned())
    }
}

fn done_owned(message: impl Into<ui::Presented>) -> Outcome {
    Outcome::localized(message, false, None, None)
}
fn failed_presented(message: ui::Presented) -> Outcome {
    Outcome::localized(message, true, None, None)
}
/// A sentence about a file in full, which names where it is, and what went wrong with it.
fn with_path(key: &'static str, path: &Path, reason: &str) -> String {
    let place = path.display().to_string();
    let mut arguments = vec![("path", place.as_str())];
    if !reason.is_empty() {
        arguments.push(("reason", reason));
    }
    ui::format_or_detail(
        key,
        &arguments,
        "File operation failed",
        format!("{place}\n{reason}"),
    )
}
fn failed(message: String) -> Outcome {
    Outcome {
        message,
        failed: true,
        ..Outcome::default()
    }
}

/// A channel retirement also covers requests whose enqueue succeeded but
/// which were still waiting when another send failed. This is not success.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkerSource {
    DeviceWatch,
    Search,
    MainListing,
    File,
    Router,
    Device,
    Network,
}

struct WorkerRetirement<'a> {
    source: WorkerSource,
    send: &'a Events,
    cancelled: Option<&'a std::sync::atomic::AtomicBool>,
}

impl Drop for WorkerRetirement<'_> {
    fn drop(&mut self) {
        if let Some(cancelled) = self.cancelled {
            cancelled.store(true, Ordering::Relaxed);
        }
        (self.send)(Event::WorkerStopped(self.source));
    }
}

/// Holds the latest navigation and runs it in its storage's [`crate::storage_admission`] cell so a
/// stalled drive never blocks other drives; if unstarted, retains the latest request for
/// [`Self::next`] in routing tests.
#[derive(Default)]
struct ListingLane {
    pending: std::sync::Mutex<(Option<ListingRequest>, bool, usize)>,
    changed: std::sync::Condvar,
    current: AtomicU64,
    model_current: AtomicU64,
    model_fence: std::sync::Mutex<()>,
    model_owner: crate::storage_admission::Owner,
    replies: crate::listing_worker::Replies,
    inputs: crate::listing_worker::InputNotices,
    active_inputs: std::sync::Mutex<Option<(u64, crate::listing_model::FactsSession)>>,
    custody: std::sync::Arc<crate::remote_places::ScanCustody>,
    owner: crate::storage_admission::Owner,
    runner: std::sync::OnceLock<(std::sync::Arc<ListingSend>, std::sync::Arc<ListingRead>)>,
}
impl ListingLane {
    fn start(
        self: &std::sync::Arc<Self>,
        send: std::sync::Arc<ListingSend>,
        read: std::sync::Arc<ListingRead>,
    ) {
        let _ = self.runner.set((send, read));
    }
    fn replace(self: &std::sync::Arc<Self>, request: u64, path: PathBuf) {
        self.replace_native(request, path, None);
    }
    fn close_active_inputs(&self) {
        if let Some((_, session)) = self.active_inputs.lock().unwrap().take() {
            session.close();
        }
    }
    fn replace_native(
        self: &std::sync::Arc<Self>,
        request: u64,
        path: PathBuf,
        object: Option<crate::gvfs_protocol::ObjectRef>,
    ) {
        self.model_owner.supersede();
        {
            let _fence = self.model_fence.lock().unwrap();
            self.model_current.store(0, Ordering::Relaxed);
            self.close_active_inputs();
            self.current.store(request, Ordering::Relaxed);
            self.custody.select(request);
        }
        // Whatever an earlier navigation still has waiting for a place is
        // not wanted any more; what has started finishes where it is.
        let generation = self.owner.supersede();
        if self.pending.lock().unwrap().1 {
            return;
        }
        let Some((send, read)) = self.runner.get() else {
            self.pending.lock().unwrap().0 = Some((request, path, object));
            self.changed.notify_one();
            return;
        };
        let target = match &object {
            Some(object) => crate::storage_admission::Target::Native {
                service: object.mount.service.clone(),
                id: object.mount.id.clone(),
            },
            None => crate::storage_admission::Target::Path(path.clone()),
        };
        let unanswered = Unanswered {
            lane: std::sync::Arc::clone(self),
            send: std::sync::Arc::clone(send),
            job: Some((request, path, object)),
        };
        self.owner.submit(
            generation,
            &target,
            crate::storage_admission::Priority::Base,
            listing_step(unanswered, std::sync::Arc::clone(read), false),
        );
    }
    fn replace_model(self: &std::sync::Arc<Self>, command: crate::listing_worker::Command) {
        if matches!(command.job, crate::listing_worker::Job::Cancel) {
            self.model_owner.supersede();
            let _fence = self.model_fence.lock().unwrap();
            self.model_current.store(0, Ordering::Relaxed);
            return;
        }
        let Some((send, _)) = self.runner.get() else {
            return;
        };
        let directory = command.job.directory().map(Path::to_path_buf);
        let reading = directory.is_some();
        let generation = self.model_owner.supersede();
        {
            let _fence = self.model_fence.lock().unwrap();
            self.model_current
                .store(command.identity, Ordering::Relaxed);
            if reading {
                self.close_active_inputs();
                self.current.store(command.identity, Ordering::Relaxed);
                self.custody.select(command.identity);
            }
        }
        if reading {
            self.owner.supersede();
        }
        let guard = ModelAnswer {
            lane: std::sync::Arc::clone(self),
            send: std::sync::Arc::clone(send),
            command: Some(command),
        };
        self.model_owner.submit(
            generation,
            // A model job works on a listing in memory: it waits on no drive.
            &directory.map_or(
                crate::storage_admission::Target::Memory,
                crate::storage_admission::Target::Path,
            ),
            crate::storage_admission::Priority::Base,
            model_step(guard, false),
        );
    }
    fn notify_inputs(
        &self,
        session: crate::listing_model::FactsSession,
        send: &std::sync::Arc<ListingSend>,
    ) {
        if self.inputs.replace(session) && !send(Event::ListingInputs(self.inputs.clone())) {
            self.close();
        }
    }
    fn record_resolution(
        &self,
        session: &crate::listing_model::FactsSession,
        entry: files::Entry,
        send: &std::sync::Arc<ListingSend>,
    ) {
        if session.record_resolution(entry) {
            self.notify_inputs(session.clone(), send);
        }
    }
    fn publish_model(
        self: &std::sync::Arc<Self>,
        response: crate::listing_worker::Response,
        replies: &crate::listing_worker::Replies,
        send: &std::sync::Arc<ListingSend>,
        for_model: bool,
    ) {
        let prepared = response.model().cloned();
        let identity = response.identity;
        let notify = {
            let _fence = self.model_fence.lock().unwrap();
            let current = if for_model {
                self.model_current.load(Ordering::Relaxed) == identity
            } else {
                self.is_current(identity)
            };
            current && replies.replace(response)
        };
        if notify && !send(Event::ListingReady(replies.clone())) {
            self.close();
        }
        if let Some(model) = prepared {
            if self.is_current(identity) {
                self.prepare_inputs(identity, &model, send);
            }
        }
    }
    fn prepare_inputs(
        self: &std::sync::Arc<Self>,
        request: u64,
        model: &crate::listing_model::Handle,
        send: &std::sync::Arc<ListingSend>,
    ) {
        let session = model.facts_session();
        {
            let _fence = self.model_fence.lock().unwrap();
            if !self.is_current(request) {
                return;
            }
            let mut active = self.active_inputs.lock().unwrap();
            if active
                .as_ref()
                .is_some_and(|(held, current)| *held == request && *current == session)
            {
                return;
            }
            *active = Some((request, session.clone()));
        }
        start_link_traversal(
            self,
            send,
            request,
            LinkRows::Snapshot(model.pending_links()),
            Some(session),
        );
    }
    /// Find out what one link in the shown folder leads to, because somebody
    /// opened it: ahead of filling in details, with an answer of its own.
    fn resolve(self: &std::sync::Arc<Self>, request: u64, path: PathBuf) {
        let Some((send, _)) = self.runner.get() else {
            return;
        };
        let view = self.current.load(Ordering::Relaxed);
        let inputs = self
            .active_inputs
            .lock()
            .unwrap()
            .as_ref()
            .filter(|(request, _)| *request == view)
            .map(|(_, session)| session.clone());
        let inputs_lane = std::sync::Arc::clone(self);
        let lane = std::sync::Arc::clone(self);
        let send = std::sync::Arc::clone(send);
        look_at_link(
            &self.owner,
            path,
            crate::storage_admission::Priority::Activation,
            LinkLookup {
                path: None,
                wanted: Box::new(move || lane.is_current(view)),
                deliver: Some(Box::new(move |entry, _| {
                    if let Some(session) = &inputs {
                        inputs_lane.record_resolution(session, entry.clone(), &send);
                    }
                    send(Event::LinkResolved { request, entry });
                })),
            },
        );
    }
    fn cancel(&self) {
        self.model_owner.supersede();
        {
            let _fence = self.model_fence.lock().unwrap();
            self.model_current.store(0, Ordering::Relaxed);
            self.close_active_inputs();
            self.current.store(0, Ordering::Relaxed);
        }
        // End native scan authority now, even if its physical reader is
        // still blocked. The storage admission stays with that reader.
        self.custody.select(0);
        self.owner.supersede();
        self.pending.lock().unwrap().0 = None;
    }
    fn close(&self) {
        self.cancel();
        self.owner.close();
        self.model_owner.close();
        self.pending.lock().unwrap().1 = true;
        self.changed.notify_all();
    }
    #[cfg(test)]
    fn next(&self) -> Option<(u64, PathBuf, Option<crate::gvfs_protocol::ObjectRef>)> {
        let mut pending = self.pending.lock().unwrap();
        loop {
            if pending.1 {
                return None;
            }
            if let Some(request) = pending.0.take() {
                pending.2 += 1;
                return Some(request);
            }
            pending = self.changed.wait(pending).unwrap();
        }
    }
    #[cfg(test)]
    fn finished(&self) {
        self.pending.lock().unwrap().2 -= 1;
    }
    /// Whether the current navigation waits because the storage it reads
    /// already has as many operations as it may run.
    fn report_capacity(&self, request: u64, send: &LocalEvents<'_>) {
        let waiting = if self.model_current.load(Ordering::Relaxed) == request {
            self.model_owner.waiting(self.model_owner.generation())
        } else {
            self.is_current(request) && self.owner.waiting(self.owner.generation())
        };
        send(Event::ListingCapacity { request, waiting });
    }
    fn is_current(&self, request: u64) -> bool {
        self.current.load(Ordering::Relaxed) == request
    }
}

struct ModelAnswer {
    lane: std::sync::Arc<ListingLane>,
    send: std::sync::Arc<ListingSend>,
    command: Option<crate::listing_worker::Command>,
}
impl ModelAnswer {
    fn publish(
        &self,
        response: crate::listing_worker::Response,
        replies: &crate::listing_worker::Replies,
    ) {
        self.lane.publish_model(response, replies, &self.send, true);
    }
}
impl Drop for ModelAnswer {
    fn drop(&mut self) {
        if let Some(command) = self.command.take() {
            self.publish(
                crate::listing_worker::Response {
                    identity: command.identity,
                    result: Err(ui::text(
                        "This folder could not be read: its reader stopped. Refresh to try again.",
                    )
                    .into()),
                },
                &command.replies,
            );
        }
    }
}
fn model_step(mut answer: ModelAnswer, confined: bool) -> crate::storage_admission::Step {
    use crate::storage_admission::{Next, Reach, Target};
    Box::new(move |admitted| {
        let Some(command) = answer.command.as_ref() else {
            return Next::Done;
        };
        let identity = command.identity;
        if answer.lane.model_current.load(Ordering::Relaxed) != identity {
            return Next::Done;
        }
        let directory = command.job.directory().map(Path::to_path_buf);
        let reading = directory.is_some();
        let held = match &directory {
            Some(path) if !confined => match admitted.reach(path) {
                Reach::Unconfined => None,
                Reach::Held(held) => Some(held),
                Reach::Fallback => return Next::Continue(Target::Opaque, model_step(answer, true)),
            },
            _ => None,
        };
        (answer.send)(Event::ListingCapacity {
            request: identity,
            waiting: false,
        });
        let through = held.as_ref().map(crate::storage_admission::Held::path);
        let run = |source: Option<crate::listing_model::ReadSource<'_>>| {
            crate::listing_worker::execute_from(
                command,
                &|| answer.lane.model_current.load(Ordering::Relaxed) != identity,
                source,
            )
        };
        let response = match &directory {
            Some(path) => with_directory_reader(path, through.as_deref(), |reader| {
                run(Some(crate::listing_model::ReadSource {
                    reader,
                    links: files::LinkPolicy::Defer,
                }))
            }),
            None => run(None),
        };
        let replies = command.replies.clone();
        answer.command = None;
        if reading {
            answer.lane.custody.release(identity);
        }
        if let Some(response) = response {
            answer.publish(response, &replies);
        }
        Next::Done
    })
}

type ListingRequest = (u64, PathBuf, Option<crate::gvfs_protocol::ObjectRef>);
/// Read one navigation. The path in the middle, when there is one, is the
/// descriptor-held name of the folder as the storage admission reached it,
/// which is what is read; the answer still names the folder by its path.
#[allow(clippy::large_enum_variant)]
enum ListingAnswer {
    Event(Event),
    Model(crate::listing_worker::Response),
}
impl From<Event> for ListingAnswer {
    fn from(event: Event) -> Self {
        Self::Event(event)
    }
}
type ListingRead =
    dyn Fn(ListingRequest, Option<&Path>, &dyn Fn() -> bool) -> Option<ListingAnswer> + Send + Sync;
type ListingSend = dyn Fn(Event) -> bool + Send + Sync;

/// A navigation's reading, which answers the window even when it is never
/// read: a reader that could not be started, or one that stopped partway,
/// leaves the current navigation with a failure instead of waiting forever.
struct Unanswered {
    lane: std::sync::Arc<ListingLane>,
    send: std::sync::Arc<ListingSend>,
    job: Option<ListingRequest>,
}

impl Drop for Unanswered {
    fn drop(&mut self) {
        let Some((request, path, object)) = self.job.take() else {
            return;
        };
        self.lane.custody.release(request);
        if !self.lane.is_current(request) {
            return;
        }
        let reason =
            ui::text("This folder could not be read: its reader stopped. Refresh to try again.");
        (self.send)(match object {
            Some(object) => Event::RemoteListed {
                request,
                path,
                object,
                result: Err(reason.into()),
            },
            None => Event::DirectoryListed {
                request,
                path,
                entries: Err(reason.into()),
            },
        });
    }
}

/// Run a listing in its storage cell via the resolved handle; if a symlink or mount change escapes
/// that cell, re-route to the shared fallback so waits aren't charged to the wrong drive.
fn listing_step(
    mut unanswered: Unanswered,
    read: std::sync::Arc<ListingRead>,
    confined: bool,
) -> crate::storage_admission::Step {
    use crate::storage_admission::{Next, Reach, Target};
    Box::new(move |admitted| {
        let Some(job) = unanswered.job.as_ref() else {
            return Next::Done;
        };
        let request = job.0;
        if !unanswered.lane.is_current(request) {
            return Next::Done;
        }
        let held = match (confined || job.2.is_some(), admitted.reach(&job.1)) {
            (true, _) | (false, Reach::Unconfined) => None,
            (false, Reach::Held(held)) => Some(held),
            (false, Reach::Fallback) => {
                return Next::Continue(Target::Opaque, listing_step(unanswered, read, true));
            }
        };
        if !(unanswered.send)(Event::ListingCapacity {
            request,
            waiting: false,
        }) {
            unanswered.lane.close();
            return Next::Done;
        }
        // The guard keeps the navigation until its answer is handed over, so
        // a reading that panics still answers the window.
        let job = job.clone();
        let lane = std::sync::Arc::clone(&unanswered.lane);
        let through = held.as_ref().map(crate::storage_admission::Held::path);
        let answer = read(job, through.as_deref(), &|| !lane.is_current(request));
        lane.custody.release(request);
        unanswered.job = None;
        if let Some(answer) = answer {
            match answer {
                ListingAnswer::Event(answer) if lane.is_current(request) => {
                    let links = pending_links(&answer);
                    if !(unanswered.send)(answer) {
                        lane.close();
                    } else if !links.is_empty() {
                        start_link_traversal(
                            &lane,
                            &unanswered.send,
                            request,
                            LinkRows::Legacy(links.into()),
                            None,
                        );
                    }
                }
                ListingAnswer::Model(response) => {
                    lane.publish_model(response, &lane.replies, &unanswered.send, false);
                }
                _ => {}
            }
        }
        Next::Done
    })
}

fn pending_links(answer: &Event) -> Vec<PathBuf> {
    match answer {
        Event::DirectoryListed {
            entries: Ok(listing),
            ..
        } => listing
            .entries
            .iter()
            .filter(|entry| entry.link && entry.facts == files::Facts::Pending)
            .map(|entry| entry.path.clone())
            .collect(),
        _ => Vec::new(),
    }
}

const LINKS_IN_FLIGHT: usize = 2;

/// What one view's links point at, looked at a few at a time in the cells of
/// the storage each one leads to. The traversal is one cursor for the view,
/// not a job per row, and ends as soon as the window moves on.
struct LinkTraversal {
    lane: std::sync::Arc<ListingLane>,
    send: std::sync::Arc<ListingSend>,
    request: u64,
    links: std::sync::Mutex<LinkRows>,
    inputs: Option<crate::listing_model::FactsSession>,
}
enum LinkRows {
    Legacy(std::collections::VecDeque<PathBuf>),
    Snapshot(crate::listing_model::PendingLinks),
}
fn start_link_traversal(
    lane: &std::sync::Arc<ListingLane>,
    send: &std::sync::Arc<ListingSend>,
    request: u64,
    links: LinkRows,
    inputs: Option<crate::listing_model::FactsSession>,
) {
    let traversal = std::sync::Arc::new(LinkTraversal {
        lane: std::sync::Arc::clone(lane),
        send: std::sync::Arc::clone(send),
        request,
        links: std::sync::Mutex::new(links),
        inputs,
    });
    for _ in 0..LINKS_IN_FLIGHT {
        next_link(&traversal);
    }
}

fn next_link(traversal: &std::sync::Arc<LinkTraversal>) {
    if !traversal.lane.is_current(traversal.request) {
        return;
    }
    let path = match &mut *traversal.links.lock().unwrap() {
        LinkRows::Legacy(rows) => rows.pop_front(),
        LinkRows::Snapshot(rows) => {
            match rows.next(&mut || !traversal.lane.is_current(traversal.request)) {
                Ok(path) => path,
                Err(error) => {
                    if let Some(session) = &traversal.inputs {
                        session.fail(error);
                        if session.wake() {
                            traversal
                                .lane
                                .notify_inputs(session.clone(), &traversal.send);
                        }
                    }
                    None
                }
            }
        }
    };
    let Some(path) = path else {
        return;
    };
    let wanted = std::sync::Arc::clone(traversal);
    let answering = std::sync::Arc::clone(traversal);
    look_at_link(
        &traversal.lane.owner,
        path,
        crate::storage_admission::Priority::Enrichment,
        LinkLookup {
            path: None,
            wanted: Box::new(move || wanted.lane.is_current(wanted.request)),
            deliver: Some(Box::new(move |entry, more| {
                if let Some(session) = &answering.inputs {
                    answering
                        .lane
                        .record_resolution(session, entry, &answering.send);
                } else if !(answering.send)(Event::LinkFacts {
                    request: answering.request,
                    entry,
                }) {
                    answering.lane.close();
                    return;
                }
                // `next_link` ends the traversal itself once the window has
                // moved on.
                if more {
                    next_link(&answering);
                }
            })),
        },
    );
}

/// Look at what `path` leads to under `priority`, in the cells of the
/// storage the link lies on and then the storage it leads to.
fn look_at_link(
    owner: &crate::storage_admission::Owner,
    path: PathBuf,
    priority: crate::storage_admission::Priority,
    mut lookup: LinkLookup,
) {
    lookup.path = Some(path.clone());
    owner.submit(
        owner.generation(),
        &crate::storage_admission::Target::Path(path),
        priority,
        Box::new(move |admitted| lookup.read_link(admitted)),
    );
}

/// What one link's target says, and whether the traversal it belongs to may
/// go on to the next link afterwards.
type LinkDelivery = Box<dyn FnOnce(files::Entry, bool) + Send>;

/// Drop guard for an in-flight link lookup: if dropped while still wanted, reports the target
/// unreadable with continuation disabled (`false`) since drops can occur during admission changes.
struct LinkLookup {
    path: Option<PathBuf>,
    wanted: Box<dyn Fn() -> bool + Send>,
    deliver: Option<LinkDelivery>,
}

impl LinkLookup {
    /// First, in the cell of the storage the link lies on: where it leads,
    /// read through the folder it lies in as that cell reached it.
    fn read_link(
        self,
        admitted: &crate::storage_admission::Admitted,
    ) -> crate::storage_admission::Next {
        use crate::storage_admission::{Next, Reach, Target};
        let Some(path) = self.path.clone() else {
            return Next::Done;
        };
        if admitted.stopped() || !(self.wanted)() {
            return Next::Done;
        }
        let (Some(folder), Some(name)) = (path.parent(), path.file_name()) else {
            self.answer(path, None);
            return Next::Done;
        };
        let read = match admitted.reach(folder) {
            Reach::Held(held) => std::fs::read_link(held.path().join(name)),
            Reach::Unconfined => std::fs::read_link(&path),
            // Its folder is not provably this cell's: the fallback looks at
            // the link and its target by name.
            Reach::Fallback => return self.opaque_fallback(path),
        };
        let destination = match read {
            Ok(target) => folder.join(target),
            Err(_) => {
                self.answer(path, None);
                return Next::Done;
            }
        };
        Next::Continue(
            Target::Path(destination.clone()),
            Box::new(move |admitted: &crate::storage_admission::Admitted| {
                match admitted.reach(&destination) {
                    Reach::Held(held) => {
                        self.answer(path, Some(&held.path()));
                        Next::Done
                    }
                    Reach::Unconfined => {
                        self.answer(path, None);
                        Next::Done
                    }
                    Reach::Fallback => self.opaque_fallback(path),
                }
            }),
        )
    }

    fn opaque_fallback(self, path: PathBuf) -> crate::storage_admission::Next {
        crate::storage_admission::Next::Continue(
            crate::storage_admission::Target::Opaque,
            Box::new(move |_: &crate::storage_admission::Admitted| {
                self.answer(path, None);
                crate::storage_admission::Next::Done
            }),
        )
    }

    /// Then, in the cell of the storage it leads to: what is there, looked
    /// at through what was reached there when that could be shown to be the
    /// target, or by following the link otherwise.
    fn answer(mut self, path: PathBuf, through: Option<&Path>) {
        self.path = None;
        if !(self.wanted)() {
            return;
        }
        let name = link_file_name(&path);
        let entry = match through {
            Some(held) => files::follow(&mut FollowReader::Held(held.to_path_buf()), path, name),
            None => files::follow(&mut files::LocalReader, path, name),
        };
        if let Some(deliver) = self.deliver.take() {
            deliver(entry, true);
        }
    }
}

fn link_file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

enum FollowReader {
    Held(PathBuf),
    Never,
}

impl files::DirectoryReader for FollowReader {
    fn names(
        &mut self,
        _: &Path,
    ) -> std::io::Result<Box<dyn Iterator<Item = std::io::Result<std::ffi::OsString>>>> {
        Err(std::io::ErrorKind::Unsupported.into())
    }
    fn lstat(&mut self, _: &Path) -> std::io::Result<files::Observed> {
        match self {
            Self::Held(path) => files::DirectoryReader::lstat(&mut files::LocalReader, path),
            Self::Never => Err(std::io::ErrorKind::Unsupported.into()),
        }
    }
    fn stat(&mut self, _: &Path) -> std::io::Result<files::Observed> {
        match self {
            Self::Held(path) => files::DirectoryReader::stat(&mut files::LocalReader, path),
            Self::Never => Err(std::io::ErrorKind::Unsupported.into()),
        }
    }
}

impl Drop for LinkLookup {
    fn drop(&mut self) {
        let Some(path) = self.path.take() else {
            return;
        };
        if !(self.wanted)() {
            return;
        }
        let name = link_file_name(&path);
        let mut entry = files::follow(&mut FollowReader::Never, path, name);
        entry.facts = files::Facts::Unreadable(
            ui::text("What this link points at could not be looked at.").into(),
        );
        if let Some(deliver) = self.deliver.take() {
            deliver(entry, false);
        }
    }
}

fn with_directory_reader<T>(
    folder: &Path,
    through: Option<&Path>,
    run: impl FnOnce(&mut dyn files::DirectoryReader) -> T,
) -> T {
    match through {
        Some(held) => run(&mut Through {
            folder: folder.to_path_buf(),
            held: held.to_path_buf(),
        }),
        None => run(&mut files::LocalReader),
    }
}

fn read_listing(
    (request, path, remote): ListingRequest,
    through: Option<&Path>,
    cancelled: &dyn Fn() -> bool,
    custody: &crate::remote_places::ScanCustody,
) -> Option<ListingAnswer> {
    if let Some(object) = remote {
        let result =
            match crate::remote_places::list_owned(&path, &object, cancelled, request, custody) {
                Ok(Some(mut listing)) => {
                    // The window orders these rows itself; names already in
                    // its usual order cost it one look each, however many.
                    let usual = files::Sort::default();
                    listing
                        .entries
                        .sort_by(|left, right| files::compare(left, right, usual));
                    Ok(listing)
                }
                Ok(None) => return None,
                Err(reason) => Err(reason),
            };
        Some(
            Event::RemoteListed {
                request,
                path,
                object,
                result,
            }
            .into(),
        )
    } else {
        let result = with_directory_reader(&path, through, |reader| {
            let model = crate::listing_model::Handle::read_from(
                crate::listing_model::ReadSource {
                    reader,
                    links: files::LinkPolicy::Defer,
                },
                &path,
                crate::listing_model::Query::default(),
                crate::listing_model::Configuration::browser(),
                None,
                false,
                &mut || cancelled(),
            )?;
            model
                .window(0, &mut || cancelled())
                .map(crate::listing_worker::Reply::Window)
        });
        if cancelled() {
            None
        } else {
            Some(ListingAnswer::Model(crate::listing_worker::Response {
                identity: request,
                result: result.map_err(|error: std::io::Error| error.to_string()),
            }))
        }
    }
}

/// The real filesystem, asked about one folder through the descriptor that
/// holds it: its names and their details come from exactly what was reached,
/// while every entry keeps the folder's own path.
struct Through {
    folder: PathBuf,
    held: PathBuf,
}

impl Through {
    fn held(&self, path: &Path) -> PathBuf {
        match path.strip_prefix(&self.folder) {
            Ok(rest) if rest.as_os_str().is_empty() => self.held.clone(),
            Ok(rest) => self.held.join(rest),
            Err(_) => path.to_path_buf(),
        }
    }
}

impl files::DirectoryReader for Through {
    fn names(
        &mut self,
        directory: &Path,
    ) -> std::io::Result<Box<dyn Iterator<Item = std::io::Result<std::ffi::OsString>>>> {
        files::DirectoryReader::names(&mut files::LocalReader, &self.held(directory))
    }
    fn lstat(&mut self, path: &Path) -> std::io::Result<files::Observed> {
        files::DirectoryReader::lstat(&mut files::LocalReader, &self.held(path))
    }
    fn stat(&mut self, path: &Path) -> std::io::Result<files::Observed> {
        files::DirectoryReader::stat(&mut files::LocalReader, &self.held(path))
    }
}

struct SpaceQuery {
    serial: u64,
    request: u64,
    path: PathBuf,
}

#[derive(Default)]
struct SpaceState {
    current: u64,
    pending: Option<SpaceQuery>,
    active: Option<std::sync::Arc<crate::wait::Flag>>,
    closed: bool,
}

/// One owned measurement and one newest pending path. A stop request never
/// releases the active slot: only read_space's reap receipt permits another df.
#[derive(Default)]
struct SpaceLane {
    state: std::sync::Mutex<SpaceState>,
    changed: std::sync::Condvar,
}

impl SpaceLane {
    fn replace(&self, request: u64, path: PathBuf) -> bool {
        let mut state = self.state.lock().unwrap();
        if state.closed {
            return false;
        }
        state.current = state
            .current
            .checked_add(1)
            .expect("space identity exhausted");
        if let Some(stopped) = &state.active {
            stopped.raise();
        }
        state.pending = Some(SpaceQuery {
            serial: state.current,
            request,
            path,
        });
        self.changed.notify_one();
        true
    }

    fn cancel(&self) {
        let mut state = self.state.lock().unwrap();
        state.pending = None;
        if let Some(stopped) = &state.active {
            stopped.raise();
        }
    }

    fn close(&self) {
        let mut state = self.state.lock().unwrap();
        state.closed = true;
        state.pending = None;
        if let Some(stopped) = &state.active {
            stopped.raise();
        }
        self.changed.notify_all();
    }

    fn next(&self) -> Option<(SpaceQuery, std::sync::Arc<crate::wait::Flag>)> {
        let mut state = self.state.lock().unwrap();
        loop {
            if state.closed {
                return None;
            }
            if let Some(query) = state.pending.take() {
                let stopped =
                    std::sync::Arc::new(crate::wait::Flag::new().expect("a space stop token"));
                state.active = Some(std::sync::Arc::clone(&stopped));
                return Some((query, stopped));
            }
            state = self.changed.wait(state).unwrap();
        }
    }

    fn finished(&self, serial: u64) -> bool {
        let mut state = self.state.lock().unwrap();
        let stopped = state.active.take().expect("one active space query");
        !state.closed && state.current == serial && !stopped.is_raised()
    }
}

struct CloseSpaceOnDrop(std::sync::Arc<SpaceLane>);
impl Drop for CloseSpaceOnDrop {
    fn drop(&mut self) {
        self.0.close();
    }
}

fn run_space(
    lane: &SpaceLane,
    send: &LocalEvents<'_>,
    mut read: impl FnMut(&Path, std::sync::Arc<crate::wait::Flag>) -> Option<devices::Space>,
) {
    while let Some((query, stopped)) = lane.next() {
        let space = read(&query.path, stopped);
        if lane.finished(query.serial)
            && !send(Event::SpaceMeasured {
                request: query.request,
                path: query.path,
                space,
            })
        {
            lane.close();
            break;
        }
    }
}

fn route_space_request(request: Request, lane: &SpaceLane) -> Option<Request> {
    match request {
        Request::SpaceMeasured { request, path } => {
            lane.replace(request, path);
            None
        }
        Request::CancelMainListing => {
            lane.cancel();
            Some(Request::CancelMainListing)
        }
        request => Some(request),
    }
}

fn spawn_retired<F: Fn(Event) -> bool + Send + Sync + 'static>(
    name: Option<&str>,
    source: WorkerSource,
    send: std::sync::Arc<F>,
    cancelled: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    run: impl FnOnce(&F, Option<&std::sync::atomic::AtomicBool>) + Send + 'static,
) {
    let mut builder = std::thread::Builder::new();
    if let Some(name) = name {
        builder = builder.name(name.into());
    }
    builder
        .spawn(move || {
            let _retirement = WorkerRetirement {
                source,
                send: send.as_ref(),
                cancelled: cancelled.as_deref(),
            };
            run(send.as_ref(), cancelled.as_deref());
        })
        .expect("a worker thread");
}

pub fn spawn(send: impl Fn(Event) -> bool + Send + Sync + 'static) -> Sender<Request> {
    // Once per process, on a thread of its own: a leftover can be on storage
    // that is slow to answer, and no window waits for it.
    static LEFTOVERS: std::sync::Once = std::sync::Once::new();
    LEFTOVERS.call_once(|| {
        let _ = std::thread::Builder::new()
            .name("file-explorer-leftovers".into())
            .spawn(archive::remove_leftover_workspaces);
    });
    let (commands, receiver) = std::sync::mpsc::channel::<Request>();
    let (file_commands, file_receiver) = std::sync::mpsc::channel();
    let (network_commands, network_receiver) = std::sync::mpsc::channel();
    let (device_commands, device_receiver) = std::sync::mpsc::channel();
    let send = std::sync::Arc::new(send);
    let cancelled = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let copy_fence = std::sync::Arc::new(std::sync::Mutex::new(
        crate::remote_places::CopyFence::default(),
    ));
    let file_copy_fence = std::sync::Arc::clone(&copy_fence);
    let readings = std::sync::Arc::new(Readings::default());
    let file_readings = std::sync::Arc::clone(&readings);
    spawn_retired(
        Some("file-explorer-disks"),
        WorkerSource::File,
        std::sync::Arc::clone(&send),
        Some(std::sync::Arc::clone(&cancelled)),
        move |send, cancelled| {
            run_cancellable(
                &|| file_receiver.recv().ok(),
                &|event| send(event),
                cancelled.unwrap(),
                &file_copy_fence,
                &file_readings,
            );
        },
    );
    let listing = std::sync::Arc::new(ListingLane::default());
    let listing_send = std::sync::Arc::clone(&send);
    let listing_custody = std::sync::Arc::clone(&listing.custody);
    listing.start(
        std::sync::Arc::new(move |event| listing_send(event)),
        std::sync::Arc::new(move |job, through, cancelled| {
            read_listing(job, through, cancelled, &listing_custody)
        }),
    );
    let search = crate::file_search_worker::spawn(std::sync::Arc::clone(&send));
    let git_send = std::sync::Arc::clone(&send);
    let git = git_lane::spawn(std::sync::Arc::new(move |event| git_send(event)));
    let space = std::sync::Arc::new(SpaceLane::default());
    let space_work = std::sync::Arc::clone(&space);
    let space_send = std::sync::Arc::clone(&send);
    if std::thread::Builder::new()
        .name("file-explorer-space".into())
        .spawn(move || {
            let _lifetime = CloseSpaceOnDrop(std::sync::Arc::clone(&space_work));
            run_space(&space_work, &|event| space_send(event), |path, stopped| {
                devices::read_space_cancellable(path, stopped).ok()
            });
        })
        .is_err()
    {
        space.close();
    }
    let router_send = std::sync::Arc::clone(&send);
    std::thread::spawn(move || {
        let _space_lifetime = CloseSpaceOnDrop(std::sync::Arc::clone(&space));
        let _search_lifetime =
            crate::file_search_worker::CloseOnDrop(std::sync::Arc::clone(&search));
        let _git_lifetime = git.clone().map(git_lane::CloseOnDrop);
        let _retirement = WorkerRetirement {
            source: WorkerSource::Router,
            send: router_send.as_ref(),
            cancelled: Some(&cancelled),
        };
        let mut holder_canceller = None;
        let checks = std::sync::Arc::new(foreground::Executor::default());
        let check_send = std::sync::Arc::clone(&router_send);
        let started = Started::default();
        while let Ok(request) = receiver.recv() {
            // Programs that ended are let go of as the window goes on asking for things.
            if let Ok(mut running) = started.try_lock() {
                collect(&mut running);
            }
            if is_light(&request) {
                let send = std::sync::Arc::clone(&check_send);
                let started = std::sync::Arc::clone(&started);
                // Taken here, in the order of the requests, so that a drive put away next waits
                // for it.
                let reading = reads_folders(&request).then(|| readings.begin());
                checks.submit(
                    foreground::Kind::Foreground,
                    Box::new(move |able| {
                        let answer = if able {
                            answer_light(request, &started)
                        } else {
                            light_unstarted(request)
                        };
                        drop(reading);
                        if let Some(answer) = answer {
                            send(answer);
                        }
                    }),
                );
                continue;
            }
            // A check somebody is waiting on never queues behind the serial
            // file worker or behind other checks stuck on slow storage.
            if let Request::InspectProperties(command) = request {
                let send = std::sync::Arc::clone(&check_send);
                checks.submit(
                    foreground::Kind::Foreground,
                    Box::new(move |started| {
                        if started {
                            command.run(&|found| send(Event::Properties(found)));
                        } else {
                            send(Event::Properties(
                                command.unstarted(ui::text("check.unstarted")),
                            ));
                        }
                    }),
                );
                continue;
            }
            if is_check(&request) {
                let send = std::sync::Arc::clone(&check_send);
                checks.submit(
                    foreground::Kind::Foreground,
                    Box::new(move |started| {
                        let answer = if started {
                            check_answer(request).ok()
                        } else {
                            check_unstarted(request)
                        };
                        if let Some(answer) = answer {
                            send(answer);
                        }
                    }),
                );
                continue;
            }
            // Space has its own executor and cancellation token; a blocked df
            // never reaches the finite file-operation or navigation receivers.
            let Some(request) = route_space_request(request, &space) else {
                continue;
            };
            if let Request::CancelHolderQuery(command) = request {
                queue_holder_cancellation(&mut holder_canceller, command, &router_send);
                continue;
            }
            if let Request::Search(command) = request {
                search.submit(command);
                continue;
            }
            // Git has a lane of its own: a large repository holds up nothing
            // else, and only the newest question about it is answered.
            if let Request::Git { request, path } = request {
                if let Some(git) = &git {
                    git.ask(git_lane::Query { request, path });
                }
                continue;
            }
            // The sidebar's optional places have their own lane, so storage
            // that does not answer holds up neither listings nor file work.
            if let Request::DiscoverPlaces { home, generation } = request {
                let send = std::sync::Arc::clone(&router_send);
                crate::places::discover(
                    home,
                    generation,
                    std::sync::Arc::new(move |found: crate::places::Discovered| {
                        send(Event::PlacesDiscovered(found))
                    }),
                );
                continue;
            }
            // Pinned folders too: their document has one worker of its own and
            // each folder looked for another.
            if let Request::Pinned(ask) = request {
                let send = std::sync::Arc::clone(&router_send);
                let sink: crate::pinned::Sink =
                    std::sync::Arc::new(move |found| send(Event::Pinned(found)));
                crate::pinned::perform(ask, &sink);
                continue;
            }
            let retained = request.clone();
            let listing_request = match &request {
                Request::ListDirectory {
                    owner: crate::app::ListOwner::Main,
                    request,
                    ..
                }
                | Request::RemoteListing {
                    owner: crate::app::ListOwner::Main,
                    request,
                    ..
                } => Some(*request),
                Request::Listing(slot) => slot.pending_identity(),
                _ => None,
            };
            if !dispatch_request(
                request,
                &listing,
                &file_commands,
                &network_commands,
                &device_commands,
                &cancelled,
            ) {
                router_send(Event::RequestUndelivered(Box::new(retained)));
                break;
            }
            if let Some(request) = listing_request {
                listing.report_capacity(request, &|event| router_send(event));
            }
        }
        listing.close();
        search.close();
        checks.close();
        cancelled.store(true, Ordering::Relaxed);
    });
    spawn_retired(
        None,
        WorkerSource::Network,
        std::sync::Arc::clone(&send),
        None,
        move |send, _| loop {
            let (identity, request) = match network_receiver.recv_timeout(Duration::from_secs(2)) {
                Ok(request) => request,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    (None, crate::network_locations_protocol::Request::List)
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            };
            let event = match identity {
                Some(identity) => network_command_event(
                    crate::network::Command { identity, request },
                    crate::network_locations_protocol::call,
                ),
                None => Event::Network(crate::network_locations_protocol::call(&request)),
            };
            if !send(event) {
                break;
            }
        },
    );
    // A press on a device button never queues behind the watch, so its own
    // thread carries out requests while the watch below waits.
    spawn_retired(
        Some("file-explorer-device-work"),
        WorkerSource::Device,
        std::sync::Arc::clone(&send),
        None,
        move |send, _| {
            while let Ok(request) = device_receiver.recv() {
                if !send(device_command_event(request)) {
                    break;
                }
            }
        },
    );
    spawn_retired(
        Some("file-explorer-device-watch"),
        WorkerSource::DeviceWatch,
        send,
        None,
        move |send, _| {
            watch_devices(&|event| {
                if let Event::Removable(reply) = &event {
                    if let Ok(reply) = reply.as_ref() {
                        if let Some(snapshot) = &reply.snapshot.gvfs {
                            copy_fence.lock().unwrap().observe(snapshot);
                        }
                    }
                }
                send(event)
            });
        },
    );
    commands
}

/// Lazily start a single-slot cancellation worker so cancel calls bypass the blocked device lane;
/// closing the router drops the sender and lets it retire after its current call.
fn queue_holder_cancellation<F: Fn(Event) -> bool + Send + Sync + 'static>(
    worker: &mut Option<std::sync::mpsc::SyncSender<crate::app::HolderCancellation>>,
    command: crate::app::HolderCancellation,
    send: &std::sync::Arc<F>,
) {
    if worker.is_none() {
        let (queued, receive) = std::sync::mpsc::sync_channel(1);
        let reply = std::sync::Arc::clone(send);
        match std::thread::Builder::new()
            .name("file-explorer-holder-stop".into())
            .spawn(move || {
                run_holder_cancellations(&receive, &|event| reply(event), dev::call);
            }) {
            Ok(_) => *worker = Some(queued),
            Err(error) => {
                send(Event::HolderCancellation { identity: command.identity,
                    result: Box::new(Err(ui::format("Could not request Stop in the background: {error}. The inspection may still be running.", &[("error", &error.to_string())]))) });
                return;
            }
        }
    }
    if let Err(error) = worker
        .as_ref()
        .expect("cancellation worker")
        .try_send(command)
    {
        let command = match error {
            std::sync::mpsc::TrySendError::Full(command) => command,
            std::sync::mpsc::TrySendError::Disconnected(command) => {
                *worker = None;
                command
            }
        };
        send(Event::HolderCancellation { identity: command.identity,
            result: Box::new(Err(ui::text("The Stop helper could not accept the request. The inspection may still be running.").into())) });
    }
}

fn run_holder_cancellations(
    receive: &std::sync::mpsc::Receiver<crate::app::HolderCancellation>,
    send: &LocalEvents<'_>,
    mut call: impl FnMut(&dev::Request) -> Result<dev::Reply, String>,
) {
    while let Ok(command) = receive.recv() {
        if !send(holder_cancellation_event(command, &mut call)) {
            break;
        }
    }
}

fn holder_cancellation_event(
    command: crate::app::HolderCancellation,
    call: impl FnOnce(&dev::Request) -> Result<dev::Reply, String>,
) -> Event {
    Event::HolderCancellation {
        identity: command.identity,
        result: Box::new(call(&dev::Request::CancelHolderInspection {
            volume: command.volume,
            query: command.query,
        })),
    }
}

/// Long-poll the device service for live disk events; on connection failure, report service
/// unavailable and retry rather than falling back to local disk scanning.
fn watch_devices(send: &LocalEvents<'_>) {
    let mut seen = 0;
    loop {
        match dev::watch(seen) {
            Ok(reply) => {
                seen = reply.snapshot.revision;
                if !send(Event::Removable(Box::new(Ok(reply)))) {
                    return;
                }
            }
            Err(reason) => {
                if !send(Event::Removable(Box::new(Err(reason)))) {
                    return;
                }
                #[allow(clippy::disallowed_methods)]
                // sleep: exempt the device service's socket appearing
                // announces nothing this window could wait on
                std::thread::sleep(DEVICE_SERVICE_RETRY);
            }
        }
    }
}

/// How long the watcher waits before asking the device service again after it
/// could not be reached. Short enough that a service starting with the
/// session is picked up while the window is still being opened.
const DEVICE_SERVICE_RETRY: Duration = Duration::from_secs(2);

fn dispatch_request(
    request: Request,
    listing: &std::sync::Arc<ListingLane>,
    files: &Sender<Request>,
    network: &Sender<(
        Option<crate::network::SubmissionId>,
        crate::network_locations_protocol::Request,
    )>,
    devices: &Sender<DeviceCommand>,
    cancelled: &std::sync::atomic::AtomicBool,
) -> bool {
    match request {
        Request::Listing(slot) => {
            if let Some(command) = slot.take() {
                listing.replace_model(command);
            }
            true
        }
        Request::ListDirectory {
            owner: crate::app::ListOwner::Main,
            request,
            path,
        } => {
            listing.replace(request, path);
            true
        }
        Request::RemoteListing {
            owner: crate::app::ListOwner::Main,
            request,
            path,
            object,
        } => {
            listing.replace_native(request, path, Some(object));
            true
        }
        Request::CancelMainListing => {
            listing.cancel();
            true
        }
        Request::ResolveLink { request, path } => {
            listing.resolve(request, path);
            true
        }
        request => route_request(request, files, network, devices, cancelled),
    }
}

fn route_request(
    request: Request,
    files: &Sender<Request>,
    network: &Sender<(
        Option<crate::network::SubmissionId>,
        crate::network_locations_protocol::Request,
    )>,
    devices: &Sender<DeviceCommand>,
    cancelled: &std::sync::atomic::AtomicBool,
) -> bool {
    match request {
        Request::FileOperation(operation) => {
            if operation.copies() {
                cancelled.store(false, Ordering::Relaxed);
            }
            files.send(Request::FileOperation(operation)).is_ok()
        }
        Request::Network(request) => {
            if matches!(
                request,
                crate::network_locations_protocol::Request::Disconnect { .. }
            ) && files.send(Request::ClearHistory).is_err()
            {
                return false;
            }
            // Queue release of Undo references before any later file work,
            // without putting connection controls behind blocked I/O. A busy
            // unmount is reported normally and is never retried automatically.
            network.send((None, request)).is_ok()
        }
        Request::NetworkOwned(command) => network
            .send((Some(command.identity), command.request))
            .is_ok(),
        Request::DeviceOperation(operation) => {
            devices.send(DeviceCommand::Foreground(operation)).is_ok()
        }
        Request::RemoteDiscover { identity, service } => devices
            .send(DeviceCommand::Discover { identity, service })
            .is_ok(),
        Request::RemoteOperation(operation) => {
            devices.send(DeviceCommand::Remote(operation)).is_ok()
        }
        Request::Device(request) => devices.send(DeviceCommand::Control(request)).is_ok(),
        request => files.send(request).is_ok(),
    }
}

/// Only the App can mint a foreground operation. Observations and finite
/// preference/notification requests never borrow that operation's identity.
#[derive(Clone, Debug, PartialEq, Eq)]
enum DeviceCommand {
    Discover { identity: u64, service: String },
    Remote(crate::remote_places::Operation),
    Foreground(crate::app::DeviceOperation),
    Control(dev::Request),
}

fn network_command_event(
    command: crate::network::Command,
    call: impl FnOnce(
        &crate::network_locations_protocol::Request,
    ) -> Result<crate::network_locations_protocol::Reply, String>,
) -> Event {
    Event::NetworkOwned {
        identity: command.identity,
        reply: call(&command.request),
    }
}

fn device_command_event(command: DeviceCommand) -> Event {
    match command {
        DeviceCommand::Discover { identity, service } => Event::RemoteDiscovered {
            identity,
            result: crate::remote_places::discover(&service),
            service,
        },
        DeviceCommand::Remote(operation) => Event::RemoteCompleted {
            identity: operation.identity,
            result: crate::remote_places::operate(&operation),
        },
        DeviceCommand::Foreground(operation) => {
            let (identity, request) = operation.into_parts();
            Event::DeviceOperation {
                identity,
                result: Box::new(dev::call(&request)),
            }
        }
        DeviceCommand::Control(request) => {
            let result = if crate::app::DeviceOperation::accepts(&request)
                || matches!(request, dev::Request::Watch { .. })
            {
                Err(ui::text(
                    "This device operation was not admitted by its window. Nothing was changed.",
                )
                .into())
            } else {
                dev::call(&request)
            };
            Event::DeviceControl(Box::new(result))
        }
    }
}

#[cfg(test)]
#[path = "worker_space_tests.rs"]
mod space_tests;

#[cfg(test)]
mod tests {
    #[test]
    fn space_replacement_during_startup_keeps_only_the_newest_path_until_retirement() {
        let lane = super::SpaceLane::default();
        assert!(super::route_space_request(
            Request::SpaceMeasured {
                request: 1,
                path: PathBuf::from("/old")
            },
            &lane
        )
        .is_none());
        let events = Mutex::new(Vec::new());
        let mut starts = Vec::new();
        super::run_space(
            &lane,
            &|event| {
                events.lock().unwrap().push(event);
                lane.close();
                true
            },
            |path, stopped| {
                starts.push(path.to_path_buf());
                if path == Path::new("/old") {
                    // The token is installed before even an injected spawn can
                    // block. Requesting stop does not count as a reap receipt.
                    assert!(!stopped.is_raised());
                    for request in 2..100 {
                        assert!(lane.replace(request, PathBuf::from(format!("/{request}"))));
                    }
                    assert!(stopped.is_raised());
                    let state = lane.state.lock().unwrap();
                    assert!(state.active.is_some());
                    assert_eq!(state.pending.as_ref().unwrap().request, 99);
                    // A late successful response is deliberately returned after
                    // replacement; run_space must discard it before publication.
                }
                Some(devices::Space {
                    path: path.into(),
                    ..Default::default()
                })
            },
        );
        assert_eq!(starts, [PathBuf::from("/old"), PathBuf::from("/99")]);
        assert_eq!(
            *events.lock().unwrap(),
            [Event::SpaceMeasured {
                request: 99,
                path: PathBuf::from("/99"),
                space: Some(devices::Space {
                    path: PathBuf::from("/99"),
                    ..Default::default()
                })
            }]
        );
    }

    #[test]
    fn active_space_does_not_hold_local_file_work_or_navigation() {
        let directory = crate::test_support::Directory::new("space-independent-file-work");
        let original = directory.path.join("before");
        let renamed = directory.path.join("after");
        seeddesk_atomic_file::write(&original, b"local contents").unwrap();
        let lane = super::SpaceLane::default();
        lane.replace(1, PathBuf::from("/stalled"));
        super::run_space(
            &lane,
            &|_| panic!("the cancelled measurement is stale"),
            |_, stopped| {
                let mut router = RouterChannels::new();
                let rename = super::route_space_request(
                    Request::Rename {
                        path: original.clone(),
                        name: "after".into(),
                    },
                    &lane,
                )
                .unwrap();
                assert!(router.dispatch(rename));
                let events = router.drain_files();
                assert!(events
                    .iter()
                    .any(|event| matches!(event, Event::Done(outcome) if !outcome.failed)));
                assert_eq!(std::fs::read(&renamed).unwrap(), b"local contents");
                assert!(!original.exists());
                router.reopen_files();
                assert!(router.dispatch(Request::ListDirectory {
                    owner: crate::app::ListOwner::Main,
                    request: 41,
                    path: directory.path.clone(),
                }));
                assert_eq!(
                    router.listing.next(),
                    Some((41, directory.path.clone(), None))
                );
                router.listing.finished();
                assert!(
                    !stopped.is_raised(),
                    "file work never touches the Space stop token"
                );
                assert!(!router.cancelled.load(Ordering::Relaxed));
                let cancel = super::route_space_request(Request::CancelMainListing, &lane);
                assert_eq!(cancel, Some(Request::CancelMainListing));
                assert!(stopped.is_raised());
                lane.close();
                None
            },
        );
    }

    #[test]
    fn closing_space_during_startup_stops_the_active_child_and_discards_pending_work() {
        let lane = super::SpaceLane::default();
        lane.replace(1, PathBuf::from("/old"));
        super::run_space(
            &lane,
            &|_| panic!("closed receivers adopt nothing"),
            |_, stopped| {
                lane.replace(2, PathBuf::from("/new"));
                lane.close();
                assert!(stopped.is_raised());
                assert!(lane.state.lock().unwrap().active.is_some());
                None
            },
        );
        let state = lane.state.lock().unwrap();
        assert!(state.active.is_none());
        assert!(state.pending.is_none());
        assert!(state.closed);
    }

    #[test]
    fn main_listings_bypass_queued_file_operations_and_tree_listings_keep_their_ids() {
        use crate::app::ListOwner;
        let directory = Directory::new("listing-dispatch");
        std::fs::create_dir(directory.join("child")).unwrap();
        let mut app = new_app(&directory.path);
        app.undo_available = true;
        app.press_char(control(), "z");
        let operation = app
            .take_requests()
            .into_iter()
            .find(|request| matches!(request, Request::FileOperation(_)))
            .unwrap();
        let mut router = RouterChannels::new();
        assert!(router.dispatch(operation));
        assert!(router.dispatch(Request::ListDirectory {
            owner: ListOwner::Main,
            request: 71,
            path: directory.path.clone(),
        }));
        assert_eq!(
            router.listing.next(),
            Some((71, directory.path.clone(), None))
        );
        assert!(matches!(
            router.file_work.try_recv().unwrap(),
            Request::FileOperation(_)
        ));
        for request in [81, 82] {
            assert!(router.dispatch(Request::ListDirectory {
                owner: ListOwner::Tree,
                request,
                path: directory.path.clone(),
            }));
        }
        assert!(router.listing.pending.lock().unwrap().0.is_none());
        let events = router.drain_files();
        assert_eq!(events.len(), 2);
        for (event, identity) in events.iter().zip([81, 82]) {
            let Event::DirectoryListed {
                request,
                path,
                entries,
            } = event
            else {
                panic!("tree listing")
            };
            assert_eq!(*request, identity);
            assert_eq!(path, &directory.path);
            assert!(entries
                .as_ref()
                .unwrap()
                .entries
                .iter()
                .any(|entry| entry.path == directory.path.join("child")));
        }
    }

    #[test]
    fn the_listing_lane_keeps_only_latest_navigation_and_retirement_cancels_it() {
        let lane = std::sync::Arc::new(super::ListingLane::default());
        lane.replace(1, PathBuf::from("a"));
        assert_eq!(lane.next(), Some((1, PathBuf::from("a"), None)));
        for request in 2..100 {
            lane.replace(request, PathBuf::from("b"));
        }
        assert!(!lane.is_current(1));
        assert_eq!(lane.next(), Some((99, PathBuf::from("b"), None)));
        lane.replace(100, PathBuf::from("a"));
        lane.cancel();
        assert!(!lane.is_current(100));
        assert!(lane.pending.lock().unwrap().0.is_none());
        lane.close();
        assert_eq!(lane.next(), None);
    }

    #[test]
    fn listing_replacement_cancel_and_close_end_only_the_owned_native_scan() {
        let lane = Arc::new(super::ListingLane::default());
        let object = crate::gvfs_protocol::ObjectRef {
            mount: gvfs_handle(TEST_SERVICE, '2', 1),
            relative_path: String::new(),
        };
        let hold = |request| {
            let (lease, peer) = crate::gvfs_protocol::Lease::pair().unwrap();
            let lease = Arc::new(lease);
            assert!(lane.custody.hold(request, Arc::clone(&lease)));
            (lease, std::os::unix::net::UnixStream::from(peer))
        };
        let ended = |peer: &std::os::unix::net::UnixStream| {
            seeddesk_wait::ready(peer, seeddesk_wait::Interest::Ended, &seeddesk_wait::Now).unwrap()
        };
        lane.replace_native(1, PathBuf::from("native-a"), Some(object.clone()));
        let old_job = lane.next().unwrap();
        let (_old_reader, old_peer) = hold(1);
        assert!(!ended(&old_peer));

        // The old reader still holds its lease when navigation replaces it.
        lane.replace_native(2, PathBuf::from("native-b"), Some(object.clone()));
        assert!(ended(&old_peer));
        let (_replacement_reader, replacement_peer) = hold(2);
        drop(super::Unanswered {
            lane: Arc::clone(&lane),
            send: Arc::new(|_| panic!("a retired reader cannot answer")),
            job: Some(old_job),
        });
        lane.finished();
        assert!(!ended(&replacement_peer));

        lane.cancel();
        assert!(ended(&replacement_peer));
        let (late, late_peer) = crate::gvfs_protocol::Lease::pair().unwrap();
        let late_peer = std::os::unix::net::UnixStream::from(late_peer);
        assert!(!lane.custody.hold(2, Arc::new(late)));
        assert!(ended(&late_peer));

        lane.replace_native(3, PathBuf::from("native-c"), Some(object));
        let (_closing_reader, closing_peer) = hold(3);
        lane.close();
        assert!(ended(&closing_peer));
        assert_eq!(lane.next(), None);
    }

    #[test]
    fn replacement_inspection_distinguishes_absence_from_lookup_failures() {
        let folder = Path::new("/chosen");
        let names = vec!["present".into(), "absent".into()];
        let checked = super::inspect_replacements(folder, &names, |path| {
            if path.ends_with("present") {
                Ok(())
            } else {
                Err(std::io::ErrorKind::NotFound.into())
            }
        })
        .unwrap();
        assert_eq!(checked, vec![folder.join("present")]);
        for kind in [
            std::io::ErrorKind::PermissionDenied,
            std::io::ErrorKind::Other,
        ] {
            let refusal =
                super::inspect_replacements(folder, &names, |_| Err(kind.into())).unwrap_err();
            assert!(refusal.contains("/chosen/present"));
            assert!(refusal.contains(&std::io::Error::from(kind).to_string()));
        }
        let many = vec![std::ffi::OsString::from("present"); 10_001];
        assert_eq!(
            super::inspect_replacements(folder, &many, |_| Ok(()))
                .unwrap()
                .len(),
            many.len()
        );
    }

    const TEST_SERVICE: &str = "11111111111111111111111111111111";

    use super::{
        collect, done_owned, failed, hold, perform_many, run, start_launched_by,
        start_program_directly, start_program_once, start_waiting_out_a_writer, Completion, Event,
        Refused, BUSY_PATIENCE, ETXTBSY, LAUNCH_REFUSED, LAUNCH_STAND_IN, LAUNCH_STARTED,
        SILENT_LAUNCH, STILL_BEING_WRITTEN,
    };
    use crate::app::{Outcome, Request};
    use crate::devices;
    use crate::test_helpers::{
        control, device_snapshot, gvfs_handle, new_app, plain, run_worker_requests, test_volume,
        Directory,
    };
    use seeddesk_wait::{Changes, Process};
    use std::cell::RefCell;
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::channel;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    struct RouterChannels {
        listing: Arc<super::ListingLane>,
        files: Option<std::sync::mpsc::Sender<Request>>,
        file_work: std::sync::mpsc::Receiver<Request>,
        network: std::sync::mpsc::Sender<(
            Option<crate::network::SubmissionId>,
            crate::network_locations_protocol::Request,
        )>,
        network_work: std::sync::mpsc::Receiver<(
            Option<crate::network::SubmissionId>,
            crate::network_locations_protocol::Request,
        )>,
        devices: std::sync::mpsc::Sender<super::DeviceCommand>,
        device_work: std::sync::mpsc::Receiver<super::DeviceCommand>,
        cancelled: std::sync::atomic::AtomicBool,
    }

    impl RouterChannels {
        fn new() -> Self {
            let (files, file_work) = channel();
            let (network, network_work) = channel();
            let (devices, device_work) = channel();
            Self {
                listing: Arc::new(super::ListingLane::default()),
                files: Some(files),
                file_work,
                network,
                network_work,
                devices,
                device_work,
                cancelled: std::sync::atomic::AtomicBool::new(false),
            }
        }

        #[track_caller]
        fn dispatch(&self, request: Request) -> bool {
            super::dispatch_request(
                request,
                &self.listing,
                self.files.as_ref().expect("file channel open"),
                &self.network,
                &self.devices,
                &self.cancelled,
            )
        }

        #[track_caller]
        fn route(&self, request: Request) -> bool {
            super::route_request(
                request,
                self.files.as_ref().expect("file channel open"),
                &self.network,
                &self.devices,
                &self.cancelled,
            )
        }

        #[track_caller]
        fn drain_files(&mut self) -> Vec<Event> {
            drop(self.files.take());
            let events = Arc::new(Mutex::new(Vec::new()));
            let observed = Arc::clone(&events);
            run(&self.file_work, &move |event| {
                observed.lock().expect("the collector").push(event);
                true
            });
            let collected = std::mem::take(&mut *events.lock().expect("the collector"));
            collected
        }

        fn reopen_files(&mut self) {
            let (files, file_work) = channel();
            self.files = Some(files);
            self.file_work = file_work;
        }
    }

    fn terminal_events(events: &[Event]) -> Vec<&Event> {
        events
            .iter()
            .filter(|e| matches!(e, Event::Done(_) | Event::ArchivePasswordNeeded { .. }))
            .collect()
    }

    /// How long a test waits for something the system does on its own, which
    /// is far longer than it takes on a machine with nothing else to do and
    /// still an end rather than a hang on one that is busy.
    const PATIENCE: Duration = Duration::from_secs(90);

    #[test]
    fn listing_replies_preserve_the_actual_enqueued_request_identity() {
        let directory = Directory::new("worker-listing-request-identity");
        directory.write("kept", b"content");
        let first = crate::app::allocate_listing_request();
        let second = crate::app::allocate_listing_request();
        let events = run_worker_requests([
            Request::ListDirectory {
                owner: crate::app::ListOwner::Main,
                request: first,
                path: directory.path.clone(),
            },
            Request::ListDirectory {
                owner: crate::app::ListOwner::Main,
                request: second,
                path: directory.join("missing"),
            },
        ]);
        assert_eq!(events.len(), 2);
        match &events[0] {
            Event::DirectoryListed {
                request,
                path,
                entries,
            } => {
                assert_eq!(*request, first);
                assert_eq!(*path, directory.path);
                assert_eq!(entries.as_ref().unwrap().entries[0].name, "kept");
            }
            other => panic!("unexpected listing reply {other:?}"),
        }
        assert!(matches!(&events[1], Event::DirectoryListed {
            request, entries: Err(_), ..
        } if *request == second));
    }

    #[test]
    fn disconnect_does_not_wait_for_the_file_queue_but_releases_history_in_order() {
        use crate::network_locations_protocol::Request as NetworkRequest;
        let router = RouterChannels::new();
        let request = NetworkRequest::Disconnect {
            id: "fixture".into(),
        };
        assert!(router.route(Request::Network(request.clone())));
        assert!(router.route(Request::Undo));
        assert_eq!(router.network_work.try_recv().unwrap(), (None, request));
        assert_eq!(router.file_work.try_recv().unwrap(), Request::ClearHistory);
        assert_eq!(router.file_work.try_recv().unwrap(), Request::Undo);
    }

    #[test]
    fn owned_network_commands_keep_their_receipt_through_router_and_reply_adapter() {
        let mut owner = crate::network::Network::default();
        owner.edit(false);
        owner.key(crate::keys::Key::Character, plain(), Some("fixture.test"));
        owner.click(12);
        owner.key(
            crate::keys::Key::Character,
            plain(),
            Some("Fixture location"),
        );
        assert!(owner.enabled(16), "the submitted location is valid");
        owner.click(16);
        let command = owner.owned_requests.pop().unwrap();
        let router = RouterChannels::new();
        assert!(router.dispatch(Request::NetworkOwned(command.clone())));
        let (identity, request) = router.network_work.recv().unwrap();
        assert_eq!(identity, Some(command.identity));
        assert_eq!(request, command.request);
        assert!(router.dispatch(Request::Network(
            crate::network_locations_protocol::Request::List,
        )));
        assert_eq!(
            router.network_work.recv().unwrap(),
            (None, crate::network_locations_protocol::Request::List)
        );
        let event = super::network_command_event(command.clone(), |request| {
            assert!(matches!(
                request,
                crate::network_locations_protocol::Request::Save { connect: false, .. }
            ));
            Err("scripted refusal".into())
        });
        assert_eq!(
            event,
            Event::NetworkOwned {
                identity: command.identity,
                reply: Err("scripted refusal".into())
            }
        );
    }

    /// Queueing release is not release. Only the actual file-worker receipt
    /// lets the App forward its retained device operation, exactly once.
    #[test]
    fn putting_a_volume_away_waits_for_actual_undo_release_before_device_dispatch() {
        use crate::removable_devices_protocol::{
            Attachment, Request as DeviceRequest, VolumeState,
        };
        let directory = Directory::new("worker-device-history-barrier");
        let mut app = new_app(&directory.path);
        let attachment = Attachment::new(TEST_SERVICE, "drives/Cruzer/volume-1", 2);
        let drive = Attachment::new(TEST_SERVICE, "drives/Cruzer", 1);
        let mut volume = test_volume(
            TEST_SERVICE,
            "drives/Cruzer/volume-1",
            &drive,
            "Owned volume",
            VolumeState::Mounted,
        );
        volume.attachment = attachment.clone();
        volume.detail.clear();
        volume.mount_point = Some("/media/owned-volume".into());
        volume.filesystem = Some("ext4".into());
        volume.size = 4096;
        // Admit the service model through the real row converter. A managed
        // mounted volume has Removal::Unmount; a hand-built row with None
        // would display the fallback word but intentionally dispatch nothing.
        assert!(app.deliver_removable(device_snapshot(TEST_SERVICE, 0, Vec::new(), vec![volume])));
        assert_eq!(app.volumes.len(), 1);
        assert_eq!(
            crate::removable::secondary(&app.volumes[0]),
            Some(crate::removable::Ask::Unmount(attachment.clone()))
        );
        assert!(!app.foreground_pending());
        app.undo_available = true;
        app.volume_secondary(0);
        let pending = app.take_requests();
        let [Request::ReleaseDeviceHistory { identity }] = pending.as_slice() else {
            panic!("the operation must await history, got {pending:?}");
        };
        let identity = *identity;
        let mut router = RouterChannels::new();
        assert!(router.route(pending[0].clone()));
        assert!(
            router.device_work.try_recv().is_err(),
            "an enqueue is not a release"
        );
        assert!(app.undo_available);
        assert!(!app.device_history_released(identity + 1));
        assert_eq!(
            router.drain_files(),
            [Event::DeviceHistoryReleased { identity }]
        );
        assert!(
            router.device_work.try_recv().is_err(),
            "the UI has not accepted the receipt"
        );
        assert!(app.device_history_released(identity));
        assert!(!app.undo_available);
        assert!(!app.device_history_released(identity));
        let ready = app.take_requests();
        let [Request::DeviceOperation(operation)] = ready.as_slice() else {
            panic!("the retained operation was not released: {ready:?}");
        };
        assert_eq!(
            operation.clone().into_parts(),
            (identity, DeviceRequest::Unmount { volume: attachment })
        );
        router.reopen_files();
        assert!(router.route(ready[0].clone()));
        assert_eq!(
            router.device_work.try_recv().unwrap(),
            super::DeviceCommand::Foreground(operation.clone())
        );
        assert!(router.device_work.try_recv().is_err());
        assert!(router.route(Request::Device(DeviceRequest::List)));
        assert_eq!(
            router.device_work.try_recv().unwrap(),
            super::DeviceCommand::Control(DeviceRequest::List)
        );
    }

    #[test]
    fn a_router_retirement_reports_work_left_in_its_accepted_queue() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let output = Arc::clone(&events);
        let send = move |event| {
            output.lock().unwrap().push(event);
            true
        };
        let (commands, queued) = channel();
        commands
            .send(Request::ReleaseDeviceHistory { identity: 31 })
            .unwrap();
        commands
            .send(Request::ReleaseDeviceHistory { identity: 32 })
            .unwrap();
        let (files, file_work) = channel();
        drop(file_work);
        let (network, _network_work) = channel();
        let (devices, _device_work) = channel();
        let cancelled = std::sync::atomic::AtomicBool::new(false);
        {
            let _retirement = super::WorkerRetirement {
                source: super::WorkerSource::Router,
                send: &send,
                cancelled: Some(&cancelled),
            };
            assert!(!super::route_request(
                queued.recv().unwrap(),
                &files,
                &network,
                &devices,
                &cancelled,
            ));
            assert_eq!(
                queued.try_recv().unwrap(),
                Request::ReleaseDeviceHistory { identity: 32 }
            );
        }
        assert_eq!(
            *events.lock().unwrap(),
            [Event::WorkerStopped(super::WorkerSource::Router)]
        );
        assert!(cancelled.load(super::Ordering::Relaxed));
        cancelled.store(false, super::Ordering::Relaxed);
        let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _retirement = super::WorkerRetirement {
                source: super::WorkerSource::Router,
                send: &send,
                cancelled: Some(&cancelled),
            };
            panic!("controlled router unwind");
        }));
        assert!(unwound.is_err());
        assert_eq!(events.lock().unwrap().len(), 2);
        assert!(cancelled.load(super::Ordering::Relaxed));
    }

    #[test]
    fn an_unowned_device_mutation_is_refused_before_contacting_the_service() {
        use crate::removable_devices_protocol::{Attachment, Request as DeviceRequest};
        let event =
            super::device_command_event(super::DeviceCommand::Control(DeviceRequest::Unmount {
                volume: Attachment::new(TEST_SERVICE, "owned-volume", 1),
            }));
        assert!(matches!(event, Event::DeviceControl(result)
            if matches!(*result, Err(ref reason) if reason.contains("not admitted"))));
    }

    #[test]
    fn queued_history_release_drops_undo_without_changing_files() {
        let directory = Directory::new("worker-queued-history-release");
        directory.write("before", b"kept");
        let source = directory.join("before");
        let events = run_worker_requests([
            Request::Rename {
                path: source.clone(),
                name: "after".into(),
            },
            Request::ReleaseDeviceHistory { identity: 37 },
            Request::Undo,
        ]);
        assert!(matches!(events.first(), Some(Event::History(true))));
        let release = events
            .iter()
            .position(|event| matches!(event, Event::DeviceHistoryReleased { identity: 37 }))
            .unwrap();
        assert!(release > 0);
        assert!(!events
            .iter()
            .any(|event| matches!(event, Event::History(false))));
        assert!(
            matches!(events.last(), Some(Event::Done(outcome)) if outcome.failed),
            "Undo after the actual release has no retained transaction"
        );
        assert!(!source.exists());
        assert_eq!(std::fs::read(directory.join("after")).unwrap(), b"kept");
    }

    fn hang_guard() -> impl Fn() -> Option<Duration> {
        let deadline = Instant::now() + PATIENCE;
        move || deadline.checked_duration_since(Instant::now())
    }

    /// Test FIFO opened read-write so opening never blocks and pre-release writes buffer; dropping
    /// `Gate` closes the writer and sends EOF so failed tests don't leak blocked stand-ins.
    struct Gate {
        path: PathBuf,
        held: std::fs::File,
    }

    impl Gate {
        fn new(directory: &Path, name: &str) -> Self {
            let path = directory.join(name);
            rustix::fs::mkfifoat(
                rustix::fs::CWD,
                &path,
                rustix::fs::Mode::RUSR | rustix::fs::Mode::WUSR,
            )
            .expect("a FIFO");
            let held = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&path)
                .expect("the FIFO held open");
            Self { path, held }
        }

        fn waited_for(&self) -> String {
            format!("read _ < {}", self.path.display())
        }

        fn release(&self) {
            (&self.held)
                .write_all(b"\n")
                .expect("the stand-in released");
        }
    }

    fn program(directory: &Path, name: &str, body: &str) -> PathBuf {
        let path = directory.join(name);
        seeddesk_atomic_file::write(&path, format!("#!/bin/sh\n{body}\n")).expect("a file");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("the mode");
        path
    }

    /// Wait out ETXTBSY up to `PATIENCE` (beyond `BUSY_PATIENCE`) for test executables: sibling
    /// test threads forking during file creation inherit the open write fd until `exec`, causing
    /// transient ETXTBSY on loaded suites; other errors return immediately.
    fn start(path: &Path) -> Result<Child, String> {
        start_on_with_busy(path, || {})
    }

    fn start_on_with_busy(path: &Path, mut busy: impl FnMut()) -> Result<Child, String> {
        let deadline = Instant::now() + PATIENCE;
        loop {
            let started = start_waiting_out_a_writer(path, None);
            if started.as_ref().err().map(String::as_str) != Some(STILL_BEING_WRITTEN)
                || Instant::now() >= deadline
            {
                return started;
            }
            busy();
        }
    }

    /// Run `path` once and reap it, so that whatever was still writing it has
    /// demonstrably let go before the thing under test runs it itself. Only
    /// for a program whose running twice costs nothing.
    fn settle(path: &Path) {
        let mut entry = start(path).expect("it started");
        let _ = entry.wait();
    }

    /// Retry `Refused::Unstartable` up to `PATIENCE` while watching `path` (unlike `settle`,
    /// stand-ins block on `Gate` so they can't be pre-run); `InWords` and `Ok` return immediately.
    fn start_launch(path: &Path) -> Result<Child, Refused> {
        let writes = Changes::of(path).expect("the stand-in watched");
        let bound = hang_guard();
        loop {
            match start_launched_by(Command::new(path)) {
                Err(Refused::Unstartable) if writes.wait(&bound).expect("the stand-in watched") => {
                }
                outcome => return outcome,
            }
        }
    }

    #[test]
    fn a_closed_window_ends_the_worker() {
        let (sender, receiver) = channel::<Request>();
        drop(sender);
        assert!(receiver.recv().is_err());
    }

    #[test]
    fn file_work_happens_without_a_bus_and_reports_what_it_did() {
        let directory = Directory::new("worker-file-work");
        std::fs::create_dir_all(directory.join("into")).expect("a scratch directory");
        directory.write("a.txt", "one");

        let events = run_worker_requests([
            Request::Copy {
                from: directory.join("a.txt"),
                into: directory.join("into"),
            },
            Request::PermanentDelete {
                prepared: crate::deletion::prepare_for_test(vec![directory.join("a.txt")]),
            },
        ]);

        let events = terminal_events(&events);
        assert_eq!(events.len(), 2);
        assert!(matches!(
            events[0],
            Event::Done(Outcome { message, failed: false, .. }) if message.contains("Copied to a.txt")
        ));
        assert!(directory.join("into/a.txt").exists());
        assert!(!directory.join("a.txt").exists());
        assert!(matches!(
            events[1],
            Event::Done(Outcome { message, failed: false, .. }) if message.contains("Permanently deleted 1 item")
        ));
    }

    #[test]
    fn archive_work_crosses_the_worker_and_opens_the_finished_folder() {
        let directory = Directory::new("worker-archive-work");
        let source = directory.join("notes.txt");
        let archive = directory.join("notes.7z");
        let extracted = directory.join("notes");
        directory.write("notes.txt", "through the worker");

        let events = run_worker_requests([
            Request::CreateArchive {
                from: vec![source],
                destination: archive.clone(),
            },
            Request::ExtractArchive {
                archive,
                into: extracted.clone(),
                password: None,
            },
        ]);

        // Both pieces of work say how far along they are as they go, so what
        // they finally did is the last thing each one said rather than the
        // only thing.
        assert!(
            events
                .iter()
                .filter(|event| matches!(event, Event::Progress { .. }))
                .count()
                >= 2,
            "{events:?}"
        );
        let finished = terminal_events(&events);
        assert!(matches!(
            finished[0],
            Event::Done(Outcome { message, failed: false, open: None, .. })
                if message == "Compressed 1 item into notes.7z."
        ));
        assert!(matches!(
            finished[1],
            Event::Done(Outcome { message, failed: false, open: Some(open), .. })
                if message == "Extracted notes.7z." && open == &extracted
        ));
        assert_eq!(
            std::fs::read_to_string(extracted.join("notes.txt")).expect("the extracted file"),
            "through the worker"
        );
    }

    #[test]
    fn one_plural_request_performs_file_work_for_every_path() {
        let directory = Directory::new("worker-plural-file-work");
        std::fs::create_dir_all(directory.join("into")).expect("a scratch directory");
        // Empty files hold no bytes to measure by, so the items are counted.
        for name in ["a.txt", "b.txt"] {
            directory.write(name, "");
        }

        let events = run_worker_requests([Request::CopyMany {
            from: vec![directory.join("a.txt"), directory.join("b.txt")],
            into: directory.join("into"),
        }]);

        assert!(directory.join("into/a.txt").exists());
        assert!(directory.join("into/b.txt").exists());
        assert_eq!(
            events
                .iter()
                .filter_map(|event| match event {
                    Event::Progress { percent } => Some(*percent),
                    _ => None,
                })
                .collect::<Vec<_>>(),
            [0, 50],
            "how much is behind each item, before that item is touched"
        );
        assert!(matches!(
            events.last().expect("an outcome"),
            Event::Done(Outcome { message, failed: false, .. })
                if message == "Copied 2 items into into."
        ));
    }

    #[test]
    fn a_plural_operation_reports_the_completed_prefix_and_stops_at_a_failure() {
        let paths = [
            PathBuf::from("one"),
            PathBuf::from("two"),
            PathBuf::from("three"),
        ];
        let visited = RefCell::new(Vec::new());
        let reported = RefCell::new(Vec::new());
        let outcome = perform_many(
            &paths,
            Completion::Moved,
            None,
            &AtomicBool::new(false),
            &mut |percent| reported.borrow_mut().push(percent),
            |path| {
                visited.borrow_mut().push(path.to_path_buf());
                (path != Path::new("two"))
                    .then_some(())
                    .ok_or_else(|| "two refused".to_owned())
            },
        );
        assert_eq!(*visited.borrow(), paths[..2]);
        assert!(outcome.failed);
        assert_eq!(outcome.message, "Moved 1 of 3 items.\ntwo refused");
        // How much is behind each item, said before that item is touched, so
        // the meter never claims work that has not happened.
        assert_eq!(*reported.borrow(), [0, 33]);
    }

    #[test]
    fn renaming_a_folder_too_large_to_record_whole_keeps_undo_and_reports_plainly() {
        let f = crate::trash::tests::Fixture::new("rename-large-folder");
        let folder = f.root.join("project");
        let mut deepest = folder.clone();
        for _ in 0..66 {
            deepest.push("d");
        }
        std::fs::create_dir_all(&deepest).unwrap();
        let mut history = crate::recovery::History::default();
        let result = super::perform_with_history(
            Request::Rename {
                path: folder.clone(),
                name: "renamed".into(),
            },
            &mut history,
            &mut |_| {},
        );
        assert!(!result.failed, "{}", result.message);
        assert!(!result.brief, "{}", result.message);
        assert_eq!(result.message, "Renamed to renamed. Undo: Ctrl+Z.");
        let undone = super::perform_with_history(Request::Undo, &mut history, &mut |_| {});
        assert!(!undone.failed, "{}", undone.message);
        assert!(folder.is_dir());
        assert!(!f.root.join("renamed").exists());
    }

    #[test]
    fn a_plural_operation_that_lands_elsewhere_says_where_it_landed() {
        let paths = [PathBuf::from("one"), PathBuf::from("two")];
        let outcome = perform_many(
            &paths,
            Completion::Moved,
            Some(Path::new("/home/somebody/Documents")),
            &AtomicBool::new(false),
            &mut |_| {},
            |_| Ok::<(), String>(()),
        );
        assert!(!outcome.failed);
        assert_eq!(outcome.message, "Moved 2 items into Documents.");
    }

    #[test]
    fn a_failure_is_carried_back_as_a_failure() {
        let events = run_worker_requests([Request::Delete {
            path: PathBuf::from("/definitely/not/here"),
        }]);
        let events = terminal_events(&events);
        assert!(matches!(
            events[0],
            Event::Done(Outcome { failed: true, .. })
        ));
    }

    #[test]
    fn a_window_that_stopped_listening_stops_the_worker() {
        let (sender, receiver) = channel();
        for _ in 0..4 {
            sender
                .send(Request::Delete {
                    path: PathBuf::from("/definitely/not/here"),
                })
                .expect("send");
        }
        drop(sender);
        let seen = Arc::new(Mutex::new(0_usize));
        let counted = Arc::clone(&seen);
        run(&receiver, &move |_| {
            *counted.lock().expect("the counter") += 1;
            false
        });
        assert_eq!(
            *seen.lock().expect("the counter"),
            1,
            "the first event that could not be delivered is the last one attempted"
        );
    }

    #[test]
    fn a_program_is_started_in_the_folder_it_sits_in() {
        let directory = Directory::new("worker-started");
        let witness = directory.join("was-here");
        let path = program(
            &directory.path,
            "leave-a-mark",
            &format!("printf '%s' \"$PWD\" > {}", witness.display()), // atomic-write: exempt read only once the program has ended
        );

        let mut started = vec![start(&path).expect("it started")];
        // Wait for process exit rather than witness-file creation, since the shell creates the
        // redirected file before `printf` writes to it.
        assert!(ended(&started[0]), "the program ran to its end");
        collect(&mut started);
        assert!(
            started.is_empty(),
            "and is taken off the list once it has ended"
        );
        // Where the shell says it is, against the same path resolved the same
        // way the system resolved it to get there.
        let resolved = std::fs::canonicalize(&directory.path).expect("the scratch directory");
        assert_eq!(
            std::fs::read_to_string(&witness).expect("the program ran"),
            resolved.to_string_lossy(),
            "and ran where the window was looking"
        );
    }

    #[test]
    fn a_program_that_is_still_running_is_kept() {
        let directory = Directory::new("worker-still-running");
        let path = program(&directory.path, "waits", "exec sleep infinity");
        let mut started = vec![start(&path).expect("it started")];
        collect(&mut started);
        let kept = started.len();
        for entry in &mut started {
            let _ = entry.kill();
            let _ = entry.wait();
        }
        collect(&mut started);
        assert_eq!(kept, 1, "a program that has not ended is not lost");
    }

    #[test]
    fn a_program_inherits_the_helpers_session_bus_unchanged() {
        const ENTERED: &str = "SEEDDESK_TEST_INHERITED_LAUNCH_BUS";
        const ADDRESS: &str = "unix:path=/inherited-holder-bus";
        if let Some(root) = std::env::var_os(ENTERED) {
            let root = PathBuf::from(root);
            let mut said = Vec::new();
            assert_eq!(hold(&root.join("reports-its-bus"), None, &mut said), 0);
            assert_eq!(said, format!("{LAUNCH_STARTED}\n").as_bytes());
            assert_eq!(
                std::fs::read_to_string(root.join("address")).unwrap(),
                ADDRESS
            );
            // A launch only writes the program's witness; it leaves no daemon
            // socket or private bus directory behind.
            assert_eq!(std::fs::read_dir(&root).unwrap().count(), 2);
            return;
        }
        let root = crate::test_support::Directory::new("inherited-launch-bus");
        program(
            &root.path,
            "reports-its-bus",
            "printf '%s' \"$DBUS_SESSION_BUS_ADDRESS\" > address.new && mv -- address.new address",
        );
        let name = std::thread::current().name().unwrap().to_owned();
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args(["--exact", &name, "--test-threads=1"])
            .env(ENTERED, &root.path)
            .env("DBUS_SESSION_BUS_ADDRESS", ADDRESS);
        let mut child = command.spawn().unwrap();
        let owned = crate::child::ReapChild(&mut child);
        assert!(owned.0.wait().unwrap().success());
    }

    #[test]
    fn a_launch_acknowledges_then_waits_for_its_program() {
        let root = crate::test_support::Directory::new("held-launch");
        let stop = Gate::new(&root.path, "stop");
        let path = program(&root.path, "waits-to-be-released", &stop.waited_for());
        let (acknowledged, answer) = channel();
        struct Acknowledge {
            ready: std::sync::mpsc::Sender<()>,
            bytes: Vec<u8>,
        }
        impl Write for Acknowledge {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.bytes.extend_from_slice(bytes);
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                assert_eq!(self.bytes, format!("{LAUNCH_STARTED}\n").as_bytes());
                self.ready.send(()).unwrap();
                Ok(())
            }
        }
        let waiting = std::thread::spawn(move || {
            hold(
                &path,
                None,
                &mut Acknowledge {
                    ready: acknowledged,
                    bytes: Vec::new(),
                },
            )
        });
        // Release on every exit path before joining the owning helper.
        struct Finish<'a>(&'a Gate, Option<std::thread::JoinHandle<i32>>);
        impl Drop for Finish<'_> {
            fn drop(&mut self) {
                self.0.release();
                if let Some(waiting) = self.1.take() {
                    waiting.join().unwrap();
                }
            }
        }
        let mut finish = Finish(&stop, Some(waiting));
        answer.recv().unwrap();
        assert!(!finish.1.as_ref().unwrap().is_finished());
        stop.release();
        assert_eq!(finish.1.take().unwrap().join().unwrap(), 0);
    }

    #[test]
    fn a_launch_that_could_not_start_it_says_so_in_words() {
        let directory = Directory::new("worker-refusing-launch");
        let text = directory.join("not-a-program");
        directory.write("not-a-program", "this is not a program\n");
        std::fs::set_permissions(&text, std::fs::Permissions::from_mode(0o755)).expect("the mode");

        // Call `start(&text)` first to wait out any sibling-fork ETXTBSY, since an ENOEXEC file
        // cannot be `settle`d by running it once; once ENOEXEC returns, the launch test isolates
        // refusal formatting.
        assert_eq!(
            start(&text).err().as_deref(),
            Some("it is not in a form this machine can run")
        );

        let mut said = Vec::new();
        let code = hold(&text, None, &mut said);
        assert_eq!(code, 1);
        assert_eq!(
            String::from_utf8(said)
                .expect("what the launch said")
                .trim(),
            format!("{LAUNCH_REFUSED}it is not in a form this machine can run")
        );
    }

    /// Verifies that the test helper `start` outwaits writers exceeding the production
    /// `BUSY_PATIENCE` budget before returning a non-ETXTBSY refusal.
    #[test]
    fn a_test_start_waits_out_a_writer_that_outlives_the_windows_budget() {
        let directory = Directory::new("worker-settled-refusal");
        let text = directory.join("not-a-program");
        directory.write("not-a-program", "this is not a program\n");
        std::fs::set_permissions(&text, std::fs::Permissions::from_mode(0o755)).expect("the mode");
        let mut writer = Some(std::fs::OpenOptions::new().write(true).open(&text).unwrap());
        let mut observed_busy = 0;
        let refusal = start_on_with_busy(&text, || {
            // Keep the writer until the production attempt has actually
            // exhausted its retry budget, regardless of either thread's speed.
            observed_busy += 1;
            drop(writer.take());
        });
        assert_eq!(
            refusal.err().as_deref(),
            Some("it is not in a form this machine can run")
        );
        assert!(
            observed_busy >= 1,
            "the fixture must cross the production busy refusal"
        );
    }

    /// Closing the window drops its launch handle list, so handles must not own the child's session
    /// bus or closing File Explorer kills running launched apps' bus daemons and status icons.
    #[test]
    fn letting_go_of_a_launch_ends_nothing_it_holds() {
        let directory = Directory::new("worker-let-go");
        let stop = Gate::new(&directory.path, "stop");
        let stand_in = program(
            &directory.path,
            "a-launch",
            &format!("echo {LAUNCH_STARTED}\n{}", stop.waited_for()),
        );
        let launch = start_launch(&stand_in)
            .unwrap_or_else(|refusal| panic!("the launch said it started; got {refusal:?}"));
        let standing = launch.id();
        // Pinned while it is still a child nobody reaped, so the PID can name
        // nothing else when it is asked about below.
        let process = Process::of_child(&launch).expect("the launch pinned");

        drop(launch);
        assert!(
            still_standing(standing),
            "a window that closed took the launch with it"
        );

        stop.release();
        assert!(
            process.wait(&hang_guard()).expect("the launch waited for"),
            "and it ends on its own when its program does"
        );
        assert!(
            !still_standing(standing),
            "and it ends on its own when its program does"
        );
        let pid = rustix::process::Pid::from_raw(standing as i32).unwrap();
        rustix::process::waitpid(Some(pid), rustix::process::WaitOptions::empty()).unwrap();
    }

    #[test]
    fn a_launch_that_says_nothing_is_not_a_program_that_started() {
        let directory = Directory::new("worker-silent-launch");
        let stand_in = program(&directory.path, "a-silent-launch", "exit 3");
        let outcome = start_launch(&stand_in);
        assert!(
            matches!(
                &outcome,
                Err(Refused::InWords(reason)) if reason == SILENT_LAUNCH
            ),
            "a launch that never said whether it started is not one that did; got {:?}",
            outcome.as_ref().err()
        );
    }

    /// Checks `/proc/{pid}/stat` state rather than dir existence because unreaped children remain
    /// as zombies; parses after the last `)` because process names can contain spaces.
    fn still_standing(pid: u32) -> bool {
        std::fs::read_to_string(format!("/proc/{pid}/stat"))
            .ok()
            .and_then(|stat| {
                let after_name = stat.rsplit_once(')')?.1;
                after_name.split_whitespace().next().map(ToOwned::to_owned)
            })
            .is_some_and(|state| state != "Z")
    }

    /// Waits until a program this test started has ended, without reaping it:
    /// whether it did before [`hang_guard`] ran out.
    fn ended(program: &Child) -> bool {
        Process::of_child(program)
            .and_then(|process| process.wait(&hang_guard()))
            .expect("the program waited for")
    }

    #[test]
    fn a_session_with_no_bus_directory_still_starts_the_program() {
        let directory = Directory::new("worker-no-bus");
        let path = program(&directory.path, "ends-at-once", "exit 0");
        let mut started = vec![start(&path).expect("it started")];
        assert!(ended(&started[0]), "and ran to its end");
        collect(&mut started);
        assert!(started.is_empty(), "and ran to its end");
    }

    #[test]
    fn a_program_something_is_still_writing_is_waited_for_rather_than_refused() {
        let directory = Directory::new("worker-still-being-written");
        let path = program(&directory.path, "arrives-late", "exit 0");
        let writer = std::fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .expect("hold it open to write to");
        assert_eq!(
            start_program_once(&path, None)
                .err()
                .and_then(|error| error.raw_os_error()),
            Some(ETXTBSY),
            "a file held open for writing is refused, which is what is waited out"
        );

        drop(writer);
        // Real kernel ownership is checked above. The deterministic retry
        // policy test below covers release during the production retry window;
        // this fixture allows transient descriptors inherited by sibling forks.
        let mut started = vec![start(&path).expect("it started once the writer let go")];

        assert!(ended(&started[0]), "and ran to its end");
        collect(&mut started);
        assert!(started.is_empty(), "and ran to its end");
    }

    #[test]
    fn executable_retry_follows_the_clock_and_only_repeats_busy_refusals() {
        use std::cell::Cell;
        let burst = BUSY_PATIENCE / 5;
        for ready_after in [Some(0), Some(3), None] {
            let start = Instant::now();
            let clock = Cell::new(start);
            let mut attempts = 0;
            let mut waits = 0;
            let result = super::start_with_retry(
                || {
                    attempts += 1;
                    if ready_after.is_some_and(|busy| attempts > busy) {
                        Ok(attempts)
                    } else {
                        Err(std::io::Error::from_raw_os_error(ETXTBSY))
                    }
                },
                || clock.get(),
                |deadline| {
                    waits += 1;
                    clock.set((clock.get() + burst).min(deadline));
                    true
                },
            );
            if let Some(busy) = ready_after {
                assert_eq!(result, Ok(busy + 1));
                assert_eq!(waits, busy, "every refusal but the last waited");
            } else {
                assert_eq!(result.err().as_deref(), Some(STILL_BEING_WRITTEN));
                assert_eq!(clock.get() - start, BUSY_PATIENCE);
                assert!(attempts > 1);
            }
        }
        let mut attempts = 0;
        let result = super::start_with_retry(
            || {
                attempts += 1;
                Err::<(), _>(std::io::Error::from_raw_os_error(ETXTBSY))
            },
            Instant::now,
            |_| false,
        );
        assert_eq!(
            (result.err().as_deref(), attempts),
            (Some(STILL_BEING_WRITTEN), 1),
            "a writer nothing can wait for is refused at once"
        );
        let result = super::start_with_retry(
            || Err::<(), _>(std::io::Error::from_raw_os_error(super::ENOEXEC)),
            Instant::now,
            |_| panic!("a permanent refusal must not retry"),
        );
        assert_eq!(
            result.err().as_deref(),
            Some("it is not in a form this machine can run")
        );
    }

    #[test]
    fn the_wait_for_a_writer_ends_when_it_lets_go() {
        let directory = Directory::new("worker-letting-go");
        let path = program(&directory.path, "let-go-of", "exit 0");
        // Run once, so no writer from writing it is left anywhere: what holds
        // it from here on is this test's own writer alone.
        settle(&path);
        let writer = std::fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .expect("hold it open to write to");
        let mut writes = None;
        let now = Instant::now();
        assert!(
            super::writer_let_go(&path, &mut writes, now),
            "the first refusal starts watching and asks again at once"
        );
        assert!(
            !super::writer_let_go(&path, &mut writes, now),
            "a writer that holds on ends no wait"
        );
        drop(writer);
        assert!(
            super::writer_let_go(&path, &mut writes, Instant::now() + PATIENCE),
            "the writer letting go ends the wait"
        );
        let mut unwatchable = None;
        let gone = directory.join("never-was");
        assert!(super::writer_let_go(&gone, &mut unwatchable, now));
        assert!(
            !super::writer_let_go(&gone, &mut unwatchable, Instant::now() + PATIENCE),
            "a file that cannot be watched leaves nothing to wait for"
        );
    }

    #[test]
    fn a_program_nobody_stops_writing_is_refused_in_words() {
        let directory = Directory::new("worker-written-forever");
        let path = program(&directory.path, "never-arrives", "exit 0");
        let writer = std::fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .expect("hold it open to write to");
        let started = Instant::now();
        assert_eq!(
            start_program_directly(&path, None).err().as_deref(),
            Some("something is still writing it, so it cannot be run yet")
        );
        assert!(
            started.elapsed() >= BUSY_PATIENCE,
            "and was waited for first"
        );
        drop(writer);
    }

    #[test]
    fn a_file_the_system_will_not_start_is_refused_in_words() {
        let directory = Directory::new("worker-will-not-start");

        let text = directory.join("not-a-program");
        directory.write("not-a-program", "just some words\n");
        std::fs::set_permissions(&text, std::fs::Permissions::from_mode(0o755)).expect("the mode");
        assert_eq!(
            start(&text).err().as_deref(),
            Some("it is not in a form this machine can run")
        );

        let unreadable = directory.join("no-permission");
        directory.write("no-permission", "#!/bin/sh\nexit 0\n");
        std::fs::set_permissions(&unreadable, std::fs::Permissions::from_mode(0o644))
            .expect("the mode");
        assert_eq!(
            start(&unreadable).err().as_deref(),
            Some("the system would not let it be run")
        );

        assert_eq!(
            start(&directory.join("never-was")).err().as_deref(),
            Some("it is no longer there, or the program it names to run it with is not")
        );
    }

    #[test]
    fn running_a_program_is_reported_by_name_however_it_went() {
        let directory = Directory::new("worker-reported");
        let path = program(&directory.path, "ends-at-once", "exit 0");
        // The launch execs the program with no waiting of its own, so the wait
        // for a writer to let go of the new file happens here, before the
        // worker is asked to start it.
        settle(&path);
        // Test binaries don't implement `--seeddesk-launch`, so `StandingLaunch` stands in for
        // `hold` and must match its output protocol.
        let _standing = StandingLaunch::at(program(
            &directory.path,
            "a-launch",
            &format!(
                "[ -f \"$1\" ] && [ -x \"$1\" ] || {{ \
                    echo '{LAUNCH_REFUSED}it is no longer there, or the program it names to run it with is not'; exit 1; }}\n\
                 echo {LAUNCH_STARTED}\n\
                 exec \"$1\" >/dev/null 2>&1",
            ),
        ));

        let events = run_worker_requests([
            Request::Run {
                path,
                activation_token: None,
            },
            Request::Run {
                path: directory.join("never-was"),
                activation_token: None,
            },
        ]);

        let events = terminal_events(&events);
        assert_eq!(events.len(), 2);
        assert!(
            matches!(
                events[0],
                Event::Done(Outcome { message, failed: false, .. })
                    if message == "Started ends-at-once."
            ),
            "{:?}",
            events[0]
        );
        assert!(
            matches!(
                events[1],
                Event::Done(Outcome { message, failed: true, .. })
                    if message.starts_with("never-was did not start: ")
            ),
            "{:?}",
            events[1]
        );
    }

    /// Each test has a process of its own, so lowering this one's limit is
    /// its own affair.
    #[test]
    fn a_program_started_after_undo_raised_the_descriptor_limit_gets_the_original_one() {
        use rustix::process::{getrlimit, setrlimit, Resource, Rlimit};
        let limit = getrlimit(Resource::Nofile);
        assert!(limit.maximum.is_none_or(|hard| hard > 512), "{limit:?}");
        let ordinary = 300;
        setrlimit(
            Resource::Nofile,
            Rlimit {
                current: Some(ordinary),
                maximum: limit.maximum,
            },
        )
        .unwrap();
        let directory = Directory::new("worker-descriptor-limit");
        // A bulk rename of 100 items needs more than the 300 - 256
        // descriptors Undo may hold at that limit, so Undo raises it.
        let renames = (0..100)
            .map(|n| {
                let name = format!("photo {n}");
                directory.write(&name, b"photo");
                (directory.join(&name), format!("holiday {n}"))
            })
            .collect();
        let mut history = crate::recovery::History::default();
        let renamed =
            super::perform_with_history(Request::RenameMany { renames }, &mut history, &mut |_| {});
        assert!(!renamed.failed, "{}", renamed.message);
        assert!(
            !renamed.message.contains("too large"),
            "{}",
            renamed.message
        );
        let raised = getrlimit(Resource::Nofile).current.unwrap();
        assert!(raised > ordinary, "Undo raised the limit: {raised}");

        // The launch is what the window starts; it writes down the limit it
        // was started with before it says it started.
        let report = directory.join("limit");
        let path = program(&directory.path, "ends-at-once", "exit 0");
        settle(&path);
        let _standing = StandingLaunch::at(program(
            &directory.path,
            "a-launch",
            &format!(
                "ulimit -Sn > '{}'\necho {LAUNCH_STARTED}\nexec \"$1\" >/dev/null 2>&1",
                report.display()
            ),
        ));
        let events = run_worker_requests([Request::Run {
            path,
            activation_token: None,
        }]);
        assert!(
            events.iter().any(|event| matches!(
                event,
                Event::Done(Outcome { message, failed: false, .. })
                    if message == "Started ends-at-once."
            )),
            "{events:?}"
        );
        assert_eq!(
            std::fs::read_to_string(&report).unwrap().trim(),
            ordinary.to_string()
        );
        assert_eq!(getrlimit(Resource::Nofile).current.unwrap(), raised);
        drop(history);
    }

    /// Each test has a process of its own, so lowering this one's limit is
    /// its own affair.
    #[test]
    fn a_program_started_directly_after_a_raise_gets_the_original_limit_and_text_is_still_refused()
    {
        use rustix::process::{getrlimit, setrlimit, Resource, Rlimit};
        let limit = getrlimit(Resource::Nofile);
        assert!(limit.maximum.is_none_or(|hard| hard > 512), "{limit:?}");
        let ordinary = 300;
        setrlimit(
            Resource::Nofile,
            Rlimit {
                current: Some(ordinary),
                maximum: limit.maximum,
            },
        )
        .unwrap();
        let raised = seeddesk_tool_sandbox::descriptor_limit::raise(1024).unwrap();
        assert!(raised > ordinary);
        let directory = Directory::new("worker-direct-limit");
        let report = directory.join("limit");
        let script = program(
            &directory.path,
            "reports-its-limit",
            &format!("ulimit -Sn > '{}'", report.display()),
        );
        let _ = start(&script).expect("it started").wait();
        assert_eq!(
            std::fs::read_to_string(&report).unwrap().trim(),
            ordinary.to_string()
        );
        let text = directory.join("not-a-program");
        directory.write("not-a-program", "this is not a program\n");
        std::fs::set_permissions(&text, std::fs::Permissions::from_mode(0o755)).expect("the mode");
        assert_eq!(
            start(&text).err().as_deref(),
            Some("it is not in a form this machine can run"),
            "a file the kernel does not run is never handed to a shell"
        );
    }

    /// One test's stand-in launch, in place for exactly as long as the test.
    struct StandingLaunch;

    impl StandingLaunch {
        fn at(path: PathBuf) -> Self {
            LAUNCH_STAND_IN.with(|stand_in| *stand_in.borrow_mut() = Some(path));
            Self
        }
    }

    impl Drop for StandingLaunch {
        fn drop(&mut self) {
            LAUNCH_STAND_IN.with(|stand_in| *stand_in.borrow_mut() = None);
        }
    }

    #[test]
    fn an_outcome_says_whether_it_worked() {
        assert!(!done_owned("fine".to_owned()).failed);
        assert!(failed("not fine".to_owned()).failed);
        assert_eq!(done_owned("fine".to_owned()).open, None);
    }
}

#[cfg(test)]
mod recovery_tests {
    use super::*;
    use crate::recovery::History;
    use crate::trash::tests::Fixture;
    #[test]
    fn a_partial_move_batch_keeps_undo_for_every_completed_item() {
        let f = Fixture::new("worker-partial-move");
        let a = f.root.join("a");
        let absent = f.root.join("absent");
        let c = f.root.join("c");
        let into = f.root.join("into");
        std::fs::create_dir(&into).unwrap();
        seeddesk_atomic_file::write(&a, b"a").unwrap();
        seeddesk_atomic_file::write(&c, b"c").unwrap();
        let mut h = History::default();
        let mut reported = Vec::new();
        let result = perform_with_history(
            Request::MoveMany {
                from: vec![a.clone(), absent, c.clone()],
                into: into.clone(),
            },
            &mut h,
            &mut |percent| reported.push(percent),
        );
        assert!(result.failed);
        assert!(result.message.contains("1 of 3"));
        assert!(h.available());
        assert!(c.exists());
        assert!(into.join("a").exists());
        // The batch says how far along it is as it goes, and stops saying so
        // where it stopped rather than claiming the whole of it.
        assert_eq!(reported, vec![0, 33], "{reported:?}");
        let undone = perform_with_history(Request::Undo, &mut h, &mut |_| {});
        assert!(!undone.failed, "{}", undone.message);
        assert_eq!(std::fs::read(a).unwrap(), b"a");
    }
    #[test]
    fn a_purge_batch_keeps_item_order_and_stops_before_the_untouched_tail() {
        let f = Fixture::new("worker-partial-purge");
        let mut items = Vec::new();
        for name in ["a", "b", "c"] {
            let path = f.root.join(name);
            seeddesk_atomic_file::write(&path, name).unwrap();
            items.push(f.put(&path).unwrap());
        }
        let paths: Vec<_> = items.iter().map(|item| item.entry.path.clone()).collect();
        seeddesk_atomic_file::write(f.root.join("Trash/info/b.trashinfo"), b"changed metadata")
            .unwrap();
        let mut progress = Vec::new();
        let result = perform_with_history(
            Request::PurgeTrash { items },
            &mut History::default(),
            &mut |p| progress.push(p),
        );
        assert!(result.failed);
        assert!(result.message.contains("1 of 3"));
        assert_eq!(progress, [0, 33]);
        assert!(!paths[0].exists());
        assert_eq!(std::fs::read(&paths[1]).unwrap(), b"b");
        assert_eq!(std::fs::read(&paths[2]).unwrap(), b"c");
    }

    /// Run `request`, stopped as soon as `stop` says so about the entries deleted so far.
    fn stopped_after(request: Request, history: &mut History, stop: u64) -> (Outcome, Vec<u64>) {
        let cancelled = std::sync::atomic::AtomicBool::new(stop == 0);
        let mut seen = Vec::new();
        let outcome = perform_controlled(
            request,
            history,
            Control {
                ask: None,
                cancelled: &cancelled,
                progress: &mut |_| {},
                deleted: &mut |entries| {
                    seen.push(entries);
                    if entries == stop {
                        cancelled.store(true, Ordering::Relaxed);
                    }
                },
            },
        );
        (outcome, seen)
    }

    #[test]
    fn a_stopped_deletion_ends_inside_a_folder_and_says_what_is_gone() {
        let directory = crate::test_support::Directory::new("stopped-deletion");
        directory.write("first.txt", "gone");
        std::fs::create_dir(directory.join("folder")).unwrap();
        for index in 0..20 {
            directory.write(format!("folder/{index}"), "x");
        }
        let paths = ["first.txt", "folder", "last.txt"].map(|name| directory.join(name));
        directory.write("last.txt", "kept");
        let request = || Request::PermanentDelete {
            prepared: crate::deletion::prepare_for_test(paths.to_vec()),
        };
        let mut history = History::default();
        let (outcome, seen) = stopped_after(request(), &mut history, 5);
        assert!(outcome.failed);
        assert_eq!(seen, [1, 2, 3, 4, 5], "counted over every item");
        assert!(
            outcome
                .message
                .contains("Permanently deleted 1 of 3 items.")
                && outcome.message.contains("Deletion stopped."),
            "{}",
            outcome.message
        );
        assert_eq!(std::fs::read_dir(&paths[1]).unwrap().count(), 16);
        assert!(!paths[0].exists() && paths[2].exists());

        let (outcome, seen) = stopped_after(
            Request::PermanentDelete {
                prepared: crate::deletion::prepare_for_test(paths[1..].to_vec()),
            },
            &mut history,
            0,
        );
        assert!(outcome.failed && seen.is_empty());
        assert!(paths[1].exists() && paths[2].exists());
    }

    #[test]
    fn stopped_trash_work_keeps_the_rest_listed_and_restorable() {
        let f = Fixture::new("worker-stopped");
        let put = |name: &str| {
            let path = f.root.join(name);
            std::fs::create_dir(&path).unwrap();
            for index in 0..4 {
                seeddesk_atomic_file::write(path.join(index.to_string()), b"x").unwrap();
            }
            f.put(&path).unwrap()
        };
        let items = vec![put("one"), put("two")];
        let mut history = History::default();
        // One folder of four files and itself, then two files of the next.
        let (outcome, seen) = stopped_after(Request::PurgeTrash { items }, &mut history, 7);
        assert!(outcome.failed && outcome.message.contains("1 of 2"));
        assert_eq!(seen.last(), Some(&7));
        let left = f.list();
        assert_eq!(left.len(), 1, "the half-deleted folder keeps its record");
        let original = left[0].original.clone().unwrap();

        let (outcome, _) = stopped_after(
            Request::Restore {
                items: left.clone(),
                into: None,
            },
            &mut history,
            0,
        );
        assert!(outcome.failed && outcome.message.starts_with("Stopped."));
        assert!(!original.exists());
        let (outcome, _) = stopped_after(
            Request::Restore {
                items: left,
                into: None,
            },
            &mut history,
            1,
        );
        assert!(!outcome.failed, "{}", outcome.message);
        assert_eq!(std::fs::read_dir(original).unwrap().count(), 2);
    }

    #[test]
    fn a_restore_batch_stops_at_a_conflict_and_reports_completed_prefix() {
        let f = Fixture::new("worker-partial-restore");
        let mut items = Vec::new();
        for name in ["a", "b", "c"] {
            let p = f.root.join(name);
            seeddesk_atomic_file::write(&p, name).unwrap();
            items.push(f.put(&p).unwrap());
        }
        seeddesk_atomic_file::write(f.root.join("b"), b"collision").unwrap();
        let result = perform_with_history(
            Request::Restore { items, into: None },
            &mut History::default(),
            &mut |_| {},
        );
        assert!(result.failed);
        assert!(result.message.contains("1 of 3"));
        assert_eq!(std::fs::read(f.root.join("a")).unwrap(), b"a");
        assert_eq!(std::fs::read(f.root.join("b")).unwrap(), b"collision");
        assert!(!f.root.join("c").exists());
        assert_eq!(f.list().len(), 2);
    }
    #[test]
    fn a_rename_is_done_by_the_worker_and_can_be_undone() {
        let f = Fixture::new("worker-rename");
        let path = f.root.join("a");
        seeddesk_atomic_file::write(&path, b"kept").unwrap();
        let mut h = History::default();
        assert!(
            !perform_with_history(
                Request::Rename {
                    path: path.clone(),
                    name: "b".into()
                },
                &mut h,
                &mut |_| {}
            )
            .failed
        );
        assert!(!path.exists());
        assert!(h.available());
        assert!(!perform_with_history(Request::Undo, &mut h, &mut |_| {}).failed);
        assert_eq!(std::fs::read(path).unwrap(), b"kept");
    }

    fn bulk_rename(f: &Fixture, count: usize) -> (Vec<PathBuf>, Request) {
        let originals: Vec<PathBuf> = (0..count)
            .map(|n| f.root.join(format!("photo {n:03}.jpg")))
            .collect();
        for path in &originals {
            seeddesk_atomic_file::write(path, path.file_name().unwrap().as_encoded_bytes())
                .unwrap();
        }
        let renames = originals
            .iter()
            .enumerate()
            .map(|(n, path)| (path.clone(), format!("holiday {n:03}.jpg")))
            .collect();
        (originals, Request::RenameMany { renames })
    }

    #[test]
    fn one_undo_puts_back_a_whole_bulk_rename_of_more_than_256_items() {
        let f = Fixture::new("worker-bulk-rename-undo");
        let (originals, rename) = bulk_rename(&f, 300);
        let mut h = History::default();
        let renamed = perform_with_history(rename, &mut h, &mut |_| {});
        assert!(!renamed.failed, "{}", renamed.message);
        assert!(
            !renamed.message.contains("too large"),
            "{}",
            renamed.message
        );
        let undone = perform_with_history(Request::Undo, &mut h, &mut |_| {});
        assert!(!undone.failed, "{}", undone.message);
        assert_eq!(undone.message, "Undid changes to 300 items.");
        for path in &originals {
            assert_eq!(
                std::fs::read(path).unwrap(),
                path.file_name().unwrap().as_encoded_bytes()
            );
        }
        assert!(!h.available());
    }

    #[test]
    fn a_batch_larger_than_undo_can_hold_says_so_once_and_keeps_its_latest_items() {
        let f = Fixture::new("worker-bulk-rename-partial");
        let (originals, rename) = bulk_rename(&f, 20);
        // Room for ten records and their one folder, with a record's two
        // descriptors free while the next item is opened.
        let mut h = History::with_descriptor_room(12);
        let renamed = perform_with_history(rename, &mut h, &mut |_| {});
        assert!(!renamed.failed, "{}", renamed.message);
        let note = "This batch was too large to undo completely. Undo can rename back only its last 10 items.";
        assert_eq!(
            renamed.message.matches(note).count(),
            1,
            "{}",
            renamed.message
        );
        assert!(!renamed.message.contains("Trash"), "{}", renamed.message);
        let undone = perform_with_history(Request::Undo, &mut h, &mut |_| {});
        assert_eq!(undone.message, "Undid changes to 10 items.");
        for (n, path) in originals.iter().enumerate() {
            assert_eq!(path.exists(), n >= 10, "{}", path.display());
        }
        assert!(!h.available());
    }

    #[test]
    fn undo_puts_back_a_renamed_folder_after_a_file_was_saved_into_it() {
        let f = Fixture::new("worker-folder-rename-undo");
        let folder = f.root.join("Reports");
        std::fs::create_dir(&folder).unwrap();
        seeddesk_atomic_file::write(folder.join("draft.txt"), b"draft").unwrap();
        let mut h = History::default();
        let renamed = perform_with_history(
            Request::Rename {
                path: folder.clone(),
                name: "Reports 2026".into(),
            },
            &mut h,
            &mut |_| {},
        );
        assert!(!renamed.failed, "{}", renamed.message);
        let renamed = f.root.join("Reports 2026");
        seeddesk_atomic_file::write(renamed.join("draft.txt"), b"saved later").unwrap();
        seeddesk_atomic_file::write(renamed.join("new.txt"), b"new").unwrap();
        let undone = perform_with_history(Request::Undo, &mut h, &mut |_| {});
        assert!(!undone.failed, "{}", undone.message);
        assert_eq!(
            std::fs::read(folder.join("draft.txt")).unwrap(),
            b"saved later"
        );
        assert_eq!(std::fs::read(folder.join("new.txt")).unwrap(), b"new");
        assert!(!renamed.exists());
    }

    #[test]
    fn undo_refusals_follow_the_language() {
        let german = crate::test_helpers::german_preferences();
        let f = Fixture::new("worker-undo-german");
        let a = f.root.join("a");
        let b = f.root.join("b");
        seeddesk_atomic_file::write(&a, b"original").unwrap();
        let mut h = History::default();
        perform_with_history(
            Request::Rename {
                path: a.clone(),
                name: "b".into(),
            },
            &mut h,
            &mut |_| {},
        );
        std::fs::remove_file(&b).unwrap();
        seeddesk_atomic_file::write(&b, b"replacement").unwrap();
        crate::regional::with_preferences(&german, || {
            let refused = perform_with_history(Request::Undo, &mut h, &mut |_| {});
            assert!(refused.failed);
            assert!(
                refused
                    .message
                    .starts_with("0 von 1 Eintrag rückgängig gemacht."),
                "{}",
                refused.message
            );
            assert!(
                refused
                    .message
                    .contains("wurde seit diesem Vorgang ersetzt"),
                "{}",
                refused.message
            );
            let empty = perform_with_history(Request::Undo, &mut History::default(), &mut |_| {});
            assert_eq!(
                empty.message,
                "In diesem Fenster gibt es nichts rückgängig zu machen."
            );
        });
        assert_eq!(std::fs::read(&b).unwrap(), b"replacement");
        assert!(!a.exists());
    }
}

#[cfg(test)]
mod lifecycle_tests;
