//! Public Background v2 transport. The generation alone resolves principals,
//! asks for consent and changes startup preferences. This helper never launches
//! an application and never infers identity from a public argument.
use super::*;
use seeddesk_core::{
    background_portal::{
        self as bg, BackgroundOperation as Operation, BackgroundReply as Reply, BackgroundRequest,
    },
    service_principal::DelegatedProcessIdentity,
};

pub const INTERFACE: &str = "org.freedesktop.portal.Background";
pub const INTROSPECTION: &str = r#"<interface name="org.freedesktop.portal.Background">
  <method name="RequestBackground"><arg type="s" direction="in" name="parent_window"/><arg type="a{sv}" direction="in" name="options"/><arg type="o" direction="out" name="handle"/></method>
  <method name="SetStatus"><arg type="a{sv}" direction="in" name="options"/></method>
  <property name="version" type="u" access="read"/>
</interface>"#;

const MAX_PENDING: usize = bg::MAX_BACKGROUND_PENDING;
const MAX_OWNERS: usize = bg::MAX_BACKGROUND_OWNERS;
// Invariant: W + O <= MAX_WORKERS at dispatch boundaries so owner loss and cleanup can never
// exhaust the reserve.
const MAX_WORKERS: usize = MAX_PENDING + MAX_OWNERS;
const MAX_OPTIONS_BYTES: usize = bg::MAX_BACKGROUND_MESSAGE_BYTES;
const MAX_OPTIONS_NODES: usize = 256;
const REQUEST_TIMEOUT: Duration = Duration::from_millis(bg::MAX_BACKGROUND_REQUEST_MILLIS);
const SERVICE_TIMEOUT: Duration = Duration::from_secs(20);

/// Already authenticated by appearance's pinned private bus. Both fields must
/// come from that authentication, never from a message body or window metadata.
pub type BackgroundCaller = DelegatedProcessIdentity;

enum Kind {
    Request { path: String },
    Status { call: Message },
}
struct Pending {
    owner: String,
    kind: Kind,
    cancelled: Arc<AtomicBool>,
}
struct Work {
    id: Option<u64>,
    operation: Operation,
    issued_at_millis: Option<u64>,
    caller: Option<BackgroundCaller>,
    cancelled: Arc<AtomicBool>,
    /// Cleanup repeats after an operation which outlived Close or owner loss.
    cleanup: Option<Operation>,
    permit: CounterPermit,
}
struct Answer {
    id: Option<u64>,
    reply: Result<Reply, ()>,
    cleanup: Option<Operation>,
    permit: CounterPermit,
}

/// Submission is injectable so lifecycle tests control completion explicitly,
/// without threads, sleeps or a live desktop.
trait Transport: Send + Sync {
    fn submit(&self, work: Work, answers: Sender<Answer>);
}
struct LiveTransport(PolicyEndpoint);
impl LiveTransport {
    fn call(
        policy: &PolicyEndpoint,
        operation: &Operation,
        issued_at_millis: Option<u64>,
        caller: Option<BackgroundCaller>,
        cancelled: &AtomicBool,
    ) -> Result<Reply, ()> {
        let request = BackgroundRequest {
            service: bg::BACKGROUND_SERVICE.to_owned(),
            version: bg::BACKGROUND_VERSION,
            issued_at_millis,
            operation: operation.clone(),
        };
        let body = serde_json::to_vec(&request).map_err(|_| ())?;
        if body.len() > MAX_OPTIONS_BYTES {
            return Err(());
        }
        let timeout = if matches!(operation, Operation::RequestBackground { .. }) {
            REQUEST_TIMEOUT
        } else {
            SERVICE_TIMEOUT
        };
        let bytes = desktop_service::call_cancellable_as_process(
            policy.path(),
            &body,
            None,
            caller,
            timeout,
            cancelled,
        )
        .map_err(|_| ())?;
        if bytes.len() > MAX_OPTIONS_BYTES {
            return Err(());
        }
        Reply::decode(&bytes).map_err(|_| ())
    }
}
impl Transport for LiveTransport {
    fn submit(&self, work: Work, answers: Sender<Answer>) {
        let policy = self.0.clone();
        thread::spawn(move || {
            let reply = if work.cancelled.load(Ordering::Acquire) {
                Err(())
            } else {
                Self::call(
                    &policy,
                    &work.operation,
                    work.issued_at_millis,
                    work.caller,
                    &work.cancelled,
                )
            };
            // A cleanup operation authenticates the retained helper itself,
            // even when the original application process has already exited.
            if work.cancelled.load(Ordering::Acquire) {
                if let Some(cleanup) = &work.cleanup {
                    let _ = Self::call(&policy, cleanup, None, None, &AtomicBool::new(false));
                }
            }
            let answer = Answer {
                id: work.id,
                reply,
                cleanup: work.cleanup,
                permit: work.permit,
            };
            if let Err(undelivered) = answers.send(answer) {
                if let Some(cleanup) = &undelivered.0.cleanup {
                    let _ = Self::call(&policy, cleanup, None, None, &AtomicBool::new(false));
                }
            }
        });
    }
}

