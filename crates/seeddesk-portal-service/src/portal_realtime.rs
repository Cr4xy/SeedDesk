//! Realtime portal policy, independent of the holder's worker and sender resolver.
//!
//! The holder admits calls on its private bus, runs `Work::execute` off its
//! dispatch thread, and delivers answers through `Realtime::complete`. Only
//! the holder's authenticated, immutable principal adapter may resolve a PID;
//! this module never interprets a client PID as a host PID.

use std::{
    collections::BTreeMap,
    path::Path,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Weak,
    },
    time::Duration,
};

use crate::dbus::{Connection, Message, MessageKind, Value, PROPERTIES_INTERFACE};

pub const INTERFACE: &str = "org.freedesktop.portal.Realtime";
pub const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
pub const VERSION: u32 = 1;
pub const MAX_PENDING: usize = 16;
pub const MAX_PENDING_PER_SENDER: usize = 4;
const SYSTEM_BUS: &str = "/run/dbus/system_bus_socket";
const RTKIT: &str = "org.freedesktop.RealtimeKit1";
const RTKIT_PATH: &str = "/org/freedesktop/RealtimeKit1";
const INVALID_ARGS: &str = "org.freedesktop.DBus.Error.InvalidArgs";
const UNKNOWN_METHOD: &str = "org.freedesktop.DBus.Error.UnknownMethod";
const UNKNOWN_PROPERTY: &str = "org.freedesktop.DBus.Error.UnknownProperty";
const READ_ONLY: &str = "org.freedesktop.DBus.Error.PropertyReadOnly";
const NOT_ALLOWED: &str = "org.freedesktop.portal.Error.NotAllowed";
const UNAVAILABLE: &str = "org.freedesktop.portal.Error.Failed";
const BUSY: &str = "org.freedesktop.DBus.Error.LimitsExceeded";
const REPLY_WAIT: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("portal.realtime.rtkit_reply");

pub const INTROSPECTION: &str = r#"<interface name="org.freedesktop.portal.Realtime">
<method name="MakeThreadRealtimeWithPID"><arg name="process" type="t" direction="in"/><arg name="thread" type="t" direction="in"/><arg name="priority" type="u" direction="in"/></method>
<method name="MakeThreadHighPriorityWithPID"><arg name="process" type="t" direction="in"/><arg name="thread" type="t" direction="in"/><arg name="priority" type="i" direction="in"/></method>
<property name="MaxRealtimePriority" type="i" access="read"/>
<property name="MinNiceLevel" type="i" access="read"/>
<property name="RTTimeUSecMax" type="x" access="read"/>
<property name="version" type="u" access="read"/>
</interface>"#;

/// A token minted by the private bus/launch holder, never from request fields.
/// Retain its immutable kernel PID, UID, process birth and launch membership.
pub trait Principal: Send {
    fn unique_sender(&self) -> &str;
}

/// Map NSpid in the authenticated sender's namespace, authorize against its launch, and prove
/// /proc/<process>/task/<thread> membership and both birth IDs.
/// An ambiguous namespace is a refusal, never a host PID fallback; not a general process lookup
/// API.
pub trait Authority<P: Principal> {
    type Thread;

    fn validate_sender(&self, principal: &P) -> Result<(), Failure>;
    fn resolve_thread(
        &self,
        principal: &P,
        namespace_process: u64,
        namespace_thread: u64,
    ) -> Result<Self::Thread, Failure>;
    fn host_ids(&self, thread: &Self::Thread) -> (u32, u32);
    fn validate_thread(&self, principal: &P, thread: &Self::Thread) -> Result<(), Failure>;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure {
    name: &'static str,
    detail: String,
}

impl Failure {
    fn new(name: &'static str, detail: impl Into<String>) -> Self {
        Self {
            name,
            detail: detail.into(),
        }
    }

    pub fn not_allowed(detail: impl Into<String>) -> Self {
        Self::new(NOT_ALLOWED, detail)
    }

    pub fn unavailable(detail: impl Into<String>) -> Self {
        Self::new(UNAVAILABLE, detail)
    }

