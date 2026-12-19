//! Notification portal v1 wire adapter for one authenticated private bus.
//!
//! The parent supplies native authorization, policy and notification lifetime.
//! This adapter owns only ordered work and bounded delivery. Losing a sender or
//! bus cancels unfinished work; it never withdraws an already posted notice.

use std::{
    collections::{BTreeMap, VecDeque},
    os::fd::{AsFd, BorrowedFd},
    panic::{catch_unwind, AssertUnwindSafe},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Condvar, Mutex, MutexGuard,
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use anyhow::{ensure, Result};
use seeddesk_core::dbus::{Message, MessageKind, Value, PROPERTIES_INTERFACE};

use crate::notification_portal::{self as parser, Action, Notification};

pub mod native;

pub const INTERFACE: &str = parser::INTERFACE;
pub const INTROSPECTION: &str = parser::INTROSPECTION;
/// Includes queued calls, the executing call and completed replies not polled.
pub const MAX_OUTSTANDING: usize = 8;
/// Live sender routes are bounded independently of notification storage.
pub const MAX_ROUTES: usize = 32;
const PENDING_POLL: Duration = Duration::from_millis(10);
const INVALID_ARGUMENT: &str = "org.freedesktop.portal.Error.InvalidArgument";
const NOT_ALLOWED: &str = "org.freedesktop.portal.Error.NotAllowed";
const FAILED: &str = "org.freedesktop.DBus.Error.Failed";
const LIMITS_EXCEEDED: &str = "org.freedesktop.DBus.Error.LimitsExceeded";
const UNKNOWN_METHOD: &str = "org.freedesktop.DBus.Error.UnknownMethod";

/// Supplied by the parent from the bus daemon's kernel-authenticated original
/// caller. It is never read from notification properties or an app ID argument.
pub type Caller = seeddesk_core::service_principal::DelegatedProcessIdentity;

/// One sender's cancellation fence. Native operations must observe this before
/// committing and bound every wait, including cancellation and shutdown.
#[derive(Clone, Default)]
pub struct Cancellation(Arc<AtomicBool>);

impl Cancellation {
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }

    pub fn flag(&self) -> &AtomicBool {
        &self.0
    }

    fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }
}

struct Owner {
    sender: String,
    caller: Caller,
    cancelled: Cancellation,
}

/// A live route minted by this adapter. Cloning keeps the exact original owner
/// and bus incarnation; neither a string match nor a restored record can mint
/// a replacement. The parent may retain it for authorized native action events.
#[derive(Clone)]
pub struct Route {
    owner: Arc<Owner>,
    bus: Cancellation,
    service_instance: Arc<str>,
}

impl Route {
    pub fn sender(&self) -> &str {
        &self.owner.sender
    }

    pub fn caller(&self) -> Caller {
        self.owner.caller
    }

    /// Canonical UUID32 minted once per Service. This identifies an adapter
    /// incarnation, not an authenticated helper or application principal.
    pub fn service_instance(&self) -> &str {
        &self.service_instance
    }

    pub fn is_live(&self) -> bool {
        !self.bus.is_cancelled() && !self.owner.cancelled.is_cancelled()
    }
}

pub enum Operation {
    Add(Notification),
    Remove(String),
}

/// Fixed errors carry no presentation, action target or native error text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackendError {
    Denied,
    Failed,
}

/// Parent owns native auth and notification lifetime; calls run on one owned serial worker (never
/// the dispatch thread), and post-Add cancellation must not remove a committed post.
/// Implementations must bound waits, honor the cancellation fence, and never call back into
/// Service.
pub trait Backend: Send + Sync + 'static {
    fn execute(
        &self,
        route: &Route,
        operation: Operation,
        cancellation: &Cancellation,
    ) -> std::result::Result<(), BackendError>;
}

/// Only the tiny reply header crosses the worker boundary. In particular,
/// this never clones the original body, icon, unknown properties or FD table.
struct ReplyHeader {
    serial: u32,
    expects_reply: bool,
}

struct Work {
    route: Route,
    header: ReplyHeader,
    operation: Operation,
    permit: super::CounterPermit,
}

struct Answer {
    route: Route,
    header: ReplyHeader,
    result: std::result::Result<(), BackendError>,
    _permit: super::CounterPermit,
}

#[derive(Default)]
struct Queue {
    work: VecDeque<Work>,
    answers: VecDeque<Answer>,
    stopping: bool,
}