pub struct Background {
    transport: Box<dyn Transport>,
    pending: BTreeMap<u64, Pending>,
    requests: BTreeMap<String, u64>,
    // No status text is kept here. Successful and pending senders remain known
    // until owner loss so even a completed Request can be retired precisely.
    owners: BTreeSet<String>,
    workers: Arc<AtomicUsize>,
    tx: Sender<Answer>,
    rx: Receiver<Answer>,
    next_id: u64,
    now_millis: fn() -> Option<u64>,
    disconnected: bool,
}
impl Background {
    pub fn new(policy: PolicyEndpoint) -> Self {
        Self::with_transport(Box::new(LiveTransport(policy)), background_millis)
    }
    fn with_transport(transport: Box<dyn Transport>, now_millis: fn() -> Option<u64>) -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            transport,
            pending: BTreeMap::new(),
            requests: BTreeMap::new(),
            owners: BTreeSet::new(),
            workers: Arc::new(AtomicUsize::new(0)),
            tx,
            rx,
            next_id: 0,
            now_millis,
            disconnected: false,
        }
    }
    pub fn wait_duration(&self) -> Option<Duration> {
        (self.workers.load(Ordering::Acquire) != 0).then_some(PENDING_POLL)
    }
    pub fn handle(
        &mut self,
        call: &Message,
        caller: Option<BackgroundCaller>,
        used: &mut impl HandleSet,
        external: &BTreeSet<String>,
    ) -> Option<Vec<Message>> {
        let path = call.path.as_deref()?;
        if self.requests.contains_key(path) {
            return Some(self.request_method(call));
        }
        if path != PORTAL_PATH {
            return None;
        }
        if (call.is(PROPERTIES_INTERFACE, "Get") || call.is(PROPERTIES_INTERFACE, "GetAll"))
            && call.body.first().and_then(Value::as_str) == Some(INTERFACE)
        {
            return Some(vec![properties(call)]);
        }
        if call.interface.as_deref() != Some(INTERFACE) {
            return None;
        }
        Some(
            self.method(call, caller, used, external)
                .unwrap_or_else(|error| vec![error]),
        )
    }
    fn request_method(&mut self, call: &Message) -> Vec<Message> {
        let path = call.path.as_deref().unwrap();
        let id = self.requests[path];
        let owner = self.pending[&id].owner.clone();
        vec![dispatch_owned_request(
            call,
            &owner,
            "This background request belongs to another caller.",
            RequestArgsCheck::EmptyBodyOrInvalid("This request method takes no arguments."),
            REQUEST_INTROSPECTION,
            || {
                self.requests.remove(path);
                self.pending
                    .remove(&id)
                    .unwrap()
                    .cancelled
                    .store(true, Ordering::Release);
            },
        )]
    }
    #[allow(clippy::result_large_err)] // Complete bounded D-Bus error reply.
    fn method(
        &mut self,
        call: &Message,
        caller: Option<BackgroundCaller>,
        used: &mut impl HandleSet,
        external: &BTreeSet<String>,
    ) -> Result<Vec<Message>, Message> {
        let requesting = match call.member.as_deref() {
            Some("RequestBackground") => true,
            Some("SetStatus") => false,
            _ => return Err(unknown_method(call)),
        };
        if !has_signature(call, if requesting { "sa{sv}" } else { "a{sv}" }) {
            return Err(invalid(
                call,
                "The background request has invalid arguments.",
            ));
        }
        let options = bounded_options(call.body.last())
            .ok_or_else(|| invalid(call, "The background options are invalid or too large."))?;
        // Parse public syntax before authentication/admission: malformed syntax
        // is InvalidArgument even when a caller has no registered principal.
        let parsed = if requesting {
            parse_request(call, options)?
        } else {
            let message = match options.entry("message") {
                None => None,
                Some(Value::Str(text)) if single_line(text, 96, 384) => Some(text.clone()),
                _ => {
                    return Err(invalid(
                        call,
                        "Use one line of at most 96 characters for background status.",
                    ))
                }
            };
            Operation::SetStatus {
                sender: String::new(),
                message,
            }
        };
        let owner = call
            .sender
            .as_deref()
            .filter(|owner| valid_sender(owner))
            .ok_or_else(|| not_allowed(call, "The application caller could not be identified."))?;
        let caller = caller
            .filter(|caller| caller.pid > 0 && caller.start_ticks > 0)
            .ok_or_else(|| not_allowed(call, "The bus could not identify the application."))?;
        if self.disconnected
            || self.pending.len() >= MAX_PENDING
            || (!self.owners.contains(owner) && self.owners.len() >= MAX_OWNERS)
        {
            return Err(not_allowed(call, "Too many background requests are open."));
        }
        // Capture the original public-call time before any worker queue. A
        // generation must not refresh the age of a late authenticated call.
        let issued_at_millis = (self.now_millis)()
            .ok_or_else(|| not_allowed(call, "The desktop cannot time this background request."))?;
        let (operation, kind, cleanup, path) = match parsed {
            Operation::RequestBackground {
                parent_window,
                reason,
                autostart,
                commandline,
                dbus_activatable,
                ..
            } => {
                let token = option_token(options, "handle_token")
                    .map_err(|_| invalid(call, "The request token is invalid."))?;
                let path = handle_path(REQUEST_PREFIX, owner, &token);
                if used.contains(&path) || external.contains(&path) {
                    return Err(not_allowed(call, "This background handle is already used."));
                }
                (
                    Operation::RequestBackground {
                        sender: owner.to_owned(),
                        request_handle: path.clone(),
                        parent_window,
                        reason,
                        autostart,
                        commandline,
                        dbus_activatable,
                    },
                    Kind::Request { path: path.clone() },
                    Operation::Cancel {
                        sender: owner.to_owned(),
                        request_handle: path.clone(),
                    },
                    Some(path),
                )
            }
            Operation::SetStatus { message, .. } => (
                Operation::SetStatus {
                    sender: owner.to_owned(),
                    message,
                },
                Kind::Status { call: call.clone() },
                Operation::OwnerLost {
                    sender: owner.to_owned(),
                },
                None,
            ),
            _ => unreachable!(),
        };
        // The serialized private contract has a limit of its own: escaping
        // text must not turn a syntactically valid public call into a worker
        // failure after RequestBackground has returned its handle.
        let wire = BackgroundRequest {
            service: bg::BACKGROUND_SERVICE.to_owned(),
            version: bg::BACKGROUND_VERSION,
            issued_at_millis: Some(issued_at_millis),
            operation: operation.clone(),
        };
        if wire.validate().is_err()
            || serde_json::to_vec(&wire).map_or(true, |bytes| bytes.len() > MAX_OPTIONS_BYTES)
        {
            return Err(invalid(call, "The background options are too large."));
        }
        let permit = CounterPermit::acquire(&self.workers, MAX_PENDING)
            .ok_or_else(|| not_allowed(call, "Too many background requests are open."))?;
        let id = self.next_id.checked_add(1).ok_or_else(|| {
            not_allowed(
                call,
                "The background service has reached its request limit.",
            )
        })?;
        self.next_id = id;
        let cancelled = Arc::new(AtomicBool::new(false));
        self.pending.insert(
            id,
            Pending {
                owner: owner.to_owned(),
                kind,
                cancelled: cancelled.clone(),
            },
        );
        self.owners.insert(owner.to_owned());
        if let Some(path) = &path {
            used.insert(path.clone());
            self.requests.insert(path.clone(), id);
        }
        self.transport.submit(
            Work {
                id: Some(id),
                operation,
                issued_at_millis: Some(issued_at_millis),
                caller: Some(caller),
                cancelled,
                cleanup: Some(cleanup),
                permit,
            },
            self.tx.clone(),
        );
        Ok(path.map_or_else(Vec::new, |path| {
            vec![Message::reply_to(call, vec![Value::ObjectPath(path)])]
        }))
    }
    fn cleanup(&self, operation: Operation, permit: CounterPermit) {
        self.transport.submit(
            Work {
                id: None,
                operation,
                issued_at_millis: None,
                caller: None,
                cancelled: Arc::new(AtomicBool::new(false)),
                cleanup: None,
                permit,
            },
            self.tx.clone(),
        );
    }
    pub fn poll(&mut self) -> Vec<Message> {
        let mut messages = Vec::new();
        while let Ok(answer) = self.rx.try_recv() {
            let Some(id) = answer.id else { continue };
            let Some(pending) = self.pending.remove(&id) else {
                // Close can race the worker's final cancellation check. The
                // original permit now covers this final idempotent cleanup.
                if let Some(cleanup) = answer.cleanup {
                    self.cleanup(cleanup, answer.permit);
                }
                continue;
            };
            match pending.kind {
                Kind::Request { path } => {
                    self.requests.remove(&path);
                    let (code, results) = response(answer.reply);
                    messages.push(response_signal(&path, &pending.owner, code, results));
                }
                Kind::Status { call } => messages.push(match answer.reply {
                    Ok(Reply::StatusSet) => Message::reply_to(&call, Vec::new()),
                    Ok(Reply::Invalid) => invalid(&call, "The background status is invalid."),
                    _ => not_allowed(&call, "The desktop could not update background status."),
                }),
            }
        }
        messages
    }
    /// Owner loss is scoped by this helper's authenticated relay incarnation
    /// and the unique sender. Cleanup carries no dead caller process claim.
    pub fn disconnected(&mut self, sender: Option<&str>) {
        if sender.is_none() {
            self.disconnected = true;
        }
        self.pending.retain(|_, pending| {
            if sender.is_none_or(|sender| pending.owner == sender) {
                pending.cancelled.store(true, Ordering::Release);
                false
            } else {
                true
            }
        });
        self.requests.retain(|_, id| self.pending.contains_key(id));
        let owners = self
            .owners
            .iter()
            .filter(|owner| sender.is_none_or(|sender| *owner == sender))
            .cloned()
            .collect::<Vec<_>>();
        for owner in owners {
            // W + O leaves a permit for this owner even if prior cleanup or cancelled workers are
            // still running. Dispatch owns acquisition/removal while workers only release or
            // transfer; keep the sum balanced.
            let permit = CounterPermit::acquire(&self.workers, MAX_WORKERS)
                .expect("background cleanup reserve covers every retained owner");
            self.cleanup(
                Operation::OwnerLost {
                    sender: owner.clone(),
                },
                permit,
            );
            self.owners.remove(&owner);
        }
    }
}
impl Drop for Background {
    fn drop(&mut self) {
        self.disconnected(None);
    }
}

