//! GUI-neutral controller (launch_backend(wake) -> refresh -> poll on wake; only Backend does IO;
//! views read unmodified Snapshot/Choice).
//! Because Backend returns only one inspected choice per request, changing a common setting
//! triggers a follow-up read of the inspected type so it is never lost or stale.

use seeddesk_app_services::default_applications::{
    Backend, Choice, Command, Selection, Snapshot, Update,
};

pub trait Worker {
    fn submit(&mut self, command: Command) -> Result<u64, String>;
    fn poll(&mut self) -> Option<Update>;
}

impl Worker for Backend {
    fn submit(&mut self, command: Command) -> Result<u64, String> {
        Backend::submit(self, command)
    }

    fn poll(&mut self) -> Option<Update> {
        Backend::poll(self)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Freshness {
    Unloaded,
    Current,
    /// Last known data retained while a request runs or after a read failure.
    Retained,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ActionError {
    Busy,
    NotCurrent,
    InvalidType(String),
    IneligibleCandidate,
    NothingToReset,
    Worker(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pending {
    /// The worker's identity for this request. The page reads only the
    /// command; the tests match completions by it.
    #[allow(dead_code)]
    pub request: u64,
    pub command: Command,
    /// Whether this is the model's own reading of the inspected type after
    /// a change elsewhere, which keeps that change's completion.
    pub follow_up: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SaveState {
    NotRequested,
    /// Worker succeeded and fresh readback agrees with the submitted change.
    Confirmed,
    /// May include a partial write. Read the current snapshot, not the intent.
    Failed(String),
    /// The worker reported success but fresh readback disagrees.
    Disagrees,
    /// A save has no successful readback, so its resulting state is unknown.
    Unconfirmed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Completion {
    /// The worker's identity for the request this answers. The page reads
    /// only the command; the tests match completions by it.
    #[allow(dead_code)]
    pub request: u64,
    pub command: Command,
    pub save: SaveState,
    pub read_error: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DefaultSummary<'a> {
    NoDefault,
    Shared(&'a str),
    Different,
}

/// What one choice is set to as a whole. A common identity is independent of
/// availability: inspect the individual TypeState.default_status fields even
/// when this is Shared.
pub fn default_summary(choice: &Choice) -> DefaultSummary<'_> {
    if choice
        .types
        .iter()
        .all(|row| row.resolution.effective.is_none())
    {
        DefaultSummary::NoDefault
    } else if let Some(id) = choice.common_default() {
        DefaultSummary::Shared(id)
    } else {
        DefaultSummary::Different
    }
}

pub struct Model<W = Backend> {
    worker: W,
    snapshot: Option<Snapshot>,
    freshness: Freshness,
    kind: Option<String>,
    search: String,
    pending: Option<Pending>,
    completion: Option<Completion>,
}

impl Model<Backend> {
    /// Spawns the existing IO worker; no catalog or preference read occurs here.
    pub fn launch_backend(wake: impl Fn() + Send + 'static) -> std::io::Result<Self> {
        Backend::start(wake).map(Self::with_worker)
    }
}

impl<W: Worker> Model<W> {
    pub fn with_worker(worker: W) -> Self {
        Self {
            worker,
            snapshot: None,
            freshness: Freshness::Unloaded,
            kind: None,
            search: String::new(),
            pending: None,
            completion: None,
        }
    }

    pub fn snapshot(&self) -> Option<&Snapshot> {
        self.snapshot.as_ref()
    }

    pub fn freshness(&self) -> Freshness {
        self.freshness
    }

    pub fn pending(&self) -> Option<&Pending> {
        self.pending.as_ref()
    }

    pub fn busy(&self) -> bool {
        self.pending.is_some()
    }

    /// Whether a change is on its way to the person's settings, rather than a reading.
    pub fn saving(&self) -> bool {
        self.pending
            .as_ref()
            .is_some_and(|pending| !matches!(pending.command, Command::Refresh { .. }))
    }

    pub fn completion(&self) -> Option<&Completion> {
        self.completion.as_ref()
    }

    pub fn kind(&self) -> Option<&str> {
        self.kind.as_deref()
    }

    /// What the last reading says about `selection`. An exact type has an
    /// answer only when it is the type that reading inspected, so an earlier
    /// type's data never shows under a newly chosen one.
    pub fn choice(&self, selection: &Selection) -> Option<&Choice> {
        choice(self.snapshot.as_ref()?, selection)
    }

    pub fn type_choice(&self) -> Option<&Choice> {
        self.choice(&Selection::Type(self.kind.clone()?))
    }

    pub fn search(&self) -> &str {
        &self.search
    }

    /// Local filtering remains available while an IO operation is pending.
    pub fn set_search(&mut self, search: String) {
        self.search = search;
    }

    pub fn visible_types(&self) -> impl Iterator<Item = &str> {
        let needle = self.search.trim().to_ascii_lowercase();
        self.snapshot
            .iter()
            .flat_map(|snapshot| &snapshot.types)
            .filter(move |kind| kind.to_ascii_lowercase().contains(&needle))
            .map(String::as_str)
    }

    pub fn omitted_types(&self) -> usize {
        self.snapshot
            .as_ref()
            .map_or(0, |snapshot| snapshot.omitted_types)
    }

    pub fn refresh(&mut self) -> Result<u64, ActionError> {
        self.admit(Command::Refresh {
            selection: self.kind.clone().map(Selection::Type),
        })
    }

    /// Inspect one exact type. Type(http/https) stays distinct from the
    /// grouped Browser. Returns None when that type's data is already current
    /// and needs no request.
    pub fn select_type(&mut self, kind: &str) -> Result<Option<u64>, ActionError> {
        self.idle()?;
        let Selection::Type(kind) = normalize(Selection::Type(kind.to_owned()))? else {
            unreachable!("an exact type stays an exact type");
        };
        let selection = Selection::Type(kind.clone());
        if self.freshness == Freshness::Current && self.choice(&selection).is_some() {
            self.kind = Some(kind);
            return Ok(None);
        }
        let request = self.admit(Command::Refresh {
            selection: Some(selection),
        })?;
        self.kind = Some(kind);
        Ok(Some(request))
    }

    pub fn can_change(&self, selection: &Selection) -> bool {
        !self.busy() && self.freshness == Freshness::Current && self.choice(selection).is_some()
    }

    /// Make `association_id` open what `selection` covers. Only an identity
    /// in the backend's eligible intersection is accepted; the backend
    /// validates it again against a fresh catalog before writing.
    pub fn choose(
        &mut self,
        selection: Selection,
        association_id: &str,
    ) -> Result<u64, ActionError> {
        self.current(&selection)?;
        if !self.has_candidate(&selection, association_id) {
            return Err(ActionError::IneligibleCandidate);
        }
        self.admit(Command::Choose {
            selection,
            association_id: association_id.to_owned(),
        })
    }

    pub fn reset(&mut self, selection: Selection) -> Result<u64, ActionError> {
        self.current(&selection)?;
        if !self
            .choice(&selection)
            .is_some_and(|choice| choice.can_reset)
        {
            return Err(ActionError::NothingToReset);
        }
        self.admit(Command::Reset { selection })
    }

    /// Applies only the admitted request's completion: a returned snapshot replaces retained state
    /// even on failed/partial saves, while failed reads keep the old snapshot and disable
    /// mutations.
    /// Completions omitting the inspected type trigger a follow-up read that preserves the
    /// completion's save state.
    pub fn poll(&mut self) -> bool {
        let Some(update) = self.worker.poll() else {
            return false;
        };
        let Some(pending) = self
            .pending
            .take_if(|pending| pending.request == update.request)
        else {
            return false;
        };
        let read_error = update.snapshot.as_ref().err().cloned();
        let save = save_state(&pending.command, &update);
        match update.snapshot {
            Ok(snapshot) => {
                self.snapshot = Some(snapshot);
                self.freshness = Freshness::Current;
            }
            Err(_) => {
                self.freshness = if self.snapshot.is_some() {
                    Freshness::Retained
                } else {
                    Freshness::Unloaded
                }
            }
        }
        match self.completion.as_mut().filter(|_| pending.follow_up) {
            Some(completion) => {
                if read_error.is_some() {
                    completion.read_error = read_error;
                }
            }
            None => {
                self.completion = Some(Completion {
                    request: update.request,
                    command: pending.command,
                    save,
                    read_error,
                });
            }
        }
        if !pending.follow_up
            && self.freshness == Freshness::Current
            && self.type_choice().is_none()
        {
            if let Some(kind) = self.kind.clone() {
                // The page keeps its place even when the reading cannot be
                // asked for: the type then shows as unread, with Read again.
                let command = Command::Refresh {
                    selection: Some(Selection::Type(kind)),
                };
                if let Ok(request) = self.worker.submit(command.clone()) {
                    self.pending = Some(Pending {
                        request,
                        command,
                        follow_up: true,
                    });
                    self.freshness = Freshness::Retained;
                }
            }
        }
        true
    }

    fn idle(&self) -> Result<(), ActionError> {
        if self.busy() {
            Err(ActionError::Busy)
        } else {
            Ok(())
        }
    }

    fn current(&self, selection: &Selection) -> Result<(), ActionError> {
        self.idle()?;
        if self.freshness == Freshness::Current && self.choice(selection).is_some() {
            Ok(())
        } else {
            Err(ActionError::NotCurrent)
        }
    }

    fn has_candidate(&self, selection: &Selection, id: &str) -> bool {
        self.choice(selection).is_some_and(|choice| {
            choice
                .candidates
                .iter()
                .any(|candidate| candidate.association_id().as_deref() == Some(id))
        })
    }

    fn admit(&mut self, command: Command) -> Result<u64, ActionError> {
        self.idle()?;
        let request = self
            .worker
            .submit(command.clone())
            .map_err(ActionError::Worker)?;
        self.pending = Some(Pending {
            request,
            command,
            follow_up: false,
        });
        self.completion = None;
        self.freshness = if self.snapshot.is_some() {
            Freshness::Retained
        } else {
            Freshness::Unloaded
        };
        Ok(request)
    }
}

fn normalize(selection: Selection) -> Result<Selection, ActionError> {
    let types = selection
        .association_types()
        .map_err(ActionError::InvalidType)?;
    match selection {
        Selection::Type(_) => Ok(Selection::Type(types[0].clone())),
        _ => Ok(selection),
    }
}

fn choice<'a>(snapshot: &'a Snapshot, selection: &Selection) -> Option<&'a Choice> {
    match selection {
        Selection::Browser => Some(&snapshot.browser),
        Selection::Mailer => Some(&snapshot.mailer),
        Selection::FileManager => Some(&snapshot.file_manager),
        Selection::Type(_) => snapshot
            .inspected
            .as_ref()
            .filter(|choice| &choice.selection == selection),
    }
}

fn save_state(command: &Command, update: &Update) -> SaveState {
    if matches!(command, Command::Refresh { .. }) {
        return SaveState::NotRequested;
    }
    match &update.saved {
        Some(Err(reason)) => SaveState::Failed(reason.clone()),
        Some(Ok(())) => match &update.snapshot {
            Ok(snapshot) if agrees(command, snapshot) => SaveState::Confirmed,
            Ok(_) => SaveState::Disagrees,
            Err(_) => SaveState::Unconfirmed,
        },
        None => SaveState::Unconfirmed,
    }
}

fn agrees(command: &Command, snapshot: &Snapshot) -> bool {
    let (selection, expected) = match command {
        Command::Choose {
            selection,
            association_id,
        } => (selection, Some(association_id.as_str())),
        Command::Reset { selection } => (selection, None),
        Command::Refresh { .. } => return false,
    };
    let Some(choice) = choice(snapshot, selection) else {
        return false;
    };
    let Ok(types) = selection.association_types() else {
        return false;
    };
    choice.types.len() == types.len()
        && types.iter().all(|kind| {
            choice.types.iter().any(|row| {
                row.resolution.mime_type == *kind
                    && row.resolution.user_choice.as_deref() == expected
                    && expected.is_none_or(|id| row.resolution.effective.as_deref() == Some(id))
            })
        })
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
