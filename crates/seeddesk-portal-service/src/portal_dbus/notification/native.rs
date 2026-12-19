//! Native relay leaf. The generation owns source admission, policy, archived
//! notices and action authorization; this helper retains only minted routes and
//! a bounded queue of server-authorized deliveries. No operation is retried.

use std::{
    collections::{BTreeMap, VecDeque},
    os::fd::{AsFd, BorrowedFd, OwnedFd},
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, MutexGuard,
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use anyhow::{ensure, Result};
use seeddesk_core::{
    application_activation, dbus::Message, desktop_service, process_facts::ProcessReference,
    service_principal::DelegatedProcessIdentity,
};

use super::{Backend, BackendError, Cancellation, Operation, Route, MAX_ROUTES};
use crate::notification_portal::{
    wire::{self, Outcome, Reply, Request, RouteIdentity, WatchFrame},
    Action,
};

const MAX_ACTIONS: usize = 32;
// Charging the entire serialized Action is stricter than charging targets alone.
const MAX_ACTION_BYTES: usize = 256 * 1024;
const OPERATION_WATCHDOG: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("desktop.notification_operation");

trait RecipientGuard: Send {
    fn ensure_consistent(&self) -> Result<()>;
}
impl RecipientGuard for crate::activation_recipient::ProcessImage {
    fn ensure_consistent(&self) -> Result<()> {
        self.ensure_consistent()
    }
}

trait Transport: Send + Sync + 'static {
    fn pin_recipient(&self, process: ProcessReference) -> Result<Box<dyn RecipientGuard>> {
        Ok(Box::new(crate::activation_recipient::ProcessImage::pin(
            process,
        )?))
    }
    fn call(
        &self,
        body: &[u8],
        descriptor: Option<&OwnedFd>,
        process: Option<DelegatedProcessIdentity>,
        timeout: Duration,
        cancelled: &AtomicBool,
    ) -> Result<Vec<u8>>;
    fn watch(
        &self,
        body: &[u8],
        process: Option<DelegatedProcessIdentity>,
        cancelled: &AtomicBool,
        receive: &mut dyn FnMut(Vec<u8>) -> Result<()>,
    ) -> Result<()>;
}

struct NativeTransport(PathBuf);

impl Transport for NativeTransport {
    fn call(
        &self,
        body: &[u8],
        descriptor: Option<&OwnedFd>,
        process: Option<DelegatedProcessIdentity>,
        timeout: Duration,
        cancelled: &AtomicBool,
    ) -> Result<Vec<u8>> {
        // Wait for the same helper's registration on this owned worker, so
        // admission cannot race the asynchronous startup observation queued
        // before RequestName. Registration never runs on the bus dispatcher.
        let started = OPERATION_WATCHDOG.now();
        ensure!(
            !cancelled.load(Ordering::Acquire)
                && desktop_service::register_principal_relay(&self.0, timeout)?,
            "notification helper was not admitted"
        );
        let remaining = timeout
            .checked_sub(OPERATION_WATCHDOG.since(started))
            .filter(|left| !left.is_zero())
            .ok_or_else(|| anyhow::anyhow!("notification admission timed out"))?;
        desktop_service::call_cancellable_as_process(
            &self.0, body, descriptor, process, remaining, cancelled,
        )
    }

    fn watch(
        &self,
        body: &[u8],
        process: Option<DelegatedProcessIdentity>,
        cancelled: &AtomicBool,
        receive: &mut dyn FnMut(Vec<u8>) -> Result<()>,
    ) -> Result<()> {
        // This primitive forbids descriptors in both directions. Idle waits use
        // its generic 50ms cancellation poll, with no feature retry or timer.
        desktop_service::watch_as_process(&self.0, body, process, cancelled, receive)
    }
}

/// An admitted delivery retains the exact recipient process/image through
/// its final signal construction. The target cannot be extracted by a caller.
pub struct GuardedAction {
    route: Route,
    id: String,
    action: Action,
    bytes: usize,
    guard: Box<dyn RecipientGuard>,
}

impl GuardedAction {
    pub fn emit(self, service: &super::Service) -> Result<Option<Message>> {
        self.guard.ensure_consistent()?;
        service.emit_action(&self.route, &self.id, &self.action)
    }
}

#[derive(Default)]
struct State {
    instance: Option<String>,
    routes: BTreeMap<String, Route>,
    actions: VecDeque<GuardedAction>,
    bytes: usize,
}