    fn reply(&self, call: &Message) -> Message {
        Message::error_to(call, self.name, &self.detail)
    }
}

/// Return the raw correlated reply, including D-Bus errors. Call `authorize`
/// after connecting and immediately before sending, and while waiting. The
/// transport is invoked only on a holder-owned worker, never a UI thread.
pub trait RtkitTransport {
    fn call(
        &mut self,
        request: Message,
        authorize: &mut dyn FnMut() -> Result<(), Failure>,
    ) -> Result<Message, Failure>;
}

/// Connect only to the existing system RTKit service. There is no scheduler,
/// helper process, user-bus proxy or substitute privileged provider here.
pub struct SystemRtkitTransport;

impl RtkitTransport for SystemRtkitTransport {
    fn call(
        &mut self,
        request: Message,
        authorize: &mut dyn FnMut() -> Result<(), Failure>,
    ) -> Result<Message, Failure> {
        if !rtkit_request(&request) {
            return Err(Failure::unavailable(
                "The realtime service request is invalid.",
            ));
        }
        authorize()?;
        // SAFETY: getuid takes no pointers and has no failure mode.
        let uid = unsafe { libc::getuid() };
        let mut bus = seeddesk_core::socket_end::EndOnDrop::new(
            Connection::open(Path::new(SYSTEM_BUS), uid)
                .map_err(|_| Failure::unavailable("The system message bus is unavailable."))?,
        );
        authorize()?;
        let serial = bus
            .send(request)
            .map_err(|_| Failure::unavailable("The realtime service request could not be sent."))?;
        let deadline = REPLY_WAIT.deadline(Duration::from_secs(5));
        loop {
            authorize()?;
            bus.flush()
                .map_err(|_| Failure::unavailable("The realtime service connection ended."))?;
            let messages = bus
                .receive()
                .map_err(|_| Failure::unavailable("The realtime service connection ended."))?;
            for reply in messages {
                if reply.reply_serial == Some(serial) {
                    return Ok(reply);
                }
            }
            if bus.is_closed() || REPLY_WAIT.expired(deadline) {
                return Err(Failure::unavailable("The realtime service did not answer."));
            }
            bus.wait(Some(
                REPLY_WAIT
                    .remaining(deadline)
                    .min(Duration::from_millis(50)),
            ));
        }
    }
}

fn rtkit_request(request: &Message) -> bool {
    request.kind == MessageKind::MethodCall
        && request.unix_fd_count() == 0
        && request.destination.as_deref() == Some(RTKIT)
        && request.path.as_deref() == Some(RTKIT_PATH)
        && match (
            request.interface.as_deref(),
            request.member.as_deref(),
            request.body.as_slice(),
        ) {
            (
                Some(RTKIT),
                Some("MakeThreadRealtimeWithPID"),
                [Value::Uint64(_), Value::Uint64(_), Value::Uint32(_)],
            )
            | (
                Some(RTKIT),
                Some("MakeThreadHighPriorityWithPID"),
                [Value::Uint64(_), Value::Uint64(_), Value::Int32(_)],
            ) => true,
            (
                Some(PROPERTIES_INTERFACE),
                Some("Get"),
                [Value::Str(interface), Value::Str(name)],
            ) => interface == RTKIT && host_property(name),
            (Some(PROPERTIES_INTERFACE), Some("GetAll"), [Value::Str(interface)]) => {
                interface == RTKIT
            }
            _ => false,
        }
}

#[derive(Clone, Debug)]
enum Operation {
    Realtime {
        process: u64,
        thread: u64,
        priority: u32,
    },
    HighPriority {
        process: u64,
        thread: u64,
        priority: i32,
    },
    Get(String),
    GetAll,
}

struct Pending {
    owner: String,
    revoked: AtomicBool,
    occupied: Arc<AtomicUsize>,
}

impl Drop for Pending {
    fn drop(&mut self) {
        self.occupied.fetch_sub(1, Ordering::AcqRel);
    }
}

pub enum Admission<P: Principal> {
    Immediate(Vec<Message>),
    Work(Box<Work<P>>),
}

pub struct Work<P: Principal> {
    id: u64,
    call: Message,
    operation: Operation,
    principal: P,
    pending: Arc<Pending>,
}

pub struct Completion {
    id: u64,
    reply: Option<Message>,
    pending: Arc<Pending>,
}

/// Owned by one launch holder. Dropping it revokes every queued/running job;
/// a completed worker cannot answer a replacement holder or reused sender.
#[derive(Default)]
pub struct Realtime {
    next_id: u64,
    pending: BTreeMap<u64, Weak<Pending>>,
    occupied: Arc<AtomicUsize>,
}

impl Realtime {
    /// Pure admission: no /proc reads, system connection or blocking work.
    /// Unrelated interfaces are left to the existing portal dispatcher.
    pub fn handle<P: Principal>(
        &mut self,
        call: &Message,
        principal: Option<P>,
    ) -> Option<Admission<P>> {
        let parsed = parse(call)?;
        let operation = match parsed {
            Ok(operation) => operation,
            Err(reply) => return Some(immediate(call, reply.reply(call))),
        };
        if matches!(&operation, Operation::Get(name) if name == "version") {
            return Some(immediate(
                call,
                Message::reply_to(call, vec![variant(Value::Uint32(VERSION))]),
            ));
        }
        let Some(principal) = principal else {
            return Some(immediate(
                call,
                Failure::not_allowed("The caller has no authenticated launch authority.")
                    .reply(call),
            ));
        };
        if call.sender.as_deref() != Some(principal.unique_sender())
            || !principal.unique_sender().starts_with(':')
        {
            return Some(immediate(
                call,
                Failure::not_allowed("The request does not belong to this caller.").reply(call),
            ));
        }
        self.pending
            .retain(|_, pending| pending.strong_count() != 0);
        let sender_pending = self
            .pending
            .values()
            .filter_map(Weak::upgrade)
            .filter(|pending| pending.owner == principal.unique_sender())
            .count();
        if self.occupied.load(Ordering::Acquire) >= MAX_PENDING
            || sender_pending >= MAX_PENDING_PER_SENDER
            || self.next_id == u64::MAX
        {
            return Some(immediate(
                call,
                Message::error_to(call, BUSY, "Too many realtime requests are still running."),
            ));
        }
        self.next_id += 1;
        self.occupied.fetch_add(1, Ordering::AcqRel);
        let pending = Arc::new(Pending {
            owner: principal.unique_sender().to_owned(),
            revoked: AtomicBool::new(false),
            occupied: self.occupied.clone(),
        });
        self.pending.insert(self.next_id, Arc::downgrade(&pending));
        Some(Admission::Work(Box::new(Work {
            id: self.next_id,
            call: call.clone(),
            operation,
            principal,
            pending,
        })))
    }