fn background_millis() -> Option<u64> {
    u64::try_from(seeddesk_core::clock::behaviour_monotonic().as_millis())
        .ok()
        .filter(|millis| *millis != 0)
}

fn properties(call: &Message) -> Message {
    answer_static_properties(
        call,
        &[("version", Value::Uint32(2))],
        &StaticProperties::simple(
            "This background property is not available.",
            INVALID_ARGUMENT,
            "The background property query has invalid arguments.",
        ),
    )
}
fn valid_sender(sender: &str) -> bool {
    sender.starts_with(':')
        && sender.len() > 1
        && sender.len() <= 128
        && sender[1..]
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}
fn single_line(text: &str, characters: usize, bytes: usize) -> bool {
    text.len() <= bytes
        && text.chars().count() <= characters
        && !text
            .chars()
            .any(|ch| ch.is_control() || matches!(ch, '\u{2028}' | '\u{2029}'))
}
#[allow(clippy::result_large_err)]
fn parse_request(call: &Message, options: &Value) -> Result<Operation, Message> {
    let parent = call.body[0].as_str().unwrap();
    if !single_line(parent, 512, 512) {
        return Err(invalid(call, "The parent window identifier is invalid."));
    }
    let reason = match options.entry("reason") {
        None => None,
        Some(Value::Str(text)) if single_line(text, 256, 1024) => Some(text.clone()),
        _ => {
            return Err(invalid(
                call,
                "The background reason is invalid or too long.",
            ))
        }
    };
    let autostart = option_bool(options, "autostart", false)
        .map_err(|_| invalid(call, "The autostart option must be a boolean."))?;
    let dbus_activatable = option_bool(options, "dbus-activatable", false)
        .map_err(|_| invalid(call, "The D-Bus activation option must be a boolean."))?;
    let commandline = match options.entry("commandline") {
        None => None,
        Some(Value::Array { element, items })
            if element == "s" && !items.is_empty() && items.len() <= 32 =>
        {
            let mut argv = Vec::with_capacity(items.len());
            let mut bytes = 0usize;
            for item in items {
                let Value::Str(argument) = item else {
                    return Err(invalid(
                        call,
                        "The startup command must be an array of text arguments.",
                    ));
                };
                bytes = bytes.saturating_add(argument.len());
                if !single_line(argument, 1024, 1024) || bytes > 8192 {
                    return Err(invalid(
                        call,
                        "The startup command is invalid or too large.",
                    ));
                }
                argv.push(argument.clone());
            }
            if argv[0].is_empty() {
                return Err(invalid(call, "The startup executable is missing."));
            }
            Some(argv)
        }
        _ => {
            return Err(invalid(
                call,
                "The startup command must be a bounded array of text arguments.",
            ))
        }
    };
    // A malformed handle token is syntax even when admission will be refused.
    if let Some(token) = options.entry("handle_token") {
        if !matches!(token, Value::Str(token) if valid_token(token)) {
            return Err(invalid(call, "The request token is invalid."));
        }
    }
    Ok(Operation::RequestBackground {
        sender: String::new(),
        request_handle: String::new(),
        parent_window: parent.to_owned(),
        reason,
        autostart,
        commandline,
        dbus_activatable,
    })
}
fn bounded_options(value: Option<&Value>) -> Option<&Value> {
    let value @ Value::Array { items, .. } = value? else {
        return None;
    };
    if items.len() > 16 {
        return None;
    }
    let mut bytes = MAX_OPTIONS_BYTES;
    let mut nodes = MAX_OPTIONS_NODES;
    fn fits(value: &Value, depth: usize, bytes: &mut usize, nodes: &mut usize) -> Option<()> {
        if depth > 8 {
            return None;
        }
        *nodes = nodes.checked_sub(1)?;
        let size = match value {
            Value::Str(text) | Value::ObjectPath(text) | Value::Signature(text) => text.len(),
            Value::Bytes(data) => data.len(),
            Value::Array { element, items } => {
                *bytes = bytes.checked_sub(element.len())?;
                for item in items {
                    fits(item, depth + 1, bytes, nodes)?;
                }
                0
            }
            Value::Struct(items) => {
                for item in items {
                    fits(item, depth + 1, bytes, nodes)?;
                }
                0
            }
            Value::DictEntry(key, value) => {
                fits(key, depth + 1, bytes, nodes)?;
                fits(value, depth + 1, bytes, nodes)?;
                0
            }
            Value::Variant(value) => {
                fits(value, depth + 1, bytes, nodes)?;
                0
            }
            Value::UnixFd(_) => return None,
            _ => 8,
        };
        *bytes = bytes.checked_sub(size)?;
        Some(())
    }
    fits(value, 0, &mut bytes, &mut nodes)?;
    exact_dictionary(Some(value))
}
fn response(reply: Result<Reply, ()>) -> (u32, Value) {
    match reply {
        Ok(Reply::Background {
            background,
            autostart,
        }) => (
            RESPONSE_SUCCESS,
            dictionary(vec![
                ("background", Value::Bool(background)),
                ("autostart", Value::Bool(autostart)),
            ]),
        ),
        Ok(Reply::Cancelled) => (RESPONSE_CANCELLED, empty_dictionary()),
        _ => (RESPONSE_OTHER, empty_dictionary()),
    }
}

#[cfg(test)]
#[path = "background_tests.rs"]
mod tests;