impl State {
    fn current(&self, route: &Route) -> bool {
        route.is_live()
            && self.instance.as_deref() == Some(route.service_instance())
            && self.routes.get(route.sender()).is_some_and(|current| {
                current.is_live()
                    && Arc::ptr_eq(&current.owner, &route.owner)
                    && Arc::ptr_eq(&current.bus.0, &route.bus.0)
                    && identity(current) == identity(route)
            })
    }

    fn prune(&mut self) {
        self.routes.retain(|_, route| route.is_live());
        let actions = std::mem::take(&mut self.actions);
        self.bytes = 0;
        for delivery in actions {
            if self.current(&delivery.route) {
                self.bytes += delivery.bytes;
                self.actions.push_back(delivery);
            }
        }
    }

    fn admit(&mut self, route: &Route) -> Result<()> {
        ensure!(route.is_live(), "inactive notification route");
        let identity = identity(route);
        identity.validate()?;
        ensure!(
            self.instance
                .as_deref()
                .is_none_or(|instance| instance == route.service_instance()),
            "foreign notification adapter"
        );
        self.prune();
        ensure!(
            self.routes.contains_key(route.sender()) || self.routes.len() < MAX_ROUTES,
            "notification route capacity exhausted"
        );
        // A same-name live owner cannot be replaced by another minted owner,
        // even when the claimed process birth and adapter UUID happen to agree.
        ensure!(
            self.routes.get(route.sender()).is_none_or(|current| {
                Arc::ptr_eq(&current.owner, &route.owner)
                    && Arc::ptr_eq(&current.bus.0, &route.bus.0)
            }),
            "foreign notification owner"
        );
        self.instance
            .get_or_insert_with(|| route.service_instance().to_owned());
        self.routes.insert(route.sender().to_owned(), route.clone());
        Ok(())
    }
}

struct Shared {
    state: Mutex<State>,
    wake: Option<seeddesk_wait::Wake>,
    ended: AtomicBool,
}

impl Shared {
    fn new() -> Self {
        Self {
            state: Mutex::new(State::default()),
            wake: seeddesk_wait::Wake::new().ok(),
            ended: AtomicBool::new(false),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|error| error.into_inner())
    }

    fn notify(&self) {
        if let Some(wake) = &self.wake {
            let _ = wake.wake();
        }
    }

    fn drain_wake(&self) {
        if let Some(wake) = &self.wake {
            let _ = wake.clear();
        }
    }
}

struct WatchReceiver {
    shared: Arc<Shared>,
    instance: String,
    ready: bool,
}

impl WatchReceiver {
    fn receive(
        &mut self,
        bytes: Vec<u8>,
        transport: &dyn Transport,
        stop: &AtomicBool,
    ) -> Result<()> {
        match WatchFrame::decode(&bytes, 0)? {
            WatchFrame::Ready { service_instance } => {
                ensure!(
                    service_instance == self.instance,
                    "invalid notification watch greeting"
                );
                // A compatible generation restore acknowledges the same live
                // subscription again. It grants no routes or new incarnation.
                self.ready = true;
            }
            WatchFrame::Action {
                dispatch,
                route,
                id,
                action,
            } => {
                ensure!(
                    self.ready && route.service_instance == self.instance,
                    "invalid notification action stream"
                );
                let current = {
                    let mut state = self.shared.lock();
                    state.prune();
                    state
                        .routes
                        .get(&route.sender)
                        .filter(|current| state.current(current) && identity(current) == route)
                        .cloned()
                };
                let Some(current) = current else {
                    return Ok(());
                };
                // The owned watch worker does the blocking query. No queue lock
                // is held over process inspection or the bounded native call.
                let Ok(guard) = transport.pin_recipient(route.caller) else {
                    return Ok(());
                };
                let query = application_activation::encode_operation_request(&dispatch)?;
                let allowed = transport
                    .call(
                        &query,
                        None,
                        Some(DelegatedProcessIdentity {
                            pid: route.caller.pid,
                            start_ticks: route.caller.start_ticks,
                        }),
                        crate::portal::PORTAL_TRANSPORT_TIMEOUT,
                        stop,
                    )
                    .and_then(|reply| application_activation::decode_reply(&reply, false))
                    .is_ok_and(|reply| reply.allowed);
                if !allowed || stop.load(Ordering::Acquire) || guard.ensure_consistent().is_err() {
                    return Ok(());
                }
                let bytes = serde_json::to_vec(&action)?.len();
                let mut state = self.shared.lock();
                state.prune();
                if !state.current(&current) {
                    return Ok(());
                }
                ensure!(
                    state.actions.len() < MAX_ACTIONS && bytes <= MAX_ACTION_BYTES - state.bytes,
                    "notification action queue exhausted"
                );
                state.bytes += bytes;
                state.actions.push_back(GuardedAction {
                    route: current,
                    id,
                    action,
                    bytes,
                    guard,
                });
                self.shared.notify();
            }
        }
        Ok(())
    }
}