#[derive(Default)]
struct Shared {
    queue: Mutex<Queue>,
    ready: Condvar,
    wake: Option<seeddesk_wait::Wake>,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(|error| error.into_inner())
    }

    fn complete(&self, answer: Answer) {
        let mut queue = self.lock();
        if !queue.stopping && answer.route.is_live() {
            // The permit stays with the answer until poll consumes it, so this
            // queue and the work queue together cannot exceed the admission cap.
            queue.answers.push_back(answer);
            if let Some(wake) = &self.wake {
                let _ = wake.wake();
            }
        }
    }
}

fn execute(backend: &dyn Backend, work: Work) -> Answer {
    let Work {
        route,
        header,
        operation,
        permit,
    } = work;
    let result = if route.is_live() {
        catch_unwind(AssertUnwindSafe(|| {
            backend.execute(&route, operation, &route.owner.cancelled)
        }))
        .unwrap_or(Err(BackendError::Failed))
    } else {
        // The result is discarded by the route fence, not sent as a reply.
        Err(BackendError::Failed)
    };
    Answer {
        route,
        header,
        result,
        _permit: permit,
    }
}

/// One instance per bus connection. Its sole worker is started only on the
/// first admitted method, and is cancelled and joined when the adapter drops.
pub struct Service {
    backend: Arc<dyn Backend>,
    shared: Arc<Shared>,
    bus: Cancellation,
    service_instance: Arc<str>,
    owners: BTreeMap<String, Route>,
    outstanding: Arc<AtomicUsize>,
    worker: Option<JoinHandle<()>>,
    #[cfg(any(test, feature = "test-support"))]
    controlled: bool,
}

impl Service {
    pub fn with_backend(backend: Arc<dyn Backend>) -> Self {
        Self::with_instance(backend, uuid::Uuid::new_v4().simple().to_string())
    }

    fn with_instance(backend: Arc<dyn Backend>, service_instance: String) -> Self {
        Self {
            backend,
            shared: Arc::new(Shared {
                wake: seeddesk_wait::Wake::new().ok(),
                ..Shared::default()
            }),
            bus: Cancellation::default(),
            service_instance: service_instance.into(),
            owners: BTreeMap::new(),
            outstanding: Arc::new(AtomicUsize::new(0)),
            worker: None,
            #[cfg(any(test, feature = "test-support"))]
            controlled: false,
        }
    }