    pub fn complete(&mut self, completion: Completion) -> Option<Message> {
        let pending = self.pending.get(&completion.id)?.upgrade()?;
        if !Arc::ptr_eq(&pending, &completion.pending) {
            return None;
        }
        self.pending.remove(&completion.id);
        if pending.revoked.load(Ordering::Acquire) {
            None
        } else {
            completion.reply
        }
    }

    pub fn sender_disconnected(&mut self, sender: &str) {
        self.pending.retain(|_, pending| {
            let Some(pending) = pending.upgrade() else {
                return false;
            };
            if pending.owner == sender {
                pending.revoked.store(true, Ordering::Release);
                false
            } else {
                true
            }
        });
    }

    pub fn has_pending(&self) -> bool {
        self.occupied.load(Ordering::Acquire) != 0
    }
}

impl Drop for Realtime {
    fn drop(&mut self) {
        for pending in self.pending.values().filter_map(Weak::upgrade) {
            pending.revoked.store(true, Ordering::Release);
        }
    }
}

impl<P: Principal> Work<P> {
    /// All authority reads and transport work happen on the holder's worker.
    /// A transport refusal never changes priorities or widens host limits.
    pub fn execute<A: Authority<P>>(
        self,
        authority: &A,
        transport: &mut impl RtkitTransport,
    ) -> Completion {
        let result = self.run(authority, transport);
        self.finish(result)
    }

    /// Use this when the worker cannot enqueue/start the admitted work.
    pub fn fail(self, failure: Failure) -> Completion {
        self.finish(Err(failure))
    }

    fn finish(self, result: Result<Message, Failure>) -> Completion {
        let reply = if self.pending.revoked.load(Ordering::Acquire) || !self.call.expects_reply() {
            None
        } else {
            Some(result.unwrap_or_else(|error| error.reply(&self.call)))
        };
        Completion {
            id: self.id,
            reply,
            pending: self.pending,
        }
    }

    fn validate<A: Authority<P>>(
        &self,
        authority: &A,
        thread: Option<&A::Thread>,
    ) -> Result<(), Failure> {
        if self.pending.revoked.load(Ordering::Acquire) {
            return Err(Failure::not_allowed(
                "The caller's realtime request has ended.",
            ));
        }
        if let Err(error) = authority.validate_sender(&self.principal) {
            self.pending.revoked.store(true, Ordering::Release);
            return Err(error);
        }
        if let Some(thread) = thread {
            authority.validate_thread(&self.principal, thread)?;
        }
        Ok(())
    }