struct WatchTask {
    receiver: WatchReceiver,
    stop: Arc<AtomicBool>,
    finished: Arc<AtomicBool>,
}

impl WatchTask {
    fn run(mut self, transport: &dyn Transport) {
        let request = Request::new(wire::Operation::Watch {
            service_instance: self.receiver.instance.clone(),
        });
        if let Ok(bytes) = request.encode() {
            let _ = transport.watch(&bytes, None, &self.stop, &mut |bytes| {
                self.receiver.receive(bytes, transport, &self.stop)
            });
        }
        // Drop publishes a terminal notice on success, failure and panic alike.
    }
}

impl Drop for WatchTask {
    fn drop(&mut self) {
        self.finished.store(true, Ordering::Release);
        self.receiver.shared.ended.store(true, Ordering::Release);
        self.receiver.shared.notify();
    }
}

struct Subscription {
    stop: Arc<AtomicBool>,
    finished: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
    #[cfg(test)]
    task: Option<WatchTask>,
}

impl Drop for Subscription {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        // A controlled test task uses exactly the same terminal Drop path.
    }
}

/// Construct one backend per Notification Service and wrap it in Arc for that
/// service. Dropping the final backend cancels and joins its one owned watch.
pub struct NativeBackend {
    transport: Arc<dyn Transport>,
    shared: Arc<Shared>,
    subscription: Mutex<Option<Subscription>>,
    #[cfg(test)]
    controlled: bool,
}

impl NativeBackend {
    pub fn new(path: PathBuf) -> Self {
        Self::with_transport(Arc::new(NativeTransport(path)))
    }

    fn with_transport(transport: Arc<dyn Transport>) -> Self {
        Self {
            transport,
            shared: Arc::new(Shared::new()),
            subscription: Mutex::new(None),
            #[cfg(test)]
            controlled: false,
        }
    }

    fn start_watch(&self, instance: &str) {
        let mut slot = self
            .subscription
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if slot
            .as_ref()
            .is_some_and(|subscription| !subscription.finished.load(Ordering::Acquire))
        {
            return;
        }
        // A finished worker has no transport wait left; join it before starting
        // another so no two subscriptions can overlap, even on rapid Adds.
        drop(slot.take());
        let stop = Arc::new(AtomicBool::new(false));
        let finished = Arc::new(AtomicBool::new(false));
        let task = WatchTask {
            receiver: WatchReceiver {
                shared: self.shared.clone(),
                instance: instance.into(),
                ready: false,
            },
            stop: stop.clone(),
            finished: finished.clone(),
        };
        let mut subscription = Subscription {
            stop,
            finished,
            worker: None,
            #[cfg(test)]
            task: None,
        };
        #[cfg(test)]
        if self.controlled {
            subscription.task = Some(task);
            *slot = Some(subscription);
            return;
        }
        let transport = self.transport.clone();
        subscription.worker = thread::Builder::new()
            .name("notification-watch".into())
            .spawn(move || task.run(transport.as_ref()))
            .ok();
        // A failed spawn drops task and publishes the same terminal notice.
        *slot = Some(subscription);
    }

    /// The parent must emit through GuardedAction::emit, which rechecks the
    /// retained process image immediately before constructing the signal.
    pub fn take_actions(&self) -> Vec<GuardedAction> {
        // Drain before consuming state: a later publication keeps its wake.
        self.shared.drain_wake();
        let mut state = self.shared.lock();
        state.prune();
        state.bytes = 0;
        std::mem::take(&mut state.actions)
            .into_iter()
            .filter(|delivery| state.current(&delivery.route))
            .collect()
    }

    /// Only allocation failure needs a polling fallback while a watch stands.
    /// A normal idle backend has no periodic wake.
    pub fn wait_duration(&self) -> Option<Duration> {
        (self.shared.wake.is_none()
            && (self.shared.ended.load(Ordering::Acquire)
                || self
                    .subscription
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .as_ref()
                    .is_some_and(|subscription| !subscription.finished.load(Ordering::Acquire))))
        .then_some(Duration::from_millis(50))
    }

