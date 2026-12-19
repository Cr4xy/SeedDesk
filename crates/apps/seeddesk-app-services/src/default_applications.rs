//! Default application data and serial, off-thread Settings operations: the GUI owns Backend, polls
//! via wake callback, and never reads associations or queries the desktop directly. Browser covers
//! HTTP and HTTPS together; changing it never changes HTML file associations.

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError};

use serde::{Deserialize, Serialize};

use crate::associations::{self, Resolution, Source};
use crate::open_with::{Program, ProgramKind};

pub const SERVICE: &str = "default_applications";
pub const VERSION: u32 = 1;
pub const MAX_TYPES: usize = 4096;

/// The setting to inspect or change, independent of any target being opened.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Selection {
    Browser,
    Mailer,
    FileManager,
    Type(String),
}

impl Selection {
    pub fn association_types(&self) -> Result<Vec<String>, String> {
        match self {
            Self::Browser => Ok(vec![
                associations::scheme_type("http"),
                associations::scheme_type("https"),
            ]),
            Self::Mailer => Ok(vec![associations::scheme_type("mailto")]),
            Self::FileManager => Ok(vec![associations::DIRECTORY_TYPE.to_owned()]),
            Self::Type(kind) if valid_type(kind) => Ok(vec![kind.to_ascii_lowercase()]),
            Self::Type(_) => Err("That setting names no file type or address scheme.".to_owned()),
        }
    }
}

fn valid_type(kind: &str) -> bool {
    associations::valid_mime_type(kind)
        && associations::type_scheme(&kind.to_ascii_lowercase()).is_none_or(|scheme| {
            scheme.starts_with(|first: char| first.is_ascii_alphabetic())
                && scheme
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'-' | b'.'))
        })
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DefaultStatus {
    Available,
    Missing,
    Unsupported,
}

/// One fresh type query. A missing default stays named in `resolution`, rather
/// than being presented as the first available fallback.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct TypeState {
    pub resolution: Resolution,
    /// The settings record the default by its app's short name, without the
    /// repository it comes from; `resolution` names the offered row it means.
    pub short_default: bool,
    pub default_status: Option<DefaultStatus>,
    pub candidates: Vec<Program>,
    pub omitted: usize,
}

/// A grouped choice: its candidates can receive every type in the group.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Choice {
    pub selection: Selection,
    pub types: Vec<TypeState>,
    pub candidates: Vec<Program>,
    pub can_reset: bool,
}

impl Choice {
    #[must_use]
    pub fn common_default(&self) -> Option<&str> {
        let first = self.types.first()?.resolution.effective.as_deref()?;
        self.types
            .iter()
            .all(|state| state.resolution.effective.as_deref() == Some(first))
            .then_some(first)
    }

    /// Whether choosing the default shown again still changes the settings,
    /// by recording the full name of an app they hold by its short name.
    #[must_use]
    pub fn default_records_short_name(&self) -> bool {
        self.types.iter().any(|state| state.short_default)
    }
}