    fn run<A: Authority<P>>(
        &self,
        authority: &A,
        transport: &mut impl RtkitTransport,
    ) -> Result<Message, Failure> {
        self.validate(authority, None)?;
        let ids = match self.operation {
            Operation::Realtime {
                process, thread, ..
            }
            | Operation::HighPriority {
                process, thread, ..
            } => Some((process, thread)),
            _ => None,
        };
        let thread = ids
            .map(|(process, thread)| authority.resolve_thread(&self.principal, process, thread))
            .transpose()?;
        let request = if let Some(thread) = &thread {
            let (process, thread) = authority.host_ids(thread);
            if process == 0 || thread == 0 || process > i32::MAX as u32 || thread > i32::MAX as u32
            {
                return Err(Failure::not_allowed(
                    "The caller's thread identity is invalid.",
                ));
            }
            let (member, priority) = match self.operation {
                Operation::Realtime { priority, .. } => {
                    ("MakeThreadRealtimeWithPID", Value::Uint32(priority))
                }
                Operation::HighPriority { priority, .. } => {
                    ("MakeThreadHighPriorityWithPID", Value::Int32(priority))
                }
                _ => unreachable!("only scheduling operations resolve a thread"),
            };
            Message::call(RTKIT, RTKIT_PATH, RTKIT, member).with_body(vec![
                Value::Uint64(u64::from(process)),
                Value::Uint64(u64::from(thread)),
                priority,
            ])
        } else {
            let (member, body) = match &self.operation {
                Operation::Get(name) => (
                    "Get",
                    vec![Value::Str(RTKIT.to_owned()), Value::Str(name.clone())],
                ),
                Operation::GetAll => ("GetAll", vec![Value::Str(RTKIT.to_owned())]),
                _ => unreachable!("a scheduling operation resolved a thread"),
            };
            Message::call(RTKIT, RTKIT_PATH, PROPERTIES_INTERFACE, member).with_body(body)
        };
        let mut authorize = || self.validate(authority, thread.as_ref());
        authorize()?;
        let reply = transport.call(request, &mut authorize)?;
        authorize()?;
        if reply.unix_fd_count() != 0 {
            return Err(Failure::unavailable(
                "The realtime service returned an invalid reply.",
            ));
        }
        if reply.kind == MessageKind::Error && reply.error_name.is_some() {
            let mut answer = Message::reply_to(&self.call, reply.body);
            answer.kind = MessageKind::Error;
            answer.error_name = reply.error_name;
            return Ok(answer);
        }
        if reply.kind != MessageKind::MethodReturn {
            return Err(Failure::unavailable(
                "The realtime service returned an invalid reply.",
            ));
        }
        let body = match &self.operation {
            Operation::Realtime { .. } | Operation::HighPriority { .. }
                if reply.body.is_empty() =>
            {
                Vec::new()
            }
            Operation::Get(name) if valid_property_reply(name, &reply.body) => reply.body,
            Operation::GetAll => vec![portal_properties(&reply.body)?],
            _ => {
                return Err(Failure::unavailable(
                    "The realtime service returned an invalid reply.",
                ))
            }
        };
        Ok(Message::reply_to(&self.call, body))
    }
}

fn immediate<P: Principal>(call: &Message, reply: Message) -> Admission<P> {
    Admission::Immediate(if call.expects_reply() {
        vec![reply]
    } else {
        Vec::new()
    })
}

fn host_property(name: &str) -> bool {
    matches!(
        name,
        "MaxRealtimePriority" | "MinNiceLevel" | "RTTimeUSecMax"
    )
}

/// The dispatch owner obtains an immutable sender token for valid host work.
/// Version and invalid requests are answered without a host authority lookup.
#[cfg(any(test, feature = "test-support"))]
pub fn requires_principal(call: &Message) -> bool {
    match parse(call) {
        Some(Ok(Operation::Get(name))) => name != "version",
        Some(Ok(_)) => true,
        _ => false,
    }
}

fn parse(call: &Message) -> Option<Result<Operation, Failure>> {
    if call.kind != MessageKind::MethodCall || call.path.as_deref() != Some(PORTAL_PATH) {
        return None;
    }
    if call.interface.as_deref() == Some(INTERFACE) {
        if call.unix_fd_count() != 0 {
            return Some(Err(Failure::new(
                INVALID_ARGS,
                "Realtime requests do not take file descriptors.",
            )));
        }
        return Some(match (call.member.as_deref(), call.body.as_slice()) {
            // A zero process ID must not acquire caller-relative semantics
            // until the provider contract has explicitly established them.
            (
                Some("MakeThreadRealtimeWithPID"),
                [Value::Uint64(0), Value::Uint64(_), Value::Uint32(_)],
            )
            | (
                Some("MakeThreadHighPriorityWithPID"),
                [Value::Uint64(0), Value::Uint64(_), Value::Int32(_)],
            ) => Err(Failure::new(
                INVALID_ARGS,
                "The process ID must not be zero.",
            )),
            (
                Some("MakeThreadRealtimeWithPID"),
                [Value::Uint64(process), Value::Uint64(thread), Value::Uint32(priority)],
            ) => Ok(Operation::Realtime {
                process: *process,
                thread: *thread,
                priority: *priority,
            }),
            (
                Some("MakeThreadHighPriorityWithPID"),
                [Value::Uint64(process), Value::Uint64(thread), Value::Int32(priority)],
            ) => Ok(Operation::HighPriority {
                process: *process,
                thread: *thread,
                priority: *priority,
            }),
            (Some("MakeThreadRealtimeWithPID" | "MakeThreadHighPriorityWithPID"), _) => Err(
                Failure::new(INVALID_ARGS, "Realtime arguments have the wrong signature."),
            ),
            _ => Err(Failure::new(
                UNKNOWN_METHOD,
                "The realtime portal has no such method.",
            )),
        });
    }
    if call.interface.as_deref() != Some(PROPERTIES_INTERFACE)
        || !matches!(call.body.first(), Some(Value::Str(interface)) if interface == INTERFACE)
    {
        return None;
    }
    if call.unix_fd_count() != 0 {
        return Some(Err(Failure::new(
            INVALID_ARGS,
            "Realtime requests do not take file descriptors.",
        )));
    }
    Some(match (call.member.as_deref(), call.body.as_slice()) {
        (Some("Get"), [Value::Str(_), Value::Str(name)])
            if host_property(name) || name == "version" =>
        {
            Ok(Operation::Get(name.clone()))
        }
        (Some("Get"), [Value::Str(_), Value::Str(_)]) => Err(Failure::new(
            UNKNOWN_PROPERTY,
            "The realtime portal has no such property.",
        )),
        (Some("GetAll"), [Value::Str(_)]) => Ok(Operation::GetAll),
        (Some("Set"), [Value::Str(_), Value::Str(name), Value::Variant(_)])
            if host_property(name) || name == "version" =>
        {
            Err(Failure::new(
                READ_ONLY,
                "Realtime properties are read only.",
            ))
        }
        (Some("Set"), [Value::Str(_), Value::Str(_), Value::Variant(_)]) => Err(Failure::new(
            UNKNOWN_PROPERTY,
            "The realtime portal has no such property.",
        )),
        (Some("Get" | "GetAll" | "Set"), _) => Err(Failure::new(
            INVALID_ARGS,
            "Realtime property arguments have the wrong signature.",
        )),
        _ => Err(Failure::new(
            UNKNOWN_METHOD,
            "The realtime properties have no such method.",
        )),
    })
}

fn variant(value: Value) -> Value {
    Value::Variant(Box::new(value))
}

fn property_type(name: &str, value: &Value) -> bool {
    matches!(
        (name, value),
        ("MaxRealtimePriority" | "MinNiceLevel", Value::Int32(_))
            | ("RTTimeUSecMax", Value::Int64(_))
    )
}

fn valid_property_reply(name: &str, body: &[Value]) -> bool {
    matches!(body, [Value::Variant(value)] if property_type(name, value))
}

fn portal_properties(body: &[Value]) -> Result<Value, Failure> {
    let invalid = || Failure::unavailable("The realtime service did not provide its limits.");
    let [Value::Array { element, items }] = body else {
        return Err(invalid());
    };
    if element != "{sv}" {
        return Err(invalid());
    }
    let mut properties = BTreeMap::new();
    for item in items {
        let Value::DictEntry(key, value) = item else {
            return Err(invalid());
        };
        let (Value::Str(name), Value::Variant(value)) = (key.as_ref(), value.as_ref()) else {
            return Err(invalid());
        };
        if host_property(name)
            && (!property_type(name, value)
                || properties
                    .insert(name.as_str(), value.as_ref().clone())
                    .is_some())
        {
            return Err(invalid());
        }
    }
    if properties.len() != 3 {
        return Err(invalid());
    }
    properties.insert("version", Value::Uint32(VERSION));
    Ok(crate::dbus_endpoint::dictionary(properties))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dbus_endpoint::dictionary;
    use std::cell::{Cell, RefCell};

    struct Caller(String);

    impl Principal for Caller {
        fn unique_sender(&self) -> &str {
            &self.0
        }
    }

    struct TestAuthority {
        live: Cell<bool>,
        thread_live: Cell<bool>,
        resolved: RefCell<Vec<(u64, u64)>>,
    }

    impl Default for TestAuthority {
        fn default() -> Self {
            Self {
                live: Cell::new(true),
                thread_live: Cell::new(true),
                resolved: RefCell::new(Vec::new()),
            }
        }
    }

    impl Authority<Caller> for TestAuthority {
        // This proof stands for the holder's host PID/start ticks and thread
        // PID/start ticks after its namespace and launch checks succeeded.
        type Thread = (u32, u64, u32, u64);

        fn validate_sender(&self, _: &Caller) -> Result<(), Failure> {
            if self.live.get() {
                Ok(())
            } else {
                Err(Failure::not_allowed("The launch has ended."))
            }
        }

        fn resolve_thread(
            &self,
            _: &Caller,
            process: u64,
            thread: u64,
        ) -> Result<Self::Thread, Failure> {
            self.resolved.borrow_mut().push((process, thread));
            if (process, thread) != (41, 42) || !self.thread_live.get() {
                return Err(Failure::not_allowed(
                    "The thread does not belong to this process and launch.",
                ));
            }
            Ok((941, 1001, 942, 1002))
        }

        fn host_ids(&self, thread: &Self::Thread) -> (u32, u32) {
            (thread.0, thread.2)
        }

        fn validate_thread(&self, _: &Caller, thread: &Self::Thread) -> Result<(), Failure> {
            if self.thread_live.get() && *thread == (941, 1001, 942, 1002) {
                Ok(())
            } else {
                Err(Failure::not_allowed(
                    "The process or thread birth identity changed.",
                ))
            }
        }
    }

    struct Transport<'a> {
        reply: Result<Message, Failure>,
        at_ready: Option<Box<dyn FnMut() + 'a>>,
        at_reply: Option<Box<dyn FnMut() + 'a>>,
        requests: Vec<Message>,
    }

