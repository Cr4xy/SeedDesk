//! Newest-request/reply slots coalesce superseded payloads so busy windows never queue per scan,
//! carrying at most one channel notification per slot. Slots own no threads, timers, or filesystem
//! work; the listing lane handles execution and cancellation.

use crate::files::Entry;
use crate::listing_model::{Configuration, Handle, PathFilter, Query, Window};
use std::{
    fmt,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

pub struct Slot<T>(Arc<Mutex<State<T>>>);
struct State<T> {
    value: Option<T>,
    notified: bool,
    revision: u64,
}

impl<T> Default for Slot<T> {
    fn default() -> Self {
        Self(Arc::new(Mutex::new(State {
            value: None,
            notified: false,
            revision: 0,
        })))
    }
}
impl<T> Clone for Slot<T> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}
impl<T> fmt::Debug for Slot<T> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_tuple("ListingSlot")
            .field(&Arc::as_ptr(&self.0))
            .finish()
    }
}
impl<T> PartialEq for Slot<T> {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}
impl<T> Eq for Slot<T> {}

impl<T> Slot<T> {
    /// True asks the caller to enqueue one notification. Replacement while
    /// that notification is outstanding needs no additional channel message.
    pub fn replace(&self, value: T) -> bool {
        let mut state = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let old = state.value.replace(value);
        state.revision = state
            .revision
            .checked_add(1)
            .expect("listing slot revision exhausted");
        let notify = !state.notified;
        state.notified = true;
        drop(state);
        drop(old);
        notify
    }

    pub fn take(&self) -> Option<T> {
        self.take_versioned().map(|(_, value)| value)
    }

    pub fn take_versioned(&self) -> Option<(u64, T)> {
        let mut state = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.notified = false;
        state.value.take().map(|value| (state.revision, value))
    }

    pub fn is_current(&self, revision: u64) -> bool {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .revision
            == revision
    }

    /// Keep an already queued notification harmless; it still owns its one
    /// notification bit until taken, and can carry the next replacement.
    pub fn clear(&self) {
        let mut state = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.revision = state
            .revision
            .checked_add(1)
            .expect("listing slot revision exhausted");
        let old = state.value.take();
        drop(state);
        drop(old);
    }
}

impl Commands {
    pub fn pending_identity(&self) -> Option<u64> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .value
            .as_ref()
            .map(|command| command.identity)
    }
    /// Publish under the same revision fence as cancellation/replacement.
    pub fn publish(&self, revision: u64, response: Response, replies: &Replies) -> bool {
        let state = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.revision == revision && replies.replace(response)
    }
}

pub type Commands = Slot<Command>;
pub type Replies = Slot<Response>;
pub type InputNotices = Slot<crate::listing_model::FactsSession>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Command {
    pub identity: u64,
    pub job: Job,
    pub replies: Replies,
}

/// An existing O(K) input vector, with cheap request clones and off-window
/// retirement if a queued request is cancelled or its final slot disappears.
#[derive(Clone)]
pub struct PathsInput(Arc<RetiredPaths>);
struct RetiredPaths {
    paths: Vec<PathBuf>,
    cleanup: seeddesk_app_ui::clipboard::SharedContentRetirement,
}
impl Drop for RetiredPaths {
    fn drop(&mut self) {
        let paths = std::mem::take(&mut self.paths);
        if !paths.is_empty() {
            self.cleanup.clone().retire(paths);
        }
    }
}
impl PathsInput {
    pub fn new(
        paths: Vec<PathBuf>,
        cleanup: seeddesk_app_ui::clipboard::SharedContentRetirement,
    ) -> Self {
        Self(Arc::new(RetiredPaths { paths, cleanup }))
    }
}
impl AsRef<[PathBuf]> for PathsInput {
    fn as_ref(&self) -> &[PathBuf] {
        &self.0.paths
    }
}
impl PartialEq for PathsInput {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}
impl Eq for PathsInput {}
impl fmt::Debug for PathsInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("RequestedPaths")
            .field(&self.0.paths.len())
            .finish()
    }
}