    pub fn wake_fd(&self) -> Option<BorrowedFd<'_>> {
        self.shared.wake.as_ref().map(AsFd::as_fd)
    }

    /// Drain after take_actions when woken. A terminal notice never withdraws
    /// committed notifications and never schedules an automatic reconnect.
    pub fn take_watch_ended(&self) -> bool {
        self.shared.ended.swap(false, Ordering::AcqRel)
    }
}

impl Backend for NativeBackend {
    fn execute(
        &self,
        route: &Route,
        operation: Operation,
        cancellation: &Cancellation,
    ) -> std::result::Result<(), BackendError> {
        if cancellation.is_cancelled() || !route.is_live() {
            return Err(BackendError::Failed);
        }
        self.shared
            .lock()
            .admit(route)
            .map_err(|_| BackendError::Failed)?;
        let is_add = matches!(&operation, Operation::Add(_));
        let operation = match operation {
            Operation::Add(notification) => wire::Operation::Add {
                route: identity(route),
                notification,
            },
            Operation::Remove(id) => wire::Operation::Remove {
                route: identity(route),
                id,
            },
        };
        let bytes = Request::new(operation)
            .encode()
            .map_err(|_| BackendError::Failed)?;
        let answer = self
            .transport
            .call(
                &bytes,
                None,
                Some(route.caller()),
                crate::portal::PORTAL_TRANSPORT_TIMEOUT,
                cancellation.flag(),
            )
            .map_err(|_| BackendError::Failed)?;
        match Reply::decode(&answer, 0)
            .map_err(|_| BackendError::Failed)?
            .result
        {
            Outcome::Denied => Err(BackendError::Denied),
            Outcome::Failed => Err(BackendError::Failed),
            Outcome::Applied => {
                // Posting has already committed; later cancellation does not
                // roll it back. A dead route needs no new subscription.
                if is_add && route.is_live() && !cancellation.is_cancelled() {
                    self.start_watch(route.service_instance());
                }
                Ok(())
            }
        }
    }
}

