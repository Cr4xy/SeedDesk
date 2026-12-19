//! No-D-Bus worker owner for proxy config I/O. Edits and cancel are refused while pending so
//! replies cannot overwrite newer input; reads may be invalidated on page leave, while dropping the
//! owner drops only the reply channel and never aborts a started save.

use std::sync::Arc;

use super::{ProxyError, ProxyField, ProxyMode, ProxyPreferences, SaveOutcome, Store};
use crate::owned_work::{Completion, OwnedWorkLane, RunWorkers, WorkerReply};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProxyRequest {
    Load,
    Reload,
    Save,
}

/// Identity is scoped to one worker owner; counters alone cannot identify a
/// reply after a page closes and reopens. Never display this token in the UI.
#[derive(Clone, Debug)]
pub struct ProxyToken {
    owner: Arc<()>,
    serial: u64,
}
impl PartialEq for ProxyToken {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.owner, &other.owner) && self.serial == other.serial
    }
}
impl Eq for ProxyToken {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProxyWorkerError {
    Busy,
    NotLoaded,
    Unavailable,
    StaleReply,
    IdentityExhausted,
    Preference(ProxyError),
}
impl std::fmt::Display for ProxyWorkerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Busy => f.write_str("Wait for the current proxy operation to finish."),
            Self::NotLoaded => f.write_str("Load proxy preferences before editing or saving."),
            Self::Unavailable => f.write_str("The proxy operation could not finish. Try again."),
            Self::StaleReply => {
                f.write_str("This proxy read was discarded because its page changed.")
            }
            Self::IdentityExhausted => {
                f.write_str("Reopen the proxy preferences page before continuing.")
            }
            Self::Preference(error) => error.fmt(f),
        }
    }
}
impl std::error::Error for ProxyWorkerError {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProxyOutcome {
    Loaded,
    Reloaded,
    Saved(SaveOutcome),
}

/// Already applied (or refused) terminal event. No model/credentials are carried
/// in event metadata, so it is safe to use for operation status and debugging.
#[derive(Debug)]
pub struct ProxyEvent {
    pub token: ProxyToken,
    pub request: ProxyRequest,
    pub result: Result<ProxyOutcome, ProxyWorkerError>,
}

#[derive(Clone)]
enum Source {
    Session,
    Store(Store),
}
impl Source {
    fn load(self) -> ProxyPreferences {
        match self {
            Self::Session => ProxyPreferences::load(),
            Self::Store(store) => ProxyPreferences::load_from(store),
        }
    }
}

struct Reply {
    token: ProxyToken,
    model: ProxyPreferences,
    result: Result<ProxyOutcome, ProxyWorkerError>,
}
struct Pending {
    token: ProxyToken,
    request: ProxyRequest,
    discarded: bool,
}

pub struct ProxyWorker {
    owner: Arc<()>,
    serial: u64,
    source: Source,
    model: Option<ProxyPreferences>,
    lane: OwnedWorkLane<Reply>,
    workers: RunWorkers,
    pending: Option<Pending>,
    pub error: Option<ProxyWorkerError>,
}
impl Default for ProxyWorker {
    fn default() -> Self {
        Self::with_workers(RunWorkers::default())
    }
}
impl ProxyWorker {
    fn new(source: Source, workers: RunWorkers) -> Self {
        Self {
            owner: Arc::new(()),
            serial: 0,
            source,
            model: None,
            lane: OwnedWorkLane::default(),
            workers,
            pending: None,
            error: None,
        }
    }
    /// No I/O at construction, for either a session or an injected store.
    pub fn with_store(store: Store) -> Self {
        Self::with_store_and_workers(store, RunWorkers::default())
    }
    /// Share the application's run owner. Retain another clone outside the
    /// window state and call its `finish` only after the shell returns. Dropping
    /// this proxy owner never joins work or cancels an admitted save.
    pub fn with_workers(workers: RunWorkers) -> Self {
        Self::new(Source::Session, workers)
    }
    pub fn with_store_and_workers(store: Store, workers: RunWorkers) -> Self {
        Self::new(Source::Store(store), workers)
    }
    pub fn wake_with(&mut self, wake: Arc<dyn Fn() + Send + Sync>) {
        self.lane.wake_with(wake);
    }
    pub fn model(&self) -> Option<&ProxyPreferences> {
        self.model.as_ref()
    }
    pub fn is_busy(&self) -> bool {
        self.pending.is_some()
    }
    pub fn pending_token(&self) -> Option<&ProxyToken> {
        self.pending.as_ref().map(|p| &p.token)
    }
    pub fn can_save(&self) -> bool {
        !self.is_busy() && self.model.as_ref().is_some_and(ProxyPreferences::can_save)
    }