/// One cleanup reservation follows one terminal gather. Claiming on the
/// worker prevents a cancelled caller from releasing capacity during export.
#[derive(Clone)]
pub struct ExportTicket(Arc<Mutex<Option<seeddesk_app_ui::clipboard::SharedContentRetirement>>>);
impl ExportTicket {
    pub fn new(cleanup: seeddesk_app_ui::clipboard::ContentRetirement) -> Self {
        Self(Arc::new(Mutex::new(Some(cleanup.into_shared()))))
    }
    fn claim(&self) -> std::io::Result<seeddesk_app_ui::clipboard::SharedContentRetirement> {
        self.0
            .lock()
            .map_err(|_| std::io::Error::other("File-list cleanup is unavailable"))?
            .take()
            .ok_or_else(|| std::io::Error::other("This file-list request was already collected"))
    }
}
impl fmt::Debug for ExportTicket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("FileListTicket")
            .field(&Arc::as_ptr(&self.0))
            .finish()
    }
}
impl PartialEq for ExportTicket {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}
impl Eq for ExportTicket {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Job {
    /// Main-lane control: cancel typed work while keeping the displayed source alive.
    Cancel,
    Inputs {
        model: Handle,
        session: crate::listing_model::FactsSession,
        start: u64,
    },
    SelectPaths {
        model: Handle,
        paths: PathsInput,
        multiple: bool,
    },
    WithContext {
        context: crate::listing_model::WindowContext,
        job: Box<Job>,
    },
    Reread {
        directory: PathBuf,
        query: Query,
        configuration: Configuration,
        previous: Option<Handle>,
        renamed: Option<PathBuf>,
    },
    Read {
        directory: PathBuf,
        query: Query,
        configuration: Configuration,
        previous: Option<Handle>,
        renamed: Option<PathBuf>,
    },
    FromArrival {
        entries: Vec<Entry>,
        query: Query,
        configuration: Configuration,
        previous: Option<Handle>,
    },
    AppendArrival {
        model: Handle,
        entries: Vec<Entry>,
        start: u64,
    },
    MutateEntries {
        model: Handle,
        remove: Vec<PathBuf>,
        replace: Vec<(PathBuf, Entry)>,
        start: u64,
    },
    Query {
        model: Handle,
        query: Query,
        start: u64,
    },
    PageRange {
        model: Handle,
        start: u64,
        count: usize,
    },
    Desired {
        desired: crate::listing_intents::DesiredSelection,
        start: u64,
    },
    AfterDesired {
        desired: crate::listing_intents::DesiredSelection,
        job: Box<Job>,
    },
    Paths {
        model: Handle,
        filter: PathFilter,
        purpose: SelectionPurpose,
        ticket: ExportTicket,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectionPurpose {
    Clipboard { cut: bool },
    CopyPath,
    Trash,
    PermanentDelete,
    Archive,
    Chooser,
    Drag,
    Properties,
    Rename,
}

#[derive(Debug)]
pub struct Response {
    pub identity: u64,
    pub result: Result<Reply, String>,
}

#[derive(Debug)]
pub enum Reply {
    Window(Window),
    Revealed {
        window: Window,
        missing: Vec<PathBuf>,
        cleanup: seeddesk_app_ui::clipboard::SharedContentRetirement,
    },
    Paths {
        model: Handle,
        purpose: SelectionPurpose,
        paths: Vec<PathBuf>,
        cut_context: Option<crate::listing_model::CutContext>,
        clipboard_offer: Option<seeddesk_app_ui::file_clipboard::Clip>,
        cleanup: seeddesk_app_ui::clipboard::SharedContentRetirement,
    },
}

impl Drop for Response {
    fn drop(&mut self) {
        match std::mem::replace(&mut self.result, Err(String::new())) {
            Ok(Reply::Paths {
                paths,
                clipboard_offer,
                cleanup,
                ..
            }) => {
                cleanup.retire((paths, clipboard_offer));
            }
            Ok(Reply::Revealed {
                missing, cleanup, ..
            }) => {
                cleanup.retire(missing);
            }
            _ => {}
        }
    }
}

impl Response {
    /// Transfer an accepted result. Rejected/replaced/final queued path output
    /// is retired away from the window, without retaining its model there.
    pub fn into_result(mut self) -> Result<Reply, String> {
        std::mem::replace(&mut self.result, Err(String::new()))
    }
    pub fn model(&self) -> Option<&Handle> {
        match self.result.as_ref().ok()? {
            Reply::Window(window) | Reply::Revealed { window, .. } => Some(&window.model),
            Reply::Paths { model, .. } => Some(model),
        }
    }
}

impl Job {
    /// Routing only: the folder a job reads, which decides the storage it
    /// waits on. Every other job works on a model in memory and reads nothing.
    pub fn directory(&self) -> Option<&Path> {
        match self {
            Job::Cancel => unreachable!("cancellation has no storage operation"),
            Job::Read { directory, .. } | Job::Reread { directory, .. } => Some(directory),
            Job::WithContext { job, .. } | Job::AfterDesired { job, .. } => job.directory(),
            Job::Desired { .. }
            | Job::Inputs { .. }
            | Job::FromArrival { .. }
            | Job::AppendArrival { .. }
            | Job::MutateEntries { .. }
            | Job::Query { .. }
            | Job::PageRange { .. }
            | Job::SelectPaths { .. }
            | Job::Paths { .. } => None,
        }
    }
}

fn execute_job(
    job: &Job,
    replacement: Option<(&Handle, &Handle)>,
    cancel: &mut dyn FnMut() -> bool,
    source: &mut Option<crate::listing_model::ReadSource<'_>>,
) -> std::io::Result<Reply> {
    let resolve = |model: &Handle| -> std::io::Result<Handle> {
        match replacement {
            Some((origin, prepared)) if model == origin => Ok(prepared.clone()),
            Some(_) => Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "The selection belongs to an earlier folder view",
            )),
            None => Ok(model.clone()),
        }
    };
    let window = match job {
        Job::Cancel => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::Interrupted,
                "Folder work cancelled",
            ))
        }
        Job::Inputs {
            model,
            session,
            start,
        } => resolve(model)?
            .inputs_updated(session, cancel)?
            .window(*start, cancel)?,
        Job::SelectPaths {
            model,
            paths,
            multiple,
        } => {
            let (model, missing) =
                resolve(model)?.reveal_paths(paths.as_ref(), *multiple, cancel)?;
            let cursor = model.cursor_index().unwrap_or(0);
            return Ok(Reply::Revealed {
                window: model.window(cursor, cancel)?,
                missing,
                cleanup: paths.0.cleanup.clone(),
            });
        }
        Job::WithContext { context, job } => {
            let mut reply = execute_job(job, replacement, cancel, source)?;
            let window = match &mut reply {
                Reply::Window(window) | Reply::Revealed { window, .. } => Some(window),
                Reply::Paths { .. } => None,
            };
            if let Some(window) = window {
                window.cut_generation = context.cut_generation;
                if let Some(cut) = &context.cut {
                    window.cut = cut.flags(&window.rows);
                }
            }
            return Ok(reply);
        }
        Job::AfterDesired { desired, job } => {
            if replacement.is_some() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "Selection transactions cannot be nested",
                ));
            }
            let prepared = desired.origin().desired(desired, cancel)?;
            return execute_job(job, Some((desired.origin(), &prepared)), cancel, source);
        }
        Job::Desired { desired, start } => desired
            .origin()
            .desired(desired, cancel)?
            .window(*start, cancel)?,
        Job::Read {
            directory,
            query,
            configuration,
            previous,
            renamed,
        }
        | Job::Reread {
            directory,
            query,
            configuration,
            previous,
            renamed,
        } => {
            let previous = previous.as_ref().map(resolve).transpose()?;
            if replacement.is_some() && previous.is_none() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "The refreshed folder has no selection to preserve",
                ));
            }
            let model = if let Some(source) = source {
                Handle::read_from(
                    crate::listing_model::ReadSource {
                        reader: source.reader,
                        links: source.links,
                    },
                    directory,
                    query.clone(),
                    configuration.clone(),
                    previous.as_ref(),
                    !matches!(job, Job::Reread { .. }),
                    cancel,
                )?
            } else {
                Handle::read_with_facts(
                    directory,
                    query.clone(),
                    configuration.clone(),
                    previous.as_ref(),
                    !matches!(job, Job::Reread { .. }),
                    cancel,
                )?
            };
            if let Some(path) = renamed {
                // Resolve against the complete sorted view before publishing
                // any rows, even if the target moved far outside the old page.
                let (selected, _) =
                    model.reveal_paths(std::slice::from_ref(path), false, cancel)?;
                selected.window(selected.cursor_index().unwrap_or(0), cancel)?
            } else {
                model.window(0, cancel)?
            }
        }
        Job::FromArrival {
            entries,
            query,
            configuration,
            previous,
        } => {
            let previous = previous.as_ref().map(resolve).transpose()?;
            Handle::from_arrival(
                entries.clone(),
                query.clone(),
                configuration.clone(),
                previous.as_ref(),
                cancel,
            )?
            .window(0, cancel)?
        }
        Job::AppendArrival {
            model,
            entries,
            start,
        } => resolve(model)?
            .append_arrival(entries.clone(), cancel)?
            .window(*start, cancel)?,
        Job::MutateEntries {
            model,
            remove,
            replace,
            start,
        } => resolve(model)?
            .mutate_entries(remove, replace, cancel)?
            .window(*start, cancel)?,
        Job::Query {
            model,
            query,
            start,
        } => resolve(model)?
            .query(query.clone(), cancel)?
            .window(*start, cancel)?,
        Job::PageRange {
            model,
            start,
            count,
        } => resolve(model)?.window_range(*start, *count, cancel)?,
        Job::Paths {
            model,
            filter,
            purpose,
            ticket,
        } => {
            let cleanup = ticket.claim()?;
            let model = resolve(model)?;
            let (paths, cut_context) = model.selected_output(
                *filter,
                matches!(purpose, SelectionPurpose::Clipboard { cut: true }),
                cancel,
            )?;
            let clipboard_offer = if let SelectionPurpose::Clipboard { cut } = purpose {
                let mut offered = Vec::new();
                offered
                    .try_reserve_exact(paths.len())
                    .map_err(std::io::Error::other)?;
                for path in &paths {
                    if cancel() {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::Interrupted,
                            "Folder selection cancelled",
                        ));
                    }
                    offered.push(path.clone());
                }
                Some(seeddesk_app_ui::file_clipboard::Clip {
                    paths: offered,
                    cut: *cut,
                })
            } else {
                None
            };
            return Ok(Reply::Paths {
                model,
                purpose: *purpose,
                paths,
                cut_context,
                clipboard_offer,
                cleanup,
            });
        }
    };
    Ok(Reply::Window(window))
}

pub fn execute(command: &Command, cancelled: &dyn Fn() -> bool) -> Option<Response> {
    execute_from(command, cancelled, None)
}

pub fn execute_from(
    command: &Command,
    cancelled: &dyn Fn() -> bool,
    source: Option<crate::listing_model::ReadSource<'_>>,
) -> Option<Response> {
    let result = execute_job(&command.job, None, &mut || cancelled(), &mut { source });
    if cancelled() {
        None
    } else {
        Some(Response {
            identity: command.identity,
            result: result.map_err(|error| error.to_string()),
        })
    }
}

#[cfg(test)]
#[path = "listing_worker_tests.rs"]
mod tests;