/// The three common settings plus a separately inspected MIME/scheme choice.
/// `types` offers installed and already-recorded types for a type selector;
/// their handler lists are requested only when inspected, not all at once.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Snapshot {
    pub browser: Choice,
    pub mailer: Choice,
    pub file_manager: Choice,
    pub inspected: Option<Choice>,
    pub types: Vec<String>,
    pub omitted_types: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TypeList {
    pub types: Vec<String>,
    pub omitted: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TypePrograms {
    pub programs: Vec<Program>,
    pub omitted: usize,
    pub default_status: Option<DefaultStatus>,
}

pub trait Catalog {
    fn types(&mut self) -> Result<TypeList, String>;
    fn programs(&mut self, kind: &str, default: Option<&str>) -> Result<TypePrograms, String>;
}

/// Session preference locations, never a cached copy of their text.
#[derive(Clone, Debug)]
pub struct Preferences {
    pub sources: Vec<Source>,
    pub shared_path: PathBuf,
}

impl Preferences {
    /// Capture the session's locations on an IO worker.
    pub fn current() -> Result<Self, String> {
        Ok(Self {
            sources: associations::chain(),
            shared_path: associations::user_default_path()?,
        })
    }

    fn choose(
        &self,
        selection: &Selection,
        id: &str,
        catalog: &mut impl Catalog,
    ) -> Result<(), String> {
        if !valid_choice_id(id) {
            return Err("That program has no identity your settings can record.".to_owned());
        }
        let fresh = associations::Snapshot::of(&self.sources);
        let choice = load_choice(selection.clone(), &fresh, catalog)?;
        if !choice
            .candidates
            .iter()
            .any(|program| program.association_id().as_deref() == Some(id))
        {
            return Err("That application is no longer available for every selected type. Refresh the list and choose an available application.".to_owned());
        }
        associations::set_default_in(
            &self.sources,
            &self.shared_path,
            &selection.association_types()?,
            id,
        )
    }

    fn reset(&self, selection: &Selection) -> Result<(), String> {
        associations::reset_default_in(&self.sources, &selection.association_types()?)
    }
}

fn valid_choice_id(id: &str) -> bool {
    associations::valid_association_id(id)
        && id
            .strip_suffix(".desktop")
            .is_some_and(|base| !base.is_empty())
}

fn candidate(program: &Program, resolution: &Resolution) -> bool {
    if !associations::valid_association_id(&program.program) {
        return false;
    }
    let Some(id) = program.association_id().filter(|id| valid_choice_id(id)) else {
        return false;
    };
    program.takes_file
        && program.kind != ProgramKind::Desktop
        && (associations::type_scheme(&resolution.mime_type).is_none()
            || program.kind == ProgramKind::Entry)
        && (program.claims
            || resolution
                .added
                .iter()
                .any(|added| associations::same_program(added, &id))
            || resolution
                .effective
                .as_deref()
                .is_some_and(|effective| associations::same_program(effective, &id)))
}

fn load_choice(
    selection: Selection,
    preferences: &associations::Snapshot,
    catalog: &mut impl Catalog,
) -> Result<Choice, String> {
    let mut types = Vec::new();
    for kind in selection.association_types()? {
        let mut resolution = preferences.resolve(&kind);
        let reply = catalog.programs(&kind, resolution.effective.as_deref())?;
        let candidates = reply
            .programs
            .iter()
            .filter(|row| candidate(row, &resolution))
            .cloned()
            .collect();
        let full_id = |recorded: &str| {
            reply
                .programs
                .iter()
                .filter_map(Program::association_id)
                .find(|offered| associations::same_program(recorded, offered))
        };
        let mut short_default = false;
        if let Some(effective) = resolution.effective.as_deref().and_then(full_id) {
            short_default = resolution.effective.as_deref() != Some(effective.as_str());
            resolution.effective = Some(effective);
        }
        if let Some(user_choice) = resolution
            .user_choice
            .as_deref()
            .filter(|choice| !choice.is_empty())
            .and_then(full_id)
        {
            resolution.user_choice = Some(user_choice);
        }
        types.push(TypeState {
            resolution,
            short_default,
            default_status: reply.default_status,
            candidates,
            omitted: reply.omitted,
        });
    }
    let candidates = types
        .first()
        .map(|first| {
            first
                .candidates
                .iter()
                .filter(|row| {
                    let id = row.association_id();
                    types.iter().skip(1).all(|state| {
                        state
                            .candidates
                            .iter()
                            .any(|other| other.association_id() == id)
                    })
                })
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    let can_reset = types
        .iter()
        .any(|state| state.resolution.user_choice.is_some());
    Ok(Choice {
        selection,
        types,
        candidates,
        can_reset,
    })
}

/// Load fresh state on an IO worker. This operation never opens a resource.
pub fn snapshot(
    preferences: &Preferences,
    catalog: &mut impl Catalog,
    selection: Option<Selection>,
) -> Result<Snapshot, String> {
    let fresh = associations::Snapshot::of(&preferences.sources);
    let listed = catalog.types()?;
    let mut types = listed.types;
    types.extend(fresh.types());
    types.retain(|kind| valid_type(kind));
    types.sort_unstable();
    types.dedup();
    let omitted_types = listed.omitted + types.len().saturating_sub(MAX_TYPES);
    types.truncate(MAX_TYPES);
    Ok(Snapshot {
        browser: load_choice(Selection::Browser, &fresh, catalog)?,
        mailer: load_choice(Selection::Mailer, &fresh, catalog)?,
        file_manager: load_choice(Selection::FileManager, &fresh, catalog)?,
        inspected: selection
            .map(|selection| load_choice(selection, &fresh, catalog))
            .transpose()?,
        types,
        omitted_types,
    })
}

#[derive(Serialize)]
#[serde(tag = "operation", rename_all = "snake_case")]
enum Request<'a> {
    Types {
        service: &'static str,
        version: u32,
    },
    ListType {
        service: &'static str,
        version: u32,
        mime_type: &'a str,
        default: Option<&'a str>,
    },
}

#[derive(Deserialize)]
#[serde(tag = "result", rename_all = "snake_case", deny_unknown_fields)]
enum Reply {
    Types {
        version: u32,
        types: Vec<String>,
        omitted: usize,
    },
    Programs {
        version: u32,
        programs: Vec<Program>,
        omitted: usize,
        default_status: Option<DefaultStatus>,
    },
    Unavailable {
        version: u32,
        reason: String,
    },
}

/// Settings' read-only client of the authenticated desktop catalog route.
pub struct DesktopCatalog;

fn call(request: &Request<'_>) -> Result<Reply, String> {
    let body = serde_json::to_vec(request)
        .map_err(|_| "The application list could not be requested.".to_owned())?;
    let answer = crate::desktop_service::call(&body)?;
    serde_json::from_slice(&answer).map_err(|_| "Settings and the desktop do not agree about default applications. Close and reopen Settings.".to_owned())
}

impl Catalog for DesktopCatalog {
    fn types(&mut self) -> Result<TypeList, String> {
        match call(&Request::Types {
            service: SERVICE,
            version: VERSION,
        })? {
            Reply::Types {
                version: VERSION,
                types,
                omitted,
            } => Ok(TypeList { types, omitted }),
            Reply::Unavailable {
                version: VERSION,
                reason,
            } => Err(reason),
            _ => Err(
                "The desktop could not provide the application types. Refresh the list.".to_owned(),
            ),
        }
    }

    fn programs(&mut self, kind: &str, default: Option<&str>) -> Result<TypePrograms, String> {
        match call(&Request::ListType {
            service: SERVICE,
            version: VERSION,
            mime_type: kind,
            default,
        })? {
            Reply::Programs {
                version: VERSION,
                programs,
                omitted,
                default_status,
            } => Ok(TypePrograms {
                programs,
                omitted,
                default_status,
            }),
            Reply::Unavailable {
                version: VERSION,
                reason,
            } => Err(reason),
            _ => Err(
                "The desktop could not provide the application choices. Refresh the list."
                    .to_owned(),
            ),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    Refresh {
        selection: Option<Selection>,
    },
    Choose {
        selection: Selection,
        association_id: String,
    },
    Reset {
        selection: Selection,
    },
}

impl Command {
    fn selection(&self) -> Option<Selection> {
        match self {
            Self::Refresh { selection } => selection.clone(),
            Self::Choose { selection, .. } | Self::Reset { selection } => Some(selection.clone()),
        }
    }
}

/// Completion of one owned request. A failed or partially saved mutation still
/// reloads the actual state; a later read failure never disguises a saved choice.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Update {
    pub request: u64,
    pub saved: Option<Result<(), String>>,
    pub snapshot: Result<Snapshot, String>,
}

fn perform(
    request: u64,
    command: Command,
    preferences: &Preferences,
    catalog: &mut impl Catalog,
) -> Update {
    let saved = match &command {
        Command::Refresh { .. } => None,
        Command::Choose {
            selection,
            association_id,
        } => Some(preferences.choose(selection, association_id, catalog)),
        Command::Reset { selection } => Some(preferences.reset(selection)),
    };
    Update {
        request,
        saved,
        snapshot: snapshot(preferences, catalog, command.selection()),
    }
}

/// One serial worker and at most one admitted request. Submission and polling
/// do no IO. Dropping the frontend closes its queue; an admitted save finishes
/// on the worker, then that worker exits without blocking the GUI's destructor.
pub struct Backend {
    commands: SyncSender<(u64, Command)>,
    replies: Receiver<Update>,
    next: u64,
    pending: Option<u64>,
    pending_save: bool,
}

impl Backend {
    pub fn start(wake: impl Fn() + Send + 'static) -> std::io::Result<Self> {
        let (commands, queue) = mpsc::sync_channel::<(u64, Command)>(1);
        let (send, replies) = mpsc::channel();
        std::thread::Builder::new()
            .name("default-applications".to_owned())
            .spawn(move || {
                let mut catalog = DesktopCatalog;
                while let Ok((request, command)) = queue.recv() {
                    let update = match Preferences::current() {
                        Ok(preferences) => perform(request, command, &preferences, &mut catalog),
                        Err(reason) => Update {
                            request,
                            saved: (!matches!(command, Command::Refresh { .. }))
                                .then(|| Err(reason.clone())),
                            snapshot: Err(reason),
                        },
                    };
                    if send.send(update).is_err() {
                        break;
                    }
                    wake();
                }
            })?;
        Ok(Self {
            commands,
            replies,
            next: 1,
            pending: None,
            pending_save: false,
        })
    }

    /// Admit one operation. Never silently supersede or replay a default save.
    pub fn submit(&mut self, command: Command) -> Result<u64, String> {
        if self.pending.is_some() {
            return Err("The application setting is still being read or saved.".to_owned());
        }
        let request = self.next;
        let next = self.next.checked_add(1).ok_or_else(|| {
            "Close and reopen Settings before changing another application.".to_owned()
        })?;
        let saving = !matches!(command, Command::Refresh { .. });
        self.commands.try_send((request, command)).map_err(|_| {
            "The application settings worker is unavailable. Close and reopen Settings.".to_owned()
        })?;
        self.pending = Some(request);
        self.pending_save = saving;
        self.next = next;
        Ok(request)
    }

    #[must_use]
    pub fn busy(&self) -> bool {
        self.pending.is_some()
    }

    pub fn poll(&mut self) -> Option<Update> {
        match self.replies.try_recv() {
            Ok(update) => { if self.pending == Some(update.request) { self.pending = None; } Some(update) },
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => self.pending.take().map(|request| Update { request,
                saved: self.pending_save.then(|| Err("The application settings worker stopped before confirming the result. Refresh your settings before trying again.".to_owned())),
                snapshot: Err("The application list could not be refreshed.".to_owned()) }),
        }
    }
}

#[cfg(test)]
mod tests;