fn identity(route: &Route) -> RouteIdentity {
    let caller = route.caller();
    RouteIdentity {
        service_instance: route.service_instance().into(),
        sender: route.sender().into(),
        caller: ProcessReference {
            pid: caller.pid,
            start_ticks: caller.start_ticks,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Caller, Owner};
    use super::*;
    use crate::notification_portal::{self as parser, Notification};
    use seeddesk_core::dbus::{Message, Value};
    use serde_json::json;

    #[derive(Default)]
    struct FakeTransport {
        calls: Mutex<Vec<Request>>,
        replies: Mutex<VecDeque<Result<Vec<u8>>>>,
        cancel_on_call: AtomicBool,
        watch_calls: Mutex<Vec<Request>>,
        watch_frames: Mutex<Vec<Vec<u8>>>,
        image_changed: Arc<AtomicBool>,
        queries: Mutex<Vec<(String, DelegatedProcessIdentity)>>,
        query_denied: AtomicBool,
    }

    struct FakeGuard(Arc<AtomicBool>);
    impl RecipientGuard for FakeGuard {
        fn ensure_consistent(&self) -> Result<()> {
            ensure!(!self.0.load(Ordering::Acquire), "recipient image changed");
            Ok(())
        }
    }

    impl Transport for FakeTransport {
        fn pin_recipient(&self, _: ProcessReference) -> Result<Box<dyn RecipientGuard>> {
            Ok(Box::new(FakeGuard(self.image_changed.clone())))
        }
        fn call(
            &self,
            bytes: &[u8],
            descriptor: Option<&OwnedFd>,
            process: Option<DelegatedProcessIdentity>,
            timeout: Duration,
            cancelled: &AtomicBool,
        ) -> Result<Vec<u8>> {
            assert!(descriptor.is_none());
            assert_eq!(timeout, crate::portal::PORTAL_TRANSPORT_TIMEOUT);
            assert!(!cancelled.load(Ordering::Acquire));
            if let Ok(Some(operation)) = application_activation::decode_bound_request(bytes, false)
            {
                self.queries
                    .lock()
                    .unwrap()
                    .push((operation, process.unwrap()));
                return application_activation::encode_reply(&application_activation::Reply::new(
                    !self.query_denied.load(Ordering::Acquire),
                ));
            }
            let request = Request::decode(bytes, 0)?;
            let route = match &request.operation {
                wire::Operation::Add { route, .. } | wire::Operation::Remove { route, .. } => route,
                _ => panic!("operation delegated a watch"),
            };
            assert_eq!(
                process,
                Some(DelegatedProcessIdentity {
                    pid: route.caller.pid,
                    start_ticks: route.caller.start_ticks
                })
            );
            self.calls.lock().unwrap().push(request);
            if self.cancel_on_call.load(Ordering::Acquire) {
                cancelled.store(true, Ordering::Release);
            }
            self.replies
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| Reply::new(Outcome::Applied).encode())
        }

        fn watch(
            &self,
            body: &[u8],
            process: Option<DelegatedProcessIdentity>,
            cancelled: &AtomicBool,
            receive: &mut dyn FnMut(Vec<u8>) -> Result<()>,
        ) -> Result<()> {
            assert_eq!(process, None);
            assert!(!cancelled.load(Ordering::Acquire));
            let request = Request::decode(body, 0)?;
            assert!(matches!(request.operation, wire::Operation::Watch { .. }));
            self.watch_calls.lock().unwrap().push(request);
            for frame in std::mem::take(&mut *self.watch_frames.lock().unwrap()) {
                receive(frame)?;
            }
            Ok(())
        }
    }

    fn fixture() -> (NativeBackend, Arc<FakeTransport>) {
        let transport = Arc::new(FakeTransport::default());
        let mut backend = NativeBackend::with_transport(transport.clone());
        // Admission, receiver, terminal notices and ownership are the production
        // paths. Only starting a system thread is replaced by explicit steps.
        backend.controlled = true;
        (backend, transport)
    }

    fn route(sender: &str) -> Route {
        Route {
            owner: Arc::new(Owner {
                sender: sender.into(),
                caller: Caller {
                    pid: 71,
                    start_ticks: 140,
                },
                cancelled: Cancellation::default(),
            }),
            bus: Cancellation::default(),
            service_instance: "0123456789abcdef0123456789abcdef".into(),
        }
    }

    fn notice() -> Notification {
        parser::parse_add(
            &Message::call("test", parser::PATH, parser::INTERFACE, "AddNotification").with_body(
                vec![
                    Value::Str("opaque/id".into()),
                    Value::Array {
                        element: "{sv}".into(),
                        items: vec![],
                    },
                ],
            ),
            0,
        )
        .unwrap()
    }

    fn add(backend: &NativeBackend, route: &Route) -> std::result::Result<(), BackendError> {
        backend.execute(route, Operation::Add(notice()), &route.owner.cancelled)
    }

    fn frame(route: &Route, target: Option<Value>) -> WatchFrame {
        let target = target
            .map(|value| seeddesk_core::dbus::owned_value::OwnedValue::from_value(&value).unwrap());
        WatchFrame::Action {
            dispatch: uuid::Uuid::new_v4().simple().to_string(),
            route: identity(route),
            id: "opaque/id".into(),
            action: serde_json::from_value(json!({"name":"selected","target":target})).unwrap(),
        }
    }

    fn ready(route: &Route) -> WatchFrame {
        WatchFrame::Ready {
            service_instance: route.service_instance().into(),
        }
    }

    fn deliver(backend: &NativeBackend, frame: WatchFrame) -> Result<()> {
        let mut slot = backend.subscription.lock().unwrap();
        let subscription = slot.as_mut().expect("applied Add started a watch");
        let result = subscription.task.as_mut().unwrap().receiver.receive(
            frame.encode()?,
            backend.transport.as_ref(),
            &subscription.stop,
        );
        if result.is_err() {
            drop(subscription.task.take());
        }
        result
    }

    fn run_watch(backend: &NativeBackend) {
        let task = backend
            .subscription
            .lock()
            .unwrap()
            .as_mut()
            .unwrap()
            .task
            .take()
            .unwrap();
        task.run(backend.transport.as_ref());
    }

    #[test]
    fn notification_native_operations_replies_and_watch_lifecycle() {
        // Exact birth delegation without fds or target changes.
        let (backend, transport) = fixture();
        let route = route(":1.7");
        let mut data = serde_json::to_value(notice()).unwrap();
        data["actions"]["default_action"] = json!({"name":"default","target":{"Array":["u",[]]}});
        let notification: Notification = serde_json::from_value(data).unwrap();
        assert_eq!(
            backend.execute(
                &route,
                Operation::Add(notification.clone()),
                &route.owner.cancelled
            ),
            Ok(())
        );
        assert_eq!(
            backend.execute(&route, Operation::Remove("".into()), &route.owner.cancelled),
            Ok(())
        );
        let calls = transport.calls.lock().unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(
            calls[0].operation,
            wire::Operation::Add {
                route: identity(&route),
                notification
            }
        );
        assert_eq!(
            calls[1].operation,
            wire::Operation::Remove {
                route: identity(&route),
                id: "".into()
            }
        );
        drop(calls);

        let (backend, transport) = fixture();
        let route = super::tests::route(":1.7");
        for (reply, expected) in [
            (
                Reply::new(Outcome::Denied).encode(),
                Err(BackendError::Denied),
            ),
            (
                Reply::new(Outcome::Failed).encode(),
                Err(BackendError::Failed),
            ),
            (
                Ok(br#"{"version":1,"result":"failed","detail":"private"}"#.to_vec()),
                Err(BackendError::Failed),
            ),
            (
                Ok(vec![
                    b' ';
                    seeddesk_core::desktop_protocol::MAX_DESKTOP_SERVICE_MESSAGE_BYTES
                        + 1
                ]),
                Err(BackendError::Failed),
            ),
            (
                Err(anyhow::anyhow!("private transport error")),
                Err(BackendError::Failed),
            ),
        ] {
            transport.replies.lock().unwrap().push_back(reply);
            assert_eq!(add(&backend, &route), expected);
            assert!(backend.subscription.lock().unwrap().is_none());
        }
        route.owner.cancelled.cancel();
        assert_eq!(add(&backend, &route), Err(BackendError::Failed));
        assert_eq!(transport.calls.lock().unwrap().len(), 5);

        let (backend, transport) = fixture();
        let route = super::tests::route(":1.8");
        transport.cancel_on_call.store(true, Ordering::Release);
        assert_eq!(add(&backend, &route), Ok(()));
        assert!(route.owner.cancelled.is_cancelled());
        assert!(backend.subscription.lock().unwrap().is_none());
        assert_eq!(transport.calls.lock().unwrap().len(), 1);

        // Watch is lazy, unique, nondelegated, and restarts only on Add.
        let (backend, transport) = fixture();
        let route = super::tests::route(":1.7");
        assert!(backend.subscription.lock().unwrap().is_none());
        assert!(backend.take_actions().is_empty());
        assert!(!backend.take_watch_ended());
        assert_eq!(
            backend.execute(
                &route,
                Operation::Remove("id".into()),
                &route.owner.cancelled
            ),
            Ok(())
        );
        assert!(backend.subscription.lock().unwrap().is_none());
        assert_eq!(add(&backend, &route), Ok(()));
        let finished_ptr = |b: &NativeBackend| {
            b.subscription
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .finished
                .clone()
        };
        let first = finished_ptr(&backend);
        assert_eq!(add(&backend, &route), Ok(()));
        assert!(Arc::ptr_eq(&first, &finished_ptr(&backend)));
        transport
            .watch_frames
            .lock()
            .unwrap()
            .push(ready(&route).encode().unwrap());
        run_watch(&backend);
        assert!(first.load(Ordering::Acquire));
        assert!(backend.take_watch_ended());
        assert!(!backend.take_watch_ended());
        assert!(backend.take_actions().is_empty());
        assert_eq!(transport.watch_calls.lock().unwrap().len(), 1);
        assert_eq!(
            backend.execute(
                &route,
                Operation::Remove("id".into()),
                &route.owner.cancelled
            ),
            Ok(())
        );
        assert!(Arc::ptr_eq(&first, &finished_ptr(&backend)));
        assert_eq!(add(&backend, &route), Ok(()));
        assert!(!Arc::ptr_eq(&first, &finished_ptr(&backend)));
        assert_eq!(transport.watch_calls.lock().unwrap().len(), 1);
        transport
            .watch_frames
            .lock()
            .unwrap()
            .push(b"invalid frame".to_vec());
        run_watch(&backend);
        assert!(backend.take_watch_ended());
        assert_eq!(transport.watch_calls.lock().unwrap().len(), 2);
        assert!(backend.take_actions().is_empty());
    }

    #[test]
    fn notification_native_actions_greetings_wake_and_image_guards() {
        // Actions require Ready, exact live routes, and dequeue fencing.
        let (backend, _) = fixture();
        let route = route(":1.7");
        assert_eq!(add(&backend, &route), Ok(()));
        assert!(deliver(&backend, frame(&route, None)).is_err());
        assert!(backend.take_watch_ended());
        assert_eq!(add(&backend, &route), Ok(()));
        deliver(&backend, ready(&route)).unwrap();
        let valid = frame(
            &route,
            Some(Value::Array {
                element: "u".into(),
                items: vec![],
            }),
        );
        for mutate in 0..3 {
            let mut stale = valid.clone();
            let WatchFrame::Action { route: claim, .. } = &mut stale else {
                unreachable!()
            };
            match mutate {
                0 => claim.caller.start_ticks += 1,
                1 => claim.caller.pid += 1,
                _ => claim.sender = ":1.99".into(),
            }
            deliver(&backend, stale).unwrap();
        }
        assert!(backend.take_actions().is_empty());
        deliver(&backend, valid.clone()).unwrap();
        let deliveries = backend.take_actions();
        assert_eq!(deliveries.len(), 1);
        assert!(Arc::ptr_eq(&deliveries[0].route.owner, &route.owner));
        let WatchFrame::Action { id, action, .. } = valid.clone() else {
            unreachable!()
        };
        assert_eq!((&deliveries[0].id, &deliveries[0].action), (&id, &action));
        deliver(&backend, valid.clone()).unwrap();
        route.owner.cancelled.cancel();
        assert!(backend.take_actions().is_empty());
        deliver(&backend, valid).unwrap();
        assert!(backend.take_actions().is_empty());
        let replacement = super::tests::route(":1.7");
        assert_eq!(add(&backend, &replacement), Ok(()));
        deliver(&backend, frame(&replacement, None)).unwrap();
        replacement.bus.cancel();
        assert!(backend.take_actions().is_empty());

        // Foreign greetings and mismatched action service_instance end watch without retargeting.
        let (backend, transport) = fixture();
        let route = super::tests::route(":1.7");
        assert_eq!(add(&backend, &route), Ok(()));
        assert!(deliver(
            &backend,
            WatchFrame::Ready {
                service_instance: "ffffffffffffffffffffffffffffffff".into()
            }
        )
        .is_err());
        assert!(backend.take_watch_ended());
        assert_eq!(add(&backend, &route), Ok(()));
        deliver(&backend, ready(&route)).unwrap();
        let owner = backend.shared.lock().routes[route.sender()].owner.clone();
        deliver(&backend, ready(&route)).unwrap();
        assert!(!backend.take_watch_ended());
        assert!(Arc::ptr_eq(
            &owner,
            &backend.shared.lock().routes[route.sender()].owner
        ));
        deliver(&backend, frame(&route, None)).unwrap();
        assert_eq!(backend.take_actions().len(), 1);
        let mut wrong = frame(&route, None);
        let WatchFrame::Action { route: claim, .. } = &mut wrong else {
            unreachable!()
        };
        claim.service_instance = "ffffffffffffffffffffffffffffffff".into();
        assert!(deliver(&backend, wrong).is_err());
        assert!(backend.take_actions().is_empty());
        assert!(backend.take_watch_ended());
        assert_eq!(transport.calls.lock().unwrap().len(), 2);

        let readable =
            |b: &NativeBackend| b.wake_fd().is_some_and(crate::test_dbus::poll_fd_readable);
        let (backend, _) = fixture();
        let route = super::tests::route(":1.7");
        assert_eq!(add(&backend, &route), Ok(()));
        let has_wake = backend.wake_fd().is_some();
        assert!(!readable(&backend));
        deliver(&backend, ready(&route)).unwrap();
        deliver(&backend, frame(&route, None)).unwrap();
        assert_eq!(readable(&backend), has_wake);
        assert_eq!(backend.take_actions().len(), 1);
        assert!(!readable(&backend));
        drop(
            backend
                .subscription
                .lock()
                .unwrap()
                .as_mut()
                .unwrap()
                .task
                .take(),
        );
        assert_eq!(readable(&backend), has_wake);
        assert!(backend.take_actions().is_empty());
        assert!(backend.take_watch_ended());
        assert!(!readable(&backend));

        // Admission query and final image guard precede target delivery.
        let (backend, transport) = fixture();
        let route = super::tests::route(":1.7");
        add(&backend, &route).unwrap();
        deliver(&backend, ready(&route)).unwrap();
        transport.query_denied.store(true, Ordering::Release);
        deliver(
            &backend,
            frame(&route, Some(Value::Str("private target".into()))),
        )
        .unwrap();
        assert!(backend.take_actions().is_empty());
        transport.query_denied.store(false, Ordering::Release);
        transport.image_changed.store(true, Ordering::Release);
        deliver(&backend, frame(&route, None)).unwrap();
        assert!(backend.take_actions().is_empty());
        transport.image_changed.store(false, Ordering::Release);
        deliver(&backend, frame(&route, None)).unwrap();
        let action = backend.take_actions().pop().unwrap();
        transport.image_changed.store(true, Ordering::Release);
        let service = super::super::Service::with_backend(Arc::new(NativeBackend::with_transport(
            Arc::new(FakeTransport::default()),
        )));
        assert!(action.emit(&service).is_err());
        let queries = transport.queries.lock().unwrap();
        assert_eq!(queries.len(), 3);
        assert!(queries.iter().all(|(_, process)| {
            process.pid == route.caller().pid && process.start_ticks == route.caller().start_ticks
        }));
    }

    #[test]
    fn notification_native_bounds_route_capacity_and_cleanup() {
        // Action count and byte bounds preserve order and terminate watch on overflow.
        let (backend, _) = fixture();
        let route = route(":1.7");
        assert_eq!(add(&backend, &route), Ok(()));
        deliver(&backend, ready(&route)).unwrap();
        for value in 0..MAX_ACTIONS {
            deliver(&backend, frame(&route, Some(Value::Uint32(value as u32)))).unwrap();
        }
        assert!(deliver(&backend, frame(&route, None)).is_err());
        assert!(backend.take_watch_ended());
        let actions = backend.take_actions();
        assert_eq!(actions.len(), MAX_ACTIONS);
        for (index, delivery) in actions.into_iter().enumerate() {
            assert_eq!(
                delivery.action.target().unwrap().to_value().unwrap(),
                Value::Uint32(index as u32)
            );
        }
        assert_eq!(add(&backend, &route), Ok(()));
        deliver(&backend, ready(&route)).unwrap();
        let large = frame(&route, Some(Value::Str("a".repeat(15_000))));
        for _ in 0..17 {
            deliver(&backend, large.clone()).unwrap();
        }
        assert!(deliver(&backend, large).is_err());
        let state = backend.shared.lock();
        assert_eq!(state.actions.len(), 17);
        assert!(state.bytes <= MAX_ACTION_BYTES);
        drop(state);
        assert!(backend.take_watch_ended());
        assert_eq!(backend.take_actions().len(), 17);
        assert_eq!(backend.shared.lock().bytes, 0);

        // Route capacity reclaims dead owners without allowing adapter/service_instance changes.
        let (backend, transport) = fixture();
        let routes: Vec<_> = (0..MAX_ROUTES)
            .map(|i| super::tests::route(&format!(":1.{i}")))
            .collect();
        for route in &routes {
            assert_eq!(
                backend.execute(
                    route,
                    Operation::Remove("id".into()),
                    &route.owner.cancelled
                ),
                Ok(())
            );
        }
        let extra = super::tests::route(":1.99");
        assert_eq!(add(&backend, &extra), Err(BackendError::Failed));
        assert_eq!(transport.calls.lock().unwrap().len(), MAX_ROUTES);
        assert_eq!(
            add(&backend, &super::tests::route(routes[0].sender())),
            Err(BackendError::Failed)
        );
        routes[0].owner.cancelled.cancel();
        assert_eq!(add(&backend, &extra), Ok(()));
        assert_eq!(backend.shared.lock().routes.len(), MAX_ROUTES);
        for route in routes {
            route.bus.cancel();
        }
        extra.bus.cancel();
        let mut foreign = super::tests::route(":1.100");
        foreign.service_instance = "ffffffffffffffffffffffffffffffff".into();
        assert_eq!(add(&backend, &foreign), Err(BackendError::Failed));
        assert_eq!(transport.calls.lock().unwrap().len(), MAX_ROUTES + 1);

        let (backend, _) = fixture();
        let route = super::tests::route(":1.7");
        assert_eq!(add(&backend, &route), Ok(()));
        let slot = backend.subscription.lock().unwrap();
        let stop = slot.as_ref().unwrap().stop.clone();
        let finished = slot.as_ref().unwrap().finished.clone();
        let shared = Arc::downgrade(&backend.shared);
        drop(slot);
        drop(backend);
        assert!(stop.load(Ordering::Acquire));
        assert!(finished.load(Ordering::Acquire));
        assert!(shared.upgrade().is_none());
        let joined = Arc::new(AtomicBool::new(false));
        let completion = joined.clone();
        let worker = thread::spawn(move || completion.store(true, Ordering::Release));
        drop(Subscription {
            stop: stop.clone(),
            finished,
            worker: Some(worker),
            task: None,
        });
        assert!(joined.load(Ordering::Acquire));
        assert!(stop.load(Ordering::Acquire));
    }
}