    impl Transport<'_> {
        fn new(body: Vec<Value>) -> Self {
            Self {
                reply: Ok(Message::reply_to(
                    &method("MakeThreadRealtimeWithPID", Vec::new()),
                    body,
                )),
                at_ready: None,
                at_reply: None,
                requests: Vec::new(),
            }
        }
    }

    impl RtkitTransport for Transport<'_> {
        fn call(
            &mut self,
            request: Message,
            authorize: &mut dyn FnMut() -> Result<(), Failure>,
        ) -> Result<Message, Failure> {
            assert!(rtkit_request(&request));
            if let Some(action) = &mut self.at_ready {
                action();
            }
            authorize()?;
            self.requests.push(wire(request));
            if let Some(action) = &mut self.at_reply {
                action();
            }
            self.reply.clone().map(wire)
        }
    }

    fn wire(mut message: Message) -> Message {
        use seeddesk_core::socket_end::EndOnDrop;
        let _stall = seeddesk_test_seal::hang_guard::StallGuard::start(
            "realtime fixture wire round trip",
            Duration::from_secs(30),
        );
        let (sender, receiver) = std::os::unix::net::UnixStream::pair().unwrap();
        let mut sender = EndOnDrop::new(Connection::from_peer(sender).unwrap());
        let mut receiver = EndOnDrop::new(Connection::from_peer(receiver).unwrap());
        message.serial = sender.send_from_peer(message.clone()).unwrap();
        let mut received = Vec::new();
        loop {
            sender.flush().unwrap();
            received.extend(receiver.receive().unwrap());
            if !received.is_empty() {
                break;
            }
            if !sender.wants_write() {
                receiver.wait(None);
            }
        }
        assert!(!sender.wants_write());
        assert_eq!(received.len(), 1);
        let decoded = received.remove(0);
        assert_eq!(decoded, message);
        assert!(receiver.receive().unwrap().is_empty());
        assert!(!receiver.has_buffered_message());
        decoded
    }

    fn method(member: &str, body: Vec<Value>) -> Message {
        wire(crate::test_dbus::portal_call(
            ":1.42", 0, INTERFACE, member, body,
        ))
    }

    fn scheduling() -> Message {
        method(
            "MakeThreadRealtimeWithPID",
            vec![Value::Uint64(41), Value::Uint64(42), Value::Uint32(20)],
        )
    }

    fn property(member: &str, name: Option<&str>) -> Message {
        let mut body = vec![Value::Str(INTERFACE.to_owned())];
        if let Some(name) = name {
            body.push(Value::Str(name.to_owned()));
        }
        let mut call = method(member, body);
        call.interface = Some(PROPERTIES_INTERFACE.to_owned());
        wire(call)
    }

    fn admit(service: &mut Realtime, call: &Message) -> Work<Caller> {
        match service
            .handle(call, call.sender.clone().map(Caller))
            .unwrap()
        {
            Admission::Work(work) => *work,
            Admission::Immediate(_) => panic!("expected admitted worker"),
        }
    }

    fn immediate_reply(admission: Option<Admission<Caller>>) -> Message {
        match admission.unwrap() {
            Admission::Immediate(mut messages) => {
                assert_eq!(messages.len(), 1);
                messages.remove(0)
            }
            Admission::Work(_) => panic!("expected immediate reply"),
        }
    }

    fn execute(
        service: &mut Realtime,
        call: &Message,
        authority: &TestAuthority,
        transport: &mut Transport<'_>,
    ) -> Message {
        let completion = admit(service, call).execute(authority, transport);
        service
            .complete(completion)
            .expect("current request replies")
    }

    fn limits() -> Vec<Value> {
        vec![crate::dbus_endpoint::dictionary([
            ("MaxRealtimePriority", Value::Int32(17)),
            ("MinNiceLevel", Value::Int32(-7)),
            ("RTTimeUSecMax", Value::Int64(212_345)),
        ])]
    }

    use crate::portal_dbus::contract_test_support::{assert_introspection, assert_single_error};

    #[test]
    fn realtime_scheduling_validation_authority_and_system_transport_contracts() {
        seeddesk_test_seal::seal_test!();
        let authority = TestAuthority::default();
        let mut service = Realtime::default();
        let mut transport = Transport::new(Vec::new());

        // Mapped threads keep exact RTKit methods and priorities.
        for (member, priority) in [
            ("MakeThreadRealtimeWithPID", Value::Uint32(u32::MAX)),
            ("MakeThreadHighPriorityWithPID", Value::Int32(i32::MIN)),
        ] {
            let call = method(
                member,
                vec![Value::Uint64(41), Value::Uint64(42), priority.clone()],
            );
            assert!(requires_principal(&call));
            let reply = execute(&mut service, &call, &authority, &mut transport);
            assert_eq!(reply.kind, MessageKind::MethodReturn);
            assert_eq!(reply.destination, call.sender);
            assert_eq!(reply.reply_serial, Some(call.serial));
            assert!(reply.body.is_empty());
            let forwarded = transport.requests.last().unwrap();
            assert_eq!(forwarded.destination.as_deref(), Some(RTKIT));
            assert_eq!(forwarded.path.as_deref(), Some(RTKIT_PATH));
            assert_eq!(forwarded.interface.as_deref(), Some(RTKIT));
            assert_eq!(forwarded.member.as_deref(), Some(member));
            assert_eq!(
                forwarded.body,
                [Value::Uint64(941), Value::Uint64(942), priority]
            );
        }
        assert_eq!(*authority.resolved.borrow(), [(41, 42), (41, 42)]);
        assert!(!service.has_pending());

        for body in [
            vec![],
            vec![Value::Uint32(41), Value::Uint64(42), Value::Uint32(20)],
            vec![Value::Uint64(41), Value::Int64(42), Value::Uint32(20)],
            vec![Value::Uint64(41), Value::Uint64(42), Value::Int32(20)],
            vec![
                variant(Value::Uint64(41)),
                Value::Uint64(42),
                Value::Uint32(20),
            ],
            vec![
                Value::Uint64(41),
                Value::Uint64(42),
                Value::Uint32(20),
                Value::Bool(true),
            ],
        ] {
            assert_single_error(
                &immediate_reply(service.handle(
                    &method("MakeThreadRealtimeWithPID", body),
                    Some(Caller(":1.42".to_owned())),
                )),
                INVALID_ARGS,
            );
        }
        for principal in [None, Some(Caller(":1.43".to_owned()))] {
            assert_single_error(
                &immediate_reply(service.handle(&scheduling(), principal)),
                NOT_ALLOWED,
            );
        }
        assert_single_error(
            &immediate_reply(
                service.handle(&method("MakeThreadRealtime", Vec::new()), None::<Caller>),
            ),
            UNKNOWN_METHOD,
        );
        let mut other = scheduling();
        other.path = Some("/other".to_owned());
        assert!(service.handle(&other, None::<Caller>).is_none());
        other = scheduling();
        other.kind = MessageKind::Signal;
        assert!(service.handle(&other, None::<Caller>).is_none());

        authority.resolved.borrow_mut().clear();
        transport.requests.clear();
        for (member, priority) in [
            ("MakeThreadRealtimeWithPID", Value::Uint32(20)),
            ("MakeThreadHighPriorityWithPID", Value::Int32(-7)),
        ] {
            let call = method(member, vec![Value::Uint64(0), Value::Uint64(42), priority]);
            assert!(!requires_principal(&call));
            assert_single_error(
                &immediate_reply(service.handle(&call, Some(Caller(":1.42".to_owned())))),
                INVALID_ARGS,
            );
        }
        assert!(authority.resolved.borrow().is_empty());
        for (process, thread) in [(941, 942), (41, 0), (43, 42), (41, u64::MAX)] {
            let call = method(
                "MakeThreadRealtimeWithPID",
                vec![
                    Value::Uint64(process),
                    Value::Uint64(thread),
                    Value::Uint32(20),
                ],
            );
            assert_single_error(
                &execute(&mut service, &call, &authority, &mut transport),
                NOT_ALLOWED,
            );
            assert_eq!(authority.resolved.borrow().last(), Some(&(process, thread)));
        }
        let work = admit(&mut service, &scheduling());
        transport.at_ready = Some(Box::new(|| authority.thread_live.set(false)));
        let completion = work.execute(&authority, &mut transport);
        assert_single_error(&service.complete(completion).unwrap(), NOT_ALLOWED);
        assert!(transport.requests.is_empty());
        transport.at_ready = None;
        authority.thread_live.set(true);
        let work = admit(&mut service, &scheduling());
        transport.at_reply = Some(Box::new(|| authority.thread_live.set(false)));
        let completion = work.execute(&authority, &mut transport);
        assert_eq!(transport.requests.len(), 1);
        assert_single_error(&service.complete(completion).unwrap(), NOT_ALLOWED);

        // RTKit error name and body survive the portal reply.
        authority.thread_live.set(true);
        for name in [
            "org.freedesktop.DBus.Error.AccessDenied",
            "org.freedesktop.RealtimeKit1.Error.Rejected",
            "org.freedesktop.DBus.Error.ServiceUnknown",
        ] {
            let mut host = Message::error_to(
                &scheduling(),
                name,
                "Host policy denied this exact priority.",
            );
            host.body.push(Value::Int32(-123));
            let mut t = Transport::new(Vec::new());
            t.reply = Ok(host.clone());
            let call = scheduling();
            let reply = execute(&mut service, &call, &authority, &mut t);
            assert_eq!(
                (reply.kind, &reply.error_name, &reply.body),
                (MessageKind::Error, &host.error_name, &host.body)
            );
            assert_eq!(
                (reply.destination.as_deref(), reply.reply_serial),
                (Some(":1.42"), Some(call.serial))
            );
        }

        // System transport refuses other providers/paths/methods before connecting.
        let mut system = SystemRtkitTransport;
        let called = Cell::new(false);
        let mut authorize = || {
            called.set(true);
            Ok(())
        };
        for (destination, path, interface, member) in [
            (
                "org.other.Service",
                RTKIT_PATH,
                RTKIT,
                "MakeThreadRealtimeWithPID",
            ),
            (RTKIT, "/other", RTKIT, "MakeThreadRealtimeWithPID"),
            (RTKIT, RTKIT_PATH, RTKIT, "MakeThreadRealtime"),
        ] {
            let call = Message::call(destination, path, interface, member).with_body(vec![
                Value::Uint64(941),
                Value::Uint64(942),
                Value::Uint32(20),
            ]);
            assert!(system.call(call, &mut authorize).is_err());
        }
        assert!(!called.get());
    }

    #[test]
    fn realtime_host_limits_properties_and_introspection_contracts() {
        seeddesk_test_seal::seal_test!();
        let mut service = Realtime::default();
        let authority = TestAuthority::default();

        // Host limits preserve types; GetAll adds only portal version.
        for (name, value) in [
            ("MaxRealtimePriority", Value::Int32(17)),
            ("MinNiceLevel", Value::Int32(-7)),
            ("RTTimeUSecMax", Value::Int64(212_345)),
        ] {
            let mut transport = Transport::new(vec![variant(value.clone())]);
            let reply = execute(
                &mut service,
                &property("Get", Some(name)),
                &authority,
                &mut transport,
            );
            assert_eq!(reply.body, [variant(value)]);
            assert_eq!(
                transport.requests[0].interface.as_deref(),
                Some(PROPERTIES_INTERFACE)
            );
            assert_eq!(
                transport.requests[0].body,
                [Value::Str(RTKIT.to_owned()), Value::Str(name.to_owned())]
            );
        }
        let mut body = limits();
        let Value::Array { items, .. } = &mut body[0] else {
            unreachable!()
        };
        items.push(Value::DictEntry(
            Box::new(Value::Str("version".to_owned())),
            Box::new(variant(Value::Uint32(99))),
        ));
        let reply = execute(
            &mut service,
            &property("GetAll", None),
            &authority,
            &mut Transport::new(body),
        );
        assert_eq!(
            reply.body[0].entry("MaxRealtimePriority"),
            Some(&Value::Int32(17))
        );
        assert_eq!(reply.body[0].entry("MinNiceLevel"), Some(&Value::Int32(-7)));
        assert_eq!(
            reply.body[0].entry("RTTimeUSecMax"),
            Some(&Value::Int64(212_345))
        );
        assert_eq!(reply.body[0].entry("version"), Some(&Value::Uint32(1)));
        assert_eq!(reply.body[0].as_array().unwrap().len(), 4);
        assert!(authority.resolved.borrow().is_empty());

        // Missing, malformed, or duplicate host limits yield UNAVAILABLE.
        let mut duplicate = limits();
        let Value::Array { items, .. } = &mut duplicate[0] else {
            unreachable!()
        };
        items.push(items[0].clone());
        for body in [
            vec![],
            vec![dictionary(Vec::new())],
            vec![dictionary(vec![
                ("MaxRealtimePriority", Value::Uint32(17)),
                ("MinNiceLevel", Value::Int32(-7)),
                ("RTTimeUSecMax", Value::Int64(212_345)),
            ])],
            duplicate,
        ] {
            assert_single_error(
                &execute(
                    &mut service,
                    &property("GetAll", None),
                    &authority,
                    &mut Transport::new(body),
                ),
                UNAVAILABLE,
            );
        }
        for body in [
            vec![Value::Int32(17)],
            vec![variant(Value::Uint32(17))],
            vec![variant(Value::Int32(17)), Value::Bool(true)],
        ] {
            assert_single_error(
                &execute(
                    &mut service,
                    &property("Get", Some("MaxRealtimePriority")),
                    &authority,
                    &mut Transport::new(body),
                ),
                UNAVAILABLE,
            );
        }

        // Local version works when RTKit is unavailable; unknown/read-only properties and introspection.
        assert!(!requires_principal(&property("Get", Some("version"))));
        let reply =
            immediate_reply(service.handle(&property("Get", Some("version")), None::<Caller>));
        assert_eq!(reply.body, [variant(Value::Uint32(VERSION))]);
        let mut transport = Transport::new(Vec::new());
        transport.reply = Err(Failure::unavailable("RTKit is unavailable."));
        let reply = execute(
            &mut service,
            &property("Get", Some("MinNiceLevel")),
            &authority,
            &mut transport,
        );
        assert_single_error(&reply, UNAVAILABLE);
        assert_eq!(reply.body, [Value::Str("RTKit is unavailable.".to_owned())]);
        assert_single_error(
            &immediate_reply(service.handle(&property("Get", Some("Other")), None::<Caller>)),
            UNKNOWN_PROPERTY,
        );
        let mut set = property("Set", Some("MinNiceLevel"));
        set.body.push(variant(Value::Int32(-20)));
        assert_single_error(
            &immediate_reply(service.handle(&set, None::<Caller>)),
            READ_ONLY,
        );
        assert!(INTROSPECTION.contains("RTTimeUSecMax\" type=\"x\""));
        let public = crate::appearance::public_introspection();
        assert_introspection(&public, &[], &[], Some("org.freedesktop.portal.Realtime"));
        assert_introspection(&public, &[], &[], Some("org.freedesktop.portal.Camera"));
        assert_eq!(public.matches("</node>").count(), 1);
    }

    #[test]
    fn realtime_revocation_stale_completions_bounds_and_no_reply_contracts() {
        seeddesk_test_seal::seal_test!();
        let mut service = Realtime::default();
        let authority = TestAuthority::default();
        let mut transport = Transport::new(Vec::new());

        // Sender revocation cancels queued, ready-stage, and inflight work.
        let queued = admit(&mut service, &scheduling());
        service.sender_disconnected(":1.42");
        assert!(service
            .complete(queued.execute(&authority, &mut transport))
            .is_none());
        assert!(transport.requests.is_empty());

        let queued = admit(&mut service, &scheduling());
        transport.at_ready = Some(Box::new(|| authority.live.set(false)));
        assert!(service
            .complete(queued.execute(&authority, &mut transport))
            .is_none());
        assert!(transport.requests.is_empty());
        transport.at_ready = None;

        authority.live.set(true);
        let queued = admit(&mut service, &scheduling());
        transport.at_reply = Some(Box::new(|| authority.live.set(false)));
        let completion = queued.execute(&authority, &mut transport);
        assert_eq!(transport.requests.len(), 1);
        assert!(service.complete(completion).is_none());

        // Stale holder completion cannot consume replacement; drop cancels outstanding work.
        authority.live.set(true);
        let mut old = Realtime::default();
        let old_completion =
            admit(&mut old, &scheduling()).execute(&authority, &mut Transport::new(Vec::new()));
        let mut replacement = Realtime::default();
        let fresh = admit(&mut replacement, &scheduling());
        assert!(replacement.complete(old_completion).is_none());
        assert!(replacement.has_pending());
        assert!(replacement
            .complete(fresh.execute(&authority, &mut Transport::new(Vec::new())))
            .is_some());
        let work = admit(&mut old, &scheduling());
        drop(old);
        let mut t = Transport::new(Vec::new());
        assert!(work.execute(&authority, &mut t).reply.is_none());
        assert!(t.requests.is_empty());

        // Pending limits cover cancelled workers, release on drop, and report worker start failure.
        let mut service = Realtime::default();
        let mut workers = Vec::new();
        for sender in 0..MAX_PENDING / MAX_PENDING_PER_SENDER {
            let mut call = scheduling();
            call.sender = Some(format!(":1.{sender}"));
            for _ in 0..MAX_PENDING_PER_SENDER {
                workers.push(admit(&mut service, &call));
            }
            assert_single_error(
                &immediate_reply(service.handle(&call, Some(Caller(call.sender.clone().unwrap())))),
                BUSY,
            );
        }
        service.sender_disconnected(":1.0");
        assert_single_error(
            &immediate_reply(service.handle(&scheduling(), Some(Caller(":1.42".to_owned())))),
            BUSY,
        );
        workers.clear();
        assert!(!service.has_pending());
        drop(admit(&mut service, &scheduling()));
        assert!(!service.has_pending());
        let queued = admit(&mut service, &scheduling());
        assert_single_error(
            &service
                .complete(queued.fail(Failure::unavailable("The worker could not start.")))
                .unwrap(),
            UNAVAILABLE,
        );

        // No-reply scheduling and local version calls emit no replies.
        let mut transport = Transport::new(Vec::new());
        let completion =
            admit(&mut service, &scheduling().without_reply()).execute(&authority, &mut transport);
        assert_eq!(transport.requests.len(), 1);
        assert!(service.complete(completion).is_none());
        assert!(!service.has_pending());
        match service
            .handle(
                &property("Get", Some("version")).without_reply(),
                None::<Caller>,
            )
            .unwrap()
        {
            Admission::Immediate(messages) => assert!(messages.is_empty()),
            Admission::Work(_) => panic!("version is local"),
        }
    }
}