    /// Deterministic executor for parent-native component fixtures. Each
    /// run_next receipt executes exactly one queued operation synchronously,
    /// using the same backend and completion path as the production worker.
    #[cfg(any(test, feature = "test-support"))]
    pub fn with_controlled_backend(backend: Arc<dyn Backend>) -> Self {
        let mut service = Self::with_instance(backend, "00000000000000000000000000000001".into());
        service.controlled = true;
        service
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn run_next(&self) -> bool {
        let work = self.shared.lock().work.pop_front();
        if let Some(work) = work {
            self.shared.complete(execute(self.backend.as_ref(), work));
            true
        } else {
            false
        }
    }

    fn start_worker(&mut self) -> std::io::Result<()> {
        #[cfg(any(test, feature = "test-support"))]
        if self.controlled {
            return Ok(());
        }
        if self.worker.is_none() {
            let shared = self.shared.clone();
            let backend = self.backend.clone();
            self.worker = Some(
                thread::Builder::new()
                    .name("notification-portal".into())
                    .spawn(move || loop {
                        let work = {
                            let mut queue = shared.lock();
                            while queue.work.is_empty() && !queue.stopping {
                                queue = shared
                                    .ready
                                    .wait(queue)
                                    .unwrap_or_else(|error| error.into_inner());
                            }
                            if queue.stopping {
                                break;
                            }
                            queue.work.pop_front().expect("nonempty serial queue")
                        };
                        shared.complete(execute(backend.as_ref(), work));
                    })?,
            );
        }
        Ok(())
    }

    /// The parent must pass the actual attached FD count, including descriptors
    /// not referenced by the body. None leaves unrelated interfaces to the
    /// parent's dispatcher; an empty vector means an admitted asynchronous call.
    pub fn handle_from(
        &mut self,
        call: &Message,
        caller: Option<Caller>,
        attached_fd_count: usize,
    ) -> Option<Vec<Message>> {
        if call.kind != MessageKind::MethodCall || call.path.as_deref() != Some(parser::PATH) {
            return None;
        }
        if call.interface.as_deref() == Some(PROPERTIES_INTERFACE)
            && matches!(call.member.as_deref(), Some("Get" | "GetAll"))
            && call.body.first().and_then(Value::as_str) == Some(INTERFACE)
        {
            return Some(self.properties(call, attached_fd_count));
        }
        if call.interface.as_deref() != Some(INTERFACE) {
            return None;
        }
        if !matches!(
            call.member.as_deref(),
            Some("AddNotification" | "RemoveNotification")
        ) {
            return Some(error(call, UNKNOWN_METHOD, "Unknown notification method."));
        }
        let Some(caller) = caller.filter(|birth| birth.pid != 0 && birth.start_ticks != 0) else {
            return Some(error(
                call,
                NOT_ALLOWED,
                "The notification caller is unavailable.",
            ));
        };
        let Some(sender) = call.sender.as_deref().filter(|sender| unique_name(sender)) else {
            return Some(error(
                call,
                NOT_ALLOWED,
                "The notification caller is unavailable.",
            ));
        };
        if self.bus.is_cancelled() {
            return Some(error(
                call,
                FAILED,
                "The notification service is disconnected.",
            ));
        }
        if self
            .owners
            .get(sender)
            .is_some_and(|route| route.caller() != caller || !route.is_live())
        {
            return Some(error(
                call,
                NOT_ALLOWED,
                "The notification caller has changed.",
            ));
        }
        if call.serial == 0 {
            return Some(error(
                call,
                INVALID_ARGUMENT,
                "Invalid notification method.",
            ));
        }
        let Some(permit) = super::CounterPermit::acquire(&self.outstanding, MAX_OUTSTANDING) else {
            return Some(error(
                call,
                LIMITS_EXCEEDED,
                "Too many notification calls are pending.",
            ));
        };
        let operation = match call.member.as_deref() {
            Some("AddNotification") => {
                parser::parse_add(call, attached_fd_count).map(Operation::Add)
            }
            _ => parser::parse_remove(call, attached_fd_count).map(Operation::Remove),
        };
        let Ok(operation) = operation else {
            return Some(error(
                call,
                INVALID_ARGUMENT,
                "Invalid notification arguments.",
            ));
        };
        if !self.owners.contains_key(sender) && self.owners.len() >= MAX_ROUTES {
            return Some(error(
                call,
                LIMITS_EXCEEDED,
                "Too many notification callers are connected.",
            ));
        }
        // Admission does not block the bus dispatch loop behind a worker.
        let shared = self.shared.clone();
        let Ok(mut queue) = shared.queue.try_lock() else {
            return Some(error(
                call,
                LIMITS_EXCEEDED,
                "The notification queue is busy.",
            ));
        };
        // Hold the tiny queue lock through first-worker creation so its first
        // receive cannot race this admission and spuriously refuse the call.
        if self.start_worker().is_err() {
            return Some(error(
                call,
                FAILED,
                "The notification worker could not start.",
            ));
        }
        let route = self
            .owners
            .entry(sender.to_owned())
            .or_insert_with(|| Route {
                owner: Arc::new(Owner {
                    sender: sender.to_owned(),
                    caller,
                    cancelled: Cancellation::default(),
                }),
                bus: self.bus.clone(),
                service_instance: self.service_instance.clone(),
            });
        queue.work.push_back(Work {
            route: route.clone(),
            header: ReplyHeader {
                serial: call.serial,
                expects_reply: call.expects_reply(),
            },
            operation,
            permit,
        });
        self.shared.ready.notify_one();
        Some(Vec::new())
    }

    fn properties(&self, call: &Message, attached_fd_count: usize) -> Vec<Message> {
        if attached_fd_count != 0 {
            return error(
                call,
                INVALID_ARGUMENT,
                "Invalid notification property arguments.",
            );
        }
        let reply = crate::dbus_endpoint::answer_static_properties(
            call,
            &[("version", parser::version_property())],
            &crate::dbus_endpoint::StaticProperties::simple(
                "Unknown notification property.",
                INVALID_ARGUMENT,
                "Invalid notification property arguments.",
            ),
        );
        if call.expects_reply() {
            vec![reply]
        } else {
            Vec::new()
        }
    }

    /// Returned replies are fenced to the original bus and exact owner. The
    /// parent must flush them on that connection before dispatching its next
    /// sender-disconnect event, and discard them if the bus transport dies.
    pub fn poll(&mut self) -> Vec<Message> {
        if let Some(wake) = &self.shared.wake {
            // Drain before consuming answers so a concurrent completion cannot
            // have its wake removed after its answer was left for a later poll.
            let _ = wake.clear();
        }
        let answers = std::mem::take(&mut self.shared.lock().answers);
        answers
            .into_iter()
            .filter(|answer| answer.header.expects_reply && self.route_is_current(&answer.route))
            .map(|answer| {
                let mut header = Message::signal("", "", "");
                header.serial = answer.header.serial;
                header.sender = Some(answer.route.sender().to_owned());
                match answer.result {
                    Ok(()) => Message::reply_to(&header, Vec::new()),
                    Err(BackendError::Denied) => Message::error_to(
                        &header,
                        NOT_ALLOWED,
                        "This application cannot send notifications.",
                    ),
                    Err(BackendError::Failed) => {
                        Message::error_to(&header, FAILED, "The notification operation failed.")
                    }
                }
            })
            .collect()
    }

    pub fn wait_duration(&self) -> Option<Duration> {
        (!self.bus.is_cancelled() && self.outstanding.load(Ordering::Acquire) != 0)
            .then_some(PENDING_POLL)
    }

    /// Optional completion wake for the parent's bus wait. poll drains it;
    /// allocation failure leaves bounded pending-work polling available. Idle
    /// services never request a periodic wake, and this FD carries no content.
    pub fn wake_fd(&self) -> Option<BorrowedFd<'_>> {
        self.shared.wake.as_ref().map(AsFd::as_fd)
    }

