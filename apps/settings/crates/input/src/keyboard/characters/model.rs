use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

use seeddesk_app_storage::owned_work::{Completion, OwnedWorkLane, WorkerReply};
use seeddesk_app_ui::clipboard::Clipboard;

use super::data::{Character, Error, Page, Scalar};
use super::worker::{Request, Session};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    Closed,
    Loading,
    /// Waiting for a new query/page. Old rows may be painted but not chosen.
    Searching,
    Empty,
    NoMatch,
    Ready,
    Error(String),
    Unavailable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CopyFailure {
    Closed,
    Pending,
    NoSelection,
    SelectionChanged,
    Unavailable,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CopyState {
    Idle,
    Copied(Scalar),
    Refused(CopyFailure),
}

/// A copy of exactly one reviewed scalar's UTF-8, never its name or U+label.
/// It holds no provider allocation. Creation alone publishes nothing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CopyIntent {
    text: String,
}
#[cfg(test)]
impl CopyIntent {
    pub fn bytes(&self) -> &[u8] {
        self.text.as_bytes()
    }
}

#[cfg(test)]
type Starter = Box<dyn FnMut(Request) -> std::sync::mpsc::Receiver<Result<Page, Error>>>;

pub struct Model {
    state: State,
    typed: String,
    rows: Vec<Character>,
    next: Option<Scalar>,
    selected: Option<Scalar>,
    copy: CopyState,
    session: Option<Arc<Session>>,
    identity: Arc<()>,
    active: Option<Request>,
    queued: Option<Request>,
    lane: OwnedWorkLane<Result<Page, Error>>,
    #[cfg(test)]
    starter: Option<Starter>,
}

impl Default for Model {
    fn default() -> Self {
        let mut lane = OwnedWorkLane::default();
        lane.wake_with(Arc::new(seeddesk_settings_ui::wake::ring));
        Self {
            state: State::Closed,
            typed: String::new(),
            rows: Vec::new(),
            next: None,
            selected: None,
            copy: CopyState::Idle,
            session: None,
            identity: Arc::new(()),
            active: None,
            queued: None,
            lane,
            #[cfg(test)]
            starter: None,
        }
    }
}

impl Model {
    pub fn state(&self) -> &State {
        &self.state
    }
    #[cfg(test)]
    pub fn query(&self) -> &str {
        &self.typed
    }
    pub fn rows(&self) -> &[Character] {
        &self.rows
    }
    pub fn has_next(&self) -> bool {
        self.next.is_some()
    }
    pub fn selected(&self) -> Option<Scalar> {
        self.selected
    }
    pub fn copy_state(&self) -> &CopyState {
        &self.copy
    }
    pub fn is_open(&self) -> bool {
        self.session.is_some()
    }
    pub fn busy(&self) -> bool {
        matches!(self.state, State::Loading | State::Searching)
    }

    pub fn open(&mut self) {
        if self.is_open() {
            return;
        }
        self.session = Some(Arc::new(Session::default()));
        self.typed.clear();
        self.request(None, true);
    }

    pub fn retry(&mut self) {
        if self.is_open() {
            self.request(None, true);
        }
    }

    pub fn search(&mut self, typed: String) {
        if !self.is_open()
            || (self.typed == typed && !matches!(self.state, State::Error(_) | State::Unavailable))
        {
            return;
        }
        self.typed = typed;
        self.request(None, false);
    }

    /// Replace the current page with its successor. `search` with the current
    /// text and `first_page` allow a caller to return without retaining pages.
    pub fn next_page(&mut self) -> bool {
        if self.busy() {
            return false;
        }
        let Some(after) = self.next else {
            return false;
        };
        self.request(Some(after), false);
        true
    }
    pub fn first_page(&mut self) {
        if self.is_open() {
            self.request(None, false);
        }
    }

    fn request(&mut self, after: Option<Scalar>, loading: bool) {
        self.cancel_active();
        self.identity = Arc::new(());
        self.selected = None;
        self.copy = CopyState::Idle;
        self.next = None;
        self.state = if loading {
            State::Loading
        } else {
            State::Searching
        };
        self.queued = Some(Request {
            identity: Arc::clone(&self.identity),
            session: Arc::clone(self.session.as_ref().expect("open tool")),
            cancel: Arc::new(AtomicBool::new(false)),
            typed: self.typed.clone(),
            after,
        });
        self.start_next();
    }

    fn start_next(&mut self) {
        if self.lane.work.is_busy() {
            return;
        }
        let Some(request) = self.queued.take() else {
            return;
        };
        let job = request.clone();
        self.active = Some(request);
        // Even a cancelled physical worker finishes before the next starts.
        #[cfg(test)]
        if let Some(starter) = &mut self.starter {
            self.lane
                .work
                .start_foreground(|| starter(job))
                .expect("idle character lane");
            return;
        }
        assert!(self.lane.start(false, move || job.run()));
    }

    fn cancel_active(&self) {
        if let Some(request) = &self.active {
            request.cancel.store(true, Ordering::Relaxed);
        }
    }