    fn editable(&mut self) -> Result<&mut ProxyPreferences, ProxyWorkerError> {
        if self.is_busy() {
            return Err(ProxyWorkerError::Busy);
        }
        self.model.as_mut().ok_or(ProxyWorkerError::NotLoaded)
    }
    pub fn set_mode(&mut self, mode: ProxyMode) -> Result<(), ProxyWorkerError> {
        self.editable()?.draft.mode = mode;
        Ok(())
    }
    pub fn edit(&mut self, field: ProxyField, text: String) -> Result<(), ProxyWorkerError> {
        self.editable()?.draft.set(field, text);
        Ok(())
    }
    pub fn cancel(&mut self) -> Result<(), ProxyWorkerError> {
        self.editable()?.cancel();
        self.error = None;
        Ok(())
    }

    pub fn submit(&mut self, request: ProxyRequest) -> Result<ProxyToken, ProxyWorkerError> {
        let workers = self.workers.clone();
        self.submit_with(request, move |lane, job| {
            lane.start_owned(false, &workers, job)
        })
    }

    fn submit_with(
        &mut self,
        request: ProxyRequest,
        start: impl FnOnce(&mut OwnedWorkLane<Reply>, Box<dyn FnOnce() -> Reply + Send>) -> bool,
    ) -> Result<ProxyToken, ProxyWorkerError> {
        if self.is_busy() {
            return Err(ProxyWorkerError::Busy);
        }
        // Repeated Load must not silently discard an existing draft; Reload is
        // the explicit operation that discards edits after a successful read.
        if request == ProxyRequest::Load && self.model.is_some() {
            return Err(ProxyWorkerError::Busy);
        }
        let model = self.model.clone();
        if request != ProxyRequest::Load && model.is_none() {
            return Err(ProxyWorkerError::NotLoaded);
        }
        let serial = self
            .serial
            .checked_add(1)
            .ok_or(ProxyWorkerError::IdentityExhausted)?;
        let token = ProxyToken {
            owner: self.owner.clone(),
            serial,
        };
        let reply_token = token.clone();
        let source = self.source.clone();
        let job = Box::new(move || {
            let mut model = model.unwrap_or_else(|| source.load());
            let result = match request {
                ProxyRequest::Load => model.load_error().map_or(Ok(ProxyOutcome::Loaded), |e| {
                    Err(ProxyWorkerError::Preference(e))
                }),
                ProxyRequest::Reload => model
                    .reload()
                    .map(|()| ProxyOutcome::Reloaded)
                    .map_err(ProxyWorkerError::Preference),
                ProxyRequest::Save => model
                    .save()
                    .map(ProxyOutcome::Saved)
                    .map_err(ProxyWorkerError::Preference),
            };
            Reply {
                token: reply_token,
                model,
                result,
            }
        });
        if !start(&mut self.lane, job) {
            return Err(ProxyWorkerError::Busy);
        }
        self.serial = serial;
        self.pending = Some(Pending {
            token: token.clone(),
            request,
            discarded: false,
        });
        self.error = None;
        Ok(token)
    }

    /// Joins retained work after the window loop exits; never call from the window event loop (may
    /// block on filesystem I/O). Poll pending Save receipts before closing the page, or drop this
    /// owner and finish the shared RunWorkers after the shell returns.
    pub fn finish(self) {
        let Self { lane, workers, .. } = self;
        drop(lane);
        workers.finish();
    }

    /// Invalidate only a read. It remains pending until its worker ends, so no
    /// replacement request can race it. A save is never presented as cancelled.
    pub fn discard_read(&mut self) -> Result<(), ProxyWorkerError> {
        match self.pending.as_mut() {
            Some(pending) if pending.request != ProxyRequest::Save => {
                pending.discarded = true;
                Ok(())
            }
            Some(_) => Err(ProxyWorkerError::Busy),
            None => Ok(()),
        }
    }

    /// Nonblocking: apply one exact reply and close its owned receipt only
    /// after model acceptance. Spawn failure/panic becomes a terminal refusal;
    /// the old model and its raw draft survive.
    pub fn poll(&mut self) -> Option<ProxyEvent> {
        let received = self.lane.work.try_receive()?;
        let pending = self.pending.take().expect("an admitted proxy request");
        let result = match received.reply {
            WorkerReply::Answer(reply) if reply.token == pending.token && !pending.discarded => {
                self.model = Some(reply.model);
                reply.result
            }
            WorkerReply::Answer(_) => Err(ProxyWorkerError::StaleReply),
            WorkerReply::Disconnected => Err(ProxyWorkerError::Unavailable),
        };
        let completion = if result.is_ok() {
            Completion::Succeeded
        } else {
            Completion::Failed
        };
        self.lane
            .work
            .accept(&received.token, completion)
            .expect("this lane's exact current completion");
        self.error = result.as_ref().err().copied();
        Some(ProxyEvent {
            token: pending.token,
            request: pending.request,
            result,
        })
    }
}

#[cfg(test)]
#[path = "worker_tests.rs"]
mod tests;