    fn route_is_current(&self, route: &Route) -> bool {
        route.is_live()
            && Arc::ptr_eq(&route.bus.0, &self.bus.0)
            && self
                .owners
                .get(route.sender())
                .is_some_and(|current| Arc::ptr_eq(&current.owner, &route.owner))
    }

    /// Explicit native event input (not a D-Bus method); parent must first authorize notification
    /// revision, declared action, and live route.
    /// Enforces wire bounds and lifetime fencing only—never grants action authority or discovers
    /// recipients by name.
    pub fn emit_action(&self, route: &Route, id: &str, action: &Action) -> Result<Option<Message>> {
        if !self.route_is_current(route) {
            return Ok(None);
        }
        ensure!(
            id.len() <= parser::MAX_ID_BYTES && !id.contains('\0'),
            "invalid notification identifier"
        );
        let name = action.name();
        ensure!(
            !name.is_empty()
                && name.len() <= parser::MAX_ACTION_CHARS * 4
                && name.chars().count() <= parser::MAX_ACTION_CHARS
                && !name.chars().any(char::is_control),
            "invalid notification action"
        );
        ensure!(
            !name.starts_with("app."),
            "exported application actions require application activation"
        );
        let parameter = action
            .target()
            .map(|target| {
                target
                    .to_value()
                    .map(|value| Value::Variant(Box::new(value)))
            })
            .transpose()?
            .into_iter()
            .collect();
        let mut signal = Message::signal(parser::PATH, INTERFACE, "ActionInvoked");
        signal.destination = Some(route.sender().to_owned());
        signal.body = vec![
            Value::Str(id.to_owned()),
            Value::Str(name.to_owned()),
            Value::Array {
                element: "v".into(),
                items: parameter,
            },
        ];
        Ok(Some(signal))
    }

    pub fn sender_disconnected(&mut self, sender: &str) {
        if let Some(route) = self.owners.remove(sender) {
            route.owner.cancelled.cancel();
        }
        let mut queue = self.shared.lock();
        queue.work.retain(|work| work.route.is_live());
        queue.answers.retain(|answer| answer.route.is_live());
    }

    /// Cancels only unfinished calls and delivery. Native notification storage
    /// has its own lifetime; neither this callback nor Drop issues a Remove.
    pub fn disconnect(&mut self) {
        self.bus.cancel();
        for route in self.owners.values() {
            route.owner.cancelled.cancel();
        }
        self.owners.clear();
        let mut queue = self.shared.lock();
        queue.stopping = true;
        queue.work.clear();
        queue.answers.clear();
        self.shared.ready.notify_all();
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        self.disconnect();
        if let Some(worker) = self.worker.take() {
            // The Backend contract bounds native waits and cancellation. Every
            // helper is owned; no detached worker survives its bus service.
            let _ = worker.join();
        }
    }
}

fn error(call: &Message, name: &str, detail: &str) -> Vec<Message> {
    if call.expects_reply() {
        vec![Message::error_to(call, name, detail)]
    } else {
        Vec::new()
    }
}

fn unique_name(sender: &str) -> bool {
    crate::dbus_endpoint::dotted_unique_sender(sender, 255)
}

#[cfg(test)]
#[path = "notification_tests.rs"]
mod tests;