    pub fn close(&mut self) {
        self.cancel_active();
        if let Some(session) = self.session.take() {
            session.close();
        }
        self.identity = Arc::new(());
        self.queued = None;
        self.rows = Vec::new();
        self.typed = String::new();
        self.next = None;
        self.selected = None;
        self.copy = CopyState::Idle;
        self.state = State::Closed;
    }

    /// Wake-driven completion only: performs no source reads or scans.
    pub fn poll(&mut self) -> bool {
        let Some(received) = self.lane.work.try_receive() else {
            return false;
        };
        let request = self.active.take().expect("admitted character work");
        let completion = match &received.reply {
            WorkerReply::Answer(Ok(_)) => Completion::Succeeded,
            _ => Completion::Failed,
        };
        let changed = self.complete(&request, received.reply);
        self.lane
            .work
            .accept(&received.token, completion)
            .expect("owned character completion");
        self.start_next();
        changed
    }

    fn complete(&mut self, request: &Request, reply: WorkerReply<Result<Page, Error>>) -> bool {
        if !self.is_open() || !Arc::ptr_eq(&request.identity, &self.identity) {
            return false;
        }
        match reply {
            WorkerReply::Answer(Ok(page)) => {
                self.rows = page.rows;
                self.next = page.next;
                self.state = if seeddesk_app_ui::search::Query::new(&self.typed).is_empty() {
                    State::Empty
                } else if self.rows.is_empty() {
                    State::NoMatch
                } else {
                    State::Ready
                };
            }
            WorkerReply::Answer(Err(Error::Data(reason) | Error::Query(reason))) => {
                self.state = State::Error(reason)
            }
            WorkerReply::Answer(Err(Error::Cancelled)) => return false,
            WorkerReply::Disconnected => self.state = State::Unavailable,
        }
        true
    }

    pub fn select(&mut self, scalar: Scalar) -> bool {
        if self.state != State::Ready || !self.rows.iter().any(|row| row.scalar == scalar) {
            return false;
        }
        self.selected = Some(scalar);
        self.copy = CopyState::Idle;
        true
    }

    pub fn review(&self) -> Option<&Character> {
        if self.state != State::Ready {
            return None;
        }
        self.rows
            .iter()
            .find(|row| Some(row.scalar) == self.selected)
    }

    pub fn copy_intent(&self, expected: Scalar) -> Result<CopyIntent, CopyFailure> {
        if !self.is_open() {
            return Err(CopyFailure::Closed);
        }
        if self.busy() {
            return Err(CopyFailure::Pending);
        }
        let row = self.review().ok_or(CopyFailure::NoSelection)?;
        if row.scalar != expected {
            return Err(CopyFailure::SelectionChanged);
        }
        Ok(CopyIntent {
            text: row.scalar.value().to_string(),
        })
    }

    /// Call only for an explicit Copy with the pressed scalar; `Clipboard` owns the immutable
    /// snapshot even after query/close releases provider data.
    pub fn copy_to(
        &mut self,
        clipboard: &mut Clipboard,
        expected: Scalar,
    ) -> Result<(), CopyFailure> {
        let result = self.copy_intent(expected).and_then(|intent| {
            if clipboard.copy(intent.text) {
                Ok(())
            } else {
                Err(CopyFailure::Unavailable)
            }
        });
        self.copy = match result {
            Ok(()) => CopyState::Copied(expected),
            Err(reason) => CopyState::Refused(reason),
        };
        result
    }
}

impl Drop for Model {
    fn drop(&mut self) {
        self.close();
    }
}

#[cfg(test)]
pub(super) mod test_support {
    use super::super::data::Dataset;
    use super::*;
    use std::{
        cell::RefCell,
        collections::VecDeque,
        rc::Rc,
        sync::mpsc::{self, Sender},
    };

    pub struct Delivery {
        pub send: Sender<Result<Page, Error>>,
        pub request: Request,
    }
    pub type Deliveries = Rc<RefCell<VecDeque<Delivery>>>;
    /// Only scheduling is controlled. Requests run the production parser,
    /// cancellation, search and cache, and poll uses the real owned slot.
    #[allow(clippy::field_reassign_with_default)] // Model's Drop forbids struct update.
    pub fn fixture(data: Dataset) -> (Model, Deliveries) {
        let deliveries = Deliveries::default();
        let outgoing = Rc::clone(&deliveries);
        let mut model = Model::default();
        model.starter = Some(Box::new(move |request| {
            let (send, receive) = mpsc::channel();
            outgoing.borrow_mut().push_back(Delivery { send, request });
            receive
        }));
        model.session = Some(Arc::new(Session::fixture(data)));
        model.state = State::Empty;
        (model, deliveries)
    }
    pub fn take(deliveries: &Deliveries) -> Delivery {
        deliveries
            .borrow_mut()
            .pop_front()
            .expect("one admitted request")
    }
    pub fn finish(model: &mut Model, delivery: Delivery) {
        let reply = delivery.request.run();
        delivery.send.send(reply).unwrap();
        model.poll();
    }
    pub fn session(model: &Model) -> Arc<Session> {
        Arc::clone(model.session.as_ref().unwrap())
    }
}
