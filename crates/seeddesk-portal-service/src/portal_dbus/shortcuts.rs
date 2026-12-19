//! Public GlobalShortcuts v2 objects. The parent owns the common object-path
//! namespace; this helper owns bus connections, never shortcut permissions.
use super::*;
use crate::global_shortcuts::{self as gs, Action, Bound, Call, Envelope, Event, Reply};
use std::collections::VecDeque;

pub const INTERFACE: &str = "org.freedesktop.portal.GlobalShortcuts";
struct Session {
    owner: String,
    pid: u32,
    created: bool,
    bound: bool,
    sequence: u64,
    poll: Option<Arc<AtomicBool>>,
    active: BTreeSet<String>,
    timestamp: u64,
    timestamp_observed: std::time::Instant,
}
#[derive(Clone, Copy)]
enum Kind {
    Create,
    Bind,
    List,
    Configure,
    Events,
    Close,
}
struct Pending {
    kind: Kind,
    owner: String,
    session: String,
    cancelled: Arc<AtomicBool>,
}
/// One call to the desktop's shortcut policy, with the worker permit it
/// holds from the moment it was asked for.
struct Work {
    session: String,
    request: Option<String>,
    call: Option<Message>,
    kind: Kind,
    operation: Call,
    pid: u32,
    cancelled: Arc<AtomicBool>,
    permit: CounterPermit,
}
struct Answer {
    session: String,
    request: Option<String>,
    call: Option<Message>,
    kind: Kind,
    reply: Result<Reply, String>,
    _permit: CounterPermit,
}
pub struct Shortcuts {
    policy: PolicyEndpoint,
    sessions: BTreeMap<String, Session>,
    requests: BTreeMap<String, Pending>,
    tx: Sender<Answer>,
    rx: Receiver<Answer>,
    workers: Arc<AtomicUsize>,
    event_messages: Arc<AtomicUsize>,
    /// In-flight policy closes and calls queued behind them; prevents a restarted app from racing
    /// an unanswered Close and failing as a duplicate instance.
    closing: usize,
    held: VecDeque<Work>,
}
impl Shortcuts {
    pub fn new(policy: PolicyEndpoint) -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            policy,
            sessions: BTreeMap::new(),
            requests: BTreeMap::new(),
            tx,
            rx,
            workers: Arc::new(AtomicUsize::new(0)),
            event_messages: Arc::new(AtomicUsize::new(0)),
            closing: 0,
            held: VecDeque::new(),
        }
    }
    /// Asks the policy `operation` on a worker of its own, or holds it while
    /// a session close sent earlier is unanswered (`closing`); false when
    /// too many workers are open.
    #[allow(clippy::too_many_arguments)] // Each worker carries one bounded request and its cancellation owner.
    fn spawn(
        &mut self,
        session: String,
        request: Option<String>,
        call: Option<Message>,
        kind: Kind,
        operation: Call,
        pid: u32,
        cancelled: Arc<AtomicBool>,
    ) -> bool {
        let Some(permit) = CounterPermit::acquire(
            &self.workers,
            2 * gs::MAX_SESSIONS + portal::MAX_PORTAL_REQUESTS,
        ) else {
            return false;
        };
        let work = Work {
            session,
            request,
            call,
            kind,
            operation,
            pid,
            cancelled,
            permit,
        };
        if matches!(kind, Kind::Close) {
            self.closing += 1;
        } else if self.closing > 0 {
            self.held.push_back(work);
            return true;
        }
        self.start(work);
        true
    }
    fn start(&self, work: Work) {
        let Work {
            session,
            request,
            call,
            kind,
            operation,
            pid,
            cancelled,
            permit,
        } = work;
        let policy = self.policy.clone();
        let tx = self.tx.clone();
        let event_messages = self.event_messages.clone();
        thread::spawn(move || {
            let envelope = Envelope {
                service: gs::PORTAL_SERVICE.to_owned(),
                version: 1,
                session: session.clone(),
                call: operation,
            };
            if matches!(kind, Kind::Events) {
                let result = serde_json::to_vec(&envelope)
                    .context("encode shortcut subscription")
                    .and_then(|body| {
                        desktop_service::watch(
                            policy.path(),
                            &body,
                            Some(pid),
                            &cancelled,
                            |bytes| {
                                let reply = serde_json::from_slice(&bytes)
                                    .context("decode shortcut event")?;
                                let queued =
                                    CounterPermit::acquire(&event_messages, gs::MAX_EVENTS)
                                        .context("shortcut event queue is full")?;
                                tx.send(Answer {
                                    session: session.clone(),
                                    request: None,
                                    call: None,
                                    kind,
                                    reply: Ok(reply),
                                    _permit: queued,
                                })
                                .map_err(|_| anyhow::anyhow!("shortcut event consumer closed"))
                            },
                        )
                    });
                let _ = result;
                cancelled.store(true, Ordering::Release);
                drop(permit);
                return;
            }
            let reply = serde_json::to_vec(&envelope)
                .map_err(|e| e.to_string())
                .and_then(|body| {
                    desktop_service::call_cancellable(
                        policy.path(),
                        &body,
                        // A shortcut request hands over no document.
                        None,
                        if matches!(kind, Kind::Close) {
                            None
                        } else {
                            Some(pid)
                        },
                        Duration::from_secs(if matches!(kind, Kind::Bind) { 600 } else { 20 }),
                        &cancelled,
                    )
                    .map_err(|e| e.to_string())
                })
                .and_then(|bytes| serde_json::from_slice(&bytes).map_err(|e| e.to_string()));
            if cancelled.load(Ordering::Acquire) && matches!(kind, Kind::Create | Kind::Bind) {
                let body = serde_json::to_vec(&Envelope {
                    service: gs::PORTAL_SERVICE.to_owned(),
                    version: 1,
                    session: session.clone(),
                    call: Call::Close,
                })
                .unwrap();
                let _ = desktop_service::call(
                    policy.path(),
                    &body,
                    None,
                    None,
                    Duration::from_secs(10),
                );
            }
            let _ = tx.send(Answer {
                session,
                request,
                call,
                kind,
                reply,
                _permit: permit,
            });
        });
    }
    fn end(&mut self, path: &str, notify: bool) -> Vec<Message> {
        let Some(s) = self.sessions.remove(path) else {
            return Vec::new();
        };
        if let Some(cancel) = s.poll {
            cancel.store(true, Ordering::Release);
        }
        self.requests.retain(|_, p| {
            if p.session == path {
                p.cancelled.store(true, Ordering::Release);
                false
            } else {
                true
            }
        });
        self.spawn(
            path.to_owned(),
            None,
            None,
            Kind::Close,
            Call::Close,
            s.pid,
            Arc::new(AtomicBool::new(false)),
        );
        if notify {
            let mut messages = s
                .active
                .into_iter()
                .map(|id| {
                    event_signal(
                        path,
                        &s.owner,
                        Event::Deactivated {
                            id,
                            timestamp: s.timestamp.saturating_add(
                                seeddesk_core::clock::behaviour_since(s.timestamp_observed)
                                    .as_millis()
                                    .min(u128::from(u64::MAX))
                                    as u64,
                            ),
                        },
                    )
                })
                .collect::<Vec<_>>();
            messages.push(closed_signal(path, &s.owner));
            messages
        } else {
            Vec::new()
        }
    }
    pub fn disconnected(&mut self, sender: Option<&str>) {
        let paths = self
            .sessions
            .iter()
            .filter(|(_, s)| sender.is_none_or(|o| s.owner == o))
            .map(|(p, _)| p.clone())
            .collect::<Vec<_>>();
        for p in paths {
            self.end(&p, false);
        }
    }
    pub fn active(&self) -> bool {
        !self.sessions.is_empty() || self.workers.load(Ordering::Acquire) > 0
    }
    pub fn handle(
        &mut self,
        call: &Message,
        pid: Option<u32>,
        used: &mut impl HandleSet,
        external: &BTreeSet<String>,
    ) -> Option<Vec<Message>> {
        let path = call.path.as_deref()?;
        if path == PORTAL_PATH
            && (call.is(PROPERTIES_INTERFACE, "Get") || call.is(PROPERTIES_INTERFACE, "GetAll"))
            && call.body.first().and_then(Value::as_str) == Some(INTERFACE)
        {
            return Some(vec![answer_static_properties(
                call,
                &[("version", Value::Uint32(2))],
                &StaticProperties::unknown_for_all("This shortcut property is not available."),
            )]);
        }
        if self.sessions.contains_key(path) || self.requests.contains_key(path) {
            if call.is(INTROSPECTABLE_INTERFACE, "Introspect") {
                return Some(vec![Message::reply_to(
                    call,
                    vec![Value::Str(
                        if self.sessions.contains_key(path) {
                            SESSION_INTROSPECTION
                        } else {
                            REQUEST_INTROSPECTION
                        }
                        .to_owned(),
                    )],
                )]);
            }
            if call.is(PEER_INTERFACE, "Ping") {
                return Some(vec![Message::reply_to(call, Vec::new())]);
            }
            let owner = self
                .sessions
                .get(path)
                .map(|s| s.owner.as_str())
                .or_else(|| self.requests.get(path).map(|p| p.owner.as_str()));
            if call.sender.as_deref() != owner {
                return Some(vec![not_allowed(
                    call,
                    "This shortcut object belongs to another caller.",
                )]);
            }
            if self.sessions.contains_key(path)
                && (call.is(PROPERTIES_INTERFACE, "Get") || call.is(PROPERTIES_INTERFACE, "GetAll"))
            {
                return Some(vec![session_properties(call)]);
            }
            if (call.is(SESSION_INTERFACE, "Close") && self.sessions.contains_key(path))
                || (call.is(REQUEST_INTERFACE, "Close") && self.requests.contains_key(path))
            {
                if !call.body.is_empty() {
                    return Some(vec![invalid(call, "Close takes no arguments.")]);
                }
                // Listing is an observation of an existing session. Cancelling
                // its request must not revoke that session or end a held action.
                if self
                    .requests
                    .get(path)
                    .is_some_and(|p| matches!(p.kind, Kind::List))
                {
                    self.requests
                        .remove(path)
                        .unwrap()
                        .cancelled
                        .store(true, Ordering::Release);
                    return Some(vec![Message::reply_to(call, Vec::new())]);
                }
                let session = self
                    .requests
                    .get(path)
                    .map(|p| p.session.clone())
                    .unwrap_or_else(|| path.to_owned());
                let mut replies = vec![Message::reply_to(call, Vec::new())];
                replies.extend(self.end(&session, true));
                return Some(replies);
            }
            return Some(vec![unknown_method(call)]);
        }
        if path != PORTAL_PATH || call.interface.as_deref() != Some(INTERFACE) {
            return None;
        }
        let result = self
            .method(call, pid, used, external)
            .unwrap_or_else(|reply| vec![reply]);
        Some(result)
    }
    #[allow(clippy::result_large_err)] // The error is already the complete D-Bus method reply.
    fn method(
        &mut self,
        call: &Message,
        pid: Option<u32>,
        used: &mut impl HandleSet,
        external: &BTreeSet<String>,
    ) -> Result<Vec<Message>, Message> {
        let owner = call
            .sender
            .as_deref()
            .filter(|s| s.starts_with(':') && s.len() <= 128)
            .ok_or_else(|| not_allowed(call, "The application caller could not be identified."))?;
        let member = call.member.as_deref().unwrap_or_default();
        let signature = match member {
            "CreateSession" => "a{sv}",
            "BindShortcuts" => "oa(sa{sv})sa{sv}",
            "ListShortcuts" => "oa{sv}",
            "ConfigureShortcuts" => "osa{sv}",
            _ => return Err(unknown_method(call)),
        };
        if !has_signature(call, signature) {
            return Err(invalid(call, "The shortcut request has invalid arguments."));
        }
        let options = exact_dictionary(call.body.last())
            .filter(|o| matches!(o,Value::Array{items,..} if items.len()<=16))
            .ok_or_else(|| invalid(call, "The shortcut options are invalid."))?;
        let creating = member == "CreateSession";
        let session = if creating {
            let token = option_token(options, "session_handle_token")
                .map_err(|_| invalid(call, "The session token is invalid."))?;
            handle_path(SESSION_PREFIX, owner, &token)
        } else {
            object_path(&call.body[0]).unwrap().to_owned()
        };
        let caller_pid = if creating {
            pid.ok_or_else(|| not_allowed(call, "The bus could not identify the application."))?
        } else {
            let s = self
                .sessions
                .get(&session)
                .filter(|s| s.owner == owner && s.created)
                .ok_or_else(|| {
                    not_allowed(
                        call,
                        "This shortcut session is unavailable or belongs to another caller.",
                    )
                })?;
            s.pid
        };
        let mut actions = Vec::new();
        if member == "BindShortcuts" {
            if self.sessions[&session].bound {
                return Err(not_allowed(
                    call,
                    "Shortcuts can only be bound once in a session.",
                ));
            }
            let Value::Array { items, .. } = &call.body[1] else {
                unreachable!()
            };
            for item in items.iter().take(gs::MAX_ACTIONS + 1) {
                let Value::Struct(fields) = item else {
                    return Err(invalid(call, "The shortcut actions are invalid."));
                };
                if fields.len() != 2 {
                    return Err(invalid(call, "The shortcut actions are invalid."));
                }
                let id = fields[0]
                    .as_str()
                    .ok_or_else(|| invalid(call, "An action identifier is missing."))?;
                let props = exact_dictionary(fields.get(1))
                    .filter(|o| matches!(o,Value::Array{items,..} if items.len()<=16))
                    .ok_or_else(|| invalid(call, "The shortcut action options are invalid."))?;
                let description = props
                    .entry("description")
                    .and_then(Value::as_str)
                    .ok_or_else(|| invalid(call, "An action description is missing."))?;
                let preferred_trigger = match props.entry("preferred_trigger") {
                    None => None,
                    Some(Value::Str(s)) => Some(s.clone()),
                    _ => return Err(invalid(call, "The suggested combination must be text.")),
                };
                actions.push(Action {
                    id: id.to_owned(),
                    description: description.to_owned(),
                    preferred_trigger,
                });
            }
            if !gs::valid_actions(&actions) {
                return Err(invalid(call,"Use distinct action identifiers and valid keyboard combinations, with at most 32 actions."));
            }
        }
        if matches!(member, "BindShortcuts" | "ConfigureShortcuts") {
            let parent = call.body[if member == "BindShortcuts" { 2 } else { 1 }]
                .as_str()
                .unwrap();
            if parent.len() > 512 || parent.chars().any(char::is_control) {
                return Err(invalid(call, "The parent window identifier is invalid."));
            }
        }
        if let Some(token) = options.entry("activation_token") {
            if !matches!(token,Value::Str(s) if s.len()<=4096&&!s.chars().any(char::is_control)) {
                return Err(invalid(call, "The activation token is invalid."));
            }
        }
        if member == "ConfigureShortcuts" {
            if !self.spawn(
                session,
                None,
                Some(call.clone()),
                Kind::Configure,
                Call::Configure,
                caller_pid,
                Arc::new(AtomicBool::new(false)),
            ) {
                return Err(not_allowed(call, "Too many shortcut requests are open."));
            }
            return Ok(Vec::new());
        }
        let token = option_token(options, "handle_token")
            .map_err(|_| invalid(call, "The request token is invalid."))?;
        let request = handle_path(REQUEST_PREFIX, owner, &token);
        if used.contains(&request)
            || external.contains(&request)
            || (creating && (used.contains(&session) || self.sessions.len() >= gs::MAX_SESSIONS))
            || self.requests.len() >= portal::MAX_PORTAL_REQUESTS
        {
            return Err(not_allowed(
                call,
                "This shortcut handle is already used, or too many requests are open.",
            ));
        }
        let (kind, operation) = match member {
            "CreateSession" => (Kind::Create, Call::Create),
            "BindShortcuts" => (
                Kind::Bind,
                Call::Bind {
                    request: request.clone(),
                    actions,
                },
            ),
            _ => (Kind::List, Call::List),
        };
        let cancelled = Arc::new(AtomicBool::new(false));
        if !self.spawn(
            session.clone(),
            Some(request.clone()),
            None,
            kind,
            operation,
            caller_pid,
            cancelled.clone(),
        ) {
            return Err(not_allowed(call, "Too many shortcut requests are open."));
        }
        used.insert(request.clone());
        if creating {
            used.insert(session.clone());
            self.sessions.insert(
                session.clone(),
                Session {
                    owner: owner.to_owned(),
                    pid: caller_pid,
                    created: false,
                    bound: false,
                    sequence: 0,
                    poll: None,
                    active: BTreeSet::new(),
                    timestamp: 0,
                    timestamp_observed: seeddesk_core::clock::behaviour(),
                },
            );
        }
        if member == "BindShortcuts" {
            self.sessions.get_mut(&session).unwrap().bound = true;
        }
        self.requests.insert(
            request.clone(),
            Pending {
                kind,
                owner: owner.to_owned(),
                session,
                cancelled,
            },
        );
        Ok(vec![Message::reply_to(
            call,
            vec![Value::ObjectPath(request)],
        )])
    }
    pub fn poll(&mut self) -> Vec<Message> {
        let mut messages = Vec::new();
        while let Ok(mut answer) = self.rx.try_recv() {
            if matches!(answer.kind, Kind::Close) {
                self.closing = self.closing.saturating_sub(1);
                if self.closing == 0 {
                    // Calls withdrawn while they were held never reach
                    // the policy; their permits end here.
                    let held = std::mem::take(&mut self.held);
                    for work in held {
                        if !work.cancelled.load(Ordering::Acquire) {
                            self.start(work);
                        }
                    }
                }
                continue;
            }
            // Configure has a direct method reply rather than a Request
            // object. Answer it even when Session.Close overtook its worker.
            if let Some(call) = answer.call.take() {
                messages.push(if !self.sessions.contains_key(&answer.session) {
                    not_allowed(&call, "This shortcut session has closed.")
                } else {
                    match answer.reply {
                        Ok(Reply::Accepted { .. }) => Message::reply_to(&call, Vec::new()),
                        Ok(Reply::Refused { reason, .. }) => not_allowed(&call, &reason),
                        _ => not_allowed(&call, "The desktop could not open shortcut settings."),
                    }
                });
                continue;
            }
            let Some(s) = self.sessions.get_mut(&answer.session) else {
                continue;
            };
            if matches!(answer.kind, Kind::Events) {
                match answer.reply {
                    Ok(Reply::Events { sequence, events }) => {
                        s.sequence = sequence;
                        for event in events {
                            match &event {
                                Event::Activated { id, timestamp } => {
                                    s.active.insert(id.clone());
                                    s.timestamp = *timestamp;
                                    s.timestamp_observed = seeddesk_core::clock::behaviour();
                                }
                                Event::Deactivated { id, timestamp } => {
                                    s.active.remove(id);
                                    s.timestamp = *timestamp;
                                    s.timestamp_observed = seeddesk_core::clock::behaviour();
                                }
                                Event::Changed { .. } => {}
                            }
                            messages.push(event_signal(&answer.session, &s.owner, event));
                        }
                    }
                    _ => messages.extend(self.end(&answer.session, true)),
                }
                continue;
            }
            let Some(request) = answer.request else {
                continue;
            };
            let Some(p) = self.requests.remove(&request) else {
                continue;
            };
            if p.cancelled.load(Ordering::Acquire) {
                continue;
            }
            let (code, results) = match answer.reply {
                Ok(Reply::Accepted { shortcuts }) => {
                    if matches!(answer.kind, Kind::Create) {
                        s.created = true;
                        (
                            0,
                            dictionary(vec![(
                                "session_handle",
                                Value::Str(answer.session.clone()),
                            )]),
                        )
                    } else {
                        (0, dictionary(vec![("shortcuts", bound_value(shortcuts))]))
                    }
                }
                Ok(Reply::Refused { cancelled, .. }) => {
                    (if cancelled { 1 } else { 2 }, empty_dictionary())
                }
                _ => (2, empty_dictionary()),
            };
            messages.push(response_signal(&request, &p.owner, code, results));
            if code != 0 && matches!(answer.kind, Kind::Create | Kind::Bind) {
                messages.extend(self.end(&answer.session, true));
            }
        }
        // A broken or cancelled subscription closes its public session. The
        // helper also ends any activation the caller already observed, even
        // when the generation could not deliver a final event.
        let ended = self
            .sessions
            .iter()
            .filter(|(_, s)| s.poll.as_ref().is_some_and(|p| p.load(Ordering::Acquire)))
            .map(|(path, _)| path.clone())
            .collect::<Vec<_>>();
        for path in ended {
            messages.extend(self.end(&path, true));
        }
        let polls = self
            .sessions
            .iter()
            .filter(|(_, s)| s.created && s.poll.is_none())
            .map(|(p, s)| (p.clone(), s.pid, s.sequence))
            .collect::<Vec<_>>();
        for (path, pid, acknowledged) in polls {
            let cancel = Arc::new(AtomicBool::new(false));
            if self.spawn(
                path.clone(),
                None,
                None,
                Kind::Events,
                Call::Events { acknowledged },
                pid,
                cancel.clone(),
            ) {
                self.sessions.get_mut(&path).unwrap().poll = Some(cancel);
            }
        }
        messages
    }
}
fn bound_value(shortcuts: Vec<Bound>) -> Value {
    Value::Array {
        element: "(sa{sv})".to_owned(),
        items: shortcuts
            .into_iter()
            .map(|s| {
                Value::Struct(vec![
                    Value::Str(s.id),
                    dictionary(vec![
                        ("description", Value::Str(s.description)),
                        ("trigger_description", Value::Str(s.trigger_description)),
                    ]),
                ])
            })
            .collect(),
    }
}
fn event_signal(session: &str, owner: &str, event: Event) -> Message {
    let (member, body) = match event {
        Event::Changed { shortcuts } => (
            "ShortcutsChanged",
            vec![
                Value::ObjectPath(session.to_owned()),
                bound_value(shortcuts),
            ],
        ),
        Event::Activated { id, timestamp } => (
            "Activated",
            vec![
                Value::ObjectPath(session.to_owned()),
                Value::Str(id),
                Value::Uint64(timestamp),
                empty_dictionary(),
            ],
        ),
        Event::Deactivated { id, timestamp } => (
            "Deactivated",
            vec![
                Value::ObjectPath(session.to_owned()),
                Value::Str(id),
                Value::Uint64(timestamp),
                empty_dictionary(),
            ],
        ),
    };
    let mut message = Message::signal(PORTAL_PATH, INTERFACE, member).with_body(body);
    message.destination = Some(owner.to_owned());
    message
}

impl Drop for Shortcuts {
    fn drop(&mut self) {
        self.disconnected(None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::portal_dbus::contract_test_support::{
        assert_error_reply, assert_owner_only_close, assert_properties_contract, close_call,
        PropertiesContract,
    };

    const OWNER: &str = ":1.50";
    const SESSION: &str = "/org/freedesktop/portal/desktop/session/1_50/actions";

    fn method(
        path: &str,
        interface: &str,
        member: &str,
        body: Vec<Value>,
        sender: &str,
    ) -> Message {
        crate::test_dbus::object_call(sender, 91, path, interface, member, body)
    }
    fn session() -> Session {
        Session {
            owner: OWNER.into(),
            pid: std::process::id(),
            created: true,
            bound: false,
            sequence: 0,
            poll: None,
            active: BTreeSet::from(["talk".into()]),
            timestamp: 25,
            timestamp_observed: seeddesk_core::clock::behaviour(),
        }
    }

    #[test]
    fn global_shortcuts_properties_signals_signatures_and_owner_lifecycle() {
        let mut service = Shortcuts::new(test_service::endpoint());
        let (mut used, external) = (BTreeSet::new(), BTreeSet::new());
        let contract = PropertiesContract::new(
            OWNER,
            PORTAL_PATH,
            INTERFACE,
            &[("version", Value::Uint32(2))],
        );
        assert_properties_contract(|m| service.handle(m, None, &mut used, &external), &contract);
        for event in [
            Event::Activated {
                id: "talk".into(),
                timestamp: 123,
            },
            Event::Deactivated {
                id: "talk".into(),
                timestamp: 124,
            },
        ] {
            let sig = event_signal(SESSION, OWNER, event);
            assert!(has_signature(&sig, "osta{sv}"));
            assert_eq!(sig.destination.as_deref(), Some(OWNER));
            assert_eq!(sig.path.as_deref(), Some(PORTAL_PATH));
        }
        assert!(has_signature(
            &event_signal(
                SESSION,
                OWNER,
                Event::Changed {
                    shortcuts: Vec::new()
                }
            ),
            "oa(sa{sv})"
        ));

        let pid = Some(std::process::id());
        for member in [
            "CreateSession",
            "BindShortcuts",
            "ListShortcuts",
            "ConfigureShortcuts",
        ] {
            let call = method(
                PORTAL_PATH,
                INTERFACE,
                member,
                vec![Value::Str("bad".into())],
                OWNER,
            );
            let reply = service.handle(&call, pid, &mut used, &external).unwrap();
            assert!(reply.len() == 1 && reply[0].error_name.is_some() && used.is_empty());
        }
        assert!(service.sessions.is_empty() && service.requests.is_empty() && !service.active());

        let mut held = session();
        held.timestamp_observed -= Duration::from_secs(2);
        service.sessions.insert(SESSION.into(), held);
        let reply = assert_owner_only_close(
            |m| service.handle(m, None, &mut used, &external),
            SESSION,
            SESSION_INTERFACE,
            OWNER,
            ":1.51",
            NOT_ALLOWED,
        );
        assert!(service.sessions.is_empty());
        assert_eq!(reply[1].member.as_deref(), Some("Deactivated"));
        assert_eq!(reply[2].member.as_deref(), Some("Closed"));
        assert!(matches!(reply[1].body[2], Value::Uint64(t) if t >= 2025));
        assert!(reply
            .iter()
            .all(|r| r.destination.as_deref() == Some(OWNER)));

        service.sessions.insert(SESSION.into(), session());
        let list_req = format!("{REQUEST_PREFIX}/1_50/list");
        let cancelled = Arc::new(AtomicBool::new(false));
        let pending = Pending {
            kind: Kind::List,
            owner: OWNER.into(),
            session: SESSION.into(),
            cancelled: cancelled.clone(),
        };
        service.requests.insert(list_req.clone(), pending);
        let close = close_call(OWNER, &list_req, REQUEST_INTERFACE);
        let reply = service
            .handle(&close, None, &mut BTreeSet::new(), &external)
            .unwrap();
        assert!(
            reply.len() == 1 && cancelled.load(Ordering::Acquire) && service.requests.is_empty()
        );
        assert_eq!(
            service.sessions[SESSION].active,
            BTreeSet::from(["talk".into()])
        );

        let mut portal = PortalService::new(test_service::endpoint());
        let poll_cancel = Arc::new(AtomicBool::new(false));
        let mut first = session();
        first.poll = Some(poll_cancel.clone());
        portal.shortcuts.sessions.insert(SESSION.into(), first);
        let mut second = session();
        second.owner = ":1.51".into();
        portal
            .shortcuts
            .sessions
            .insert(format!("{SESSION}_second"), second);
        portal.sender_disconnected(OWNER);
        assert!(
            poll_cancel.load(Ordering::Acquire) && !portal.shortcuts.sessions.contains_key(SESSION)
        );
        assert_eq!(portal.shortcuts.sessions.len(), 1);
        assert_eq!(
            portal.shortcuts.sessions.values().next().unwrap().owner,
            ":1.51"
        );
    }

    #[test]
    fn global_shortcuts_close_ordering_withdrawal_and_configuration_replies() {
        let send_accepted = |svc: &Shortcuts, kind: Kind, call: Option<Message>, limit: usize| {
            svc.tx
                .send(Answer {
                    session: SESSION.into(),
                    request: None,
                    call,
                    kind,
                    reply: Ok(Reply::Accepted {
                        shortcuts: Vec::new(),
                    }),
                    _permit: CounterPermit::acquire(&svc.workers, limit).unwrap(),
                })
                .unwrap();
        };

        let mut service = Shortcuts::new(test_service::endpoint());
        let call = method(
            PORTAL_PATH,
            INTERFACE,
            "ConfigureShortcuts",
            Vec::new(),
            OWNER,
        );
        send_accepted(&service, Kind::Configure, Some(call), 1);
        let replies = service.poll();
        assert_error_reply(&replies, NOT_ALLOWED);
        assert_eq!(replies[0].destination.as_deref(), Some(OWNER));
        assert_eq!(service.workers.load(Ordering::Acquire), 0);

        let mut service = Shortcuts::new(test_service::endpoint());
        service.sessions.insert(SESSION.into(), session());
        let (mut used, external) = (BTreeSet::new(), BTreeSet::new());
        let close = close_call(OWNER, SESSION, SESSION_INTERFACE);
        service.handle(&close, None, &mut used, &external).unwrap();
        assert_eq!(service.closing, 1);
        let next = ":1.51";
        let create = method(
            PORTAL_PATH,
            INTERFACE,
            "CreateSession",
            vec![dictionary(vec![
                ("handle_token", Value::Str("create".into())),
                ("session_handle_token", Value::Str("next".into())),
            ])],
            next,
        );
        let pid = Some(std::process::id());
        let reply = service.handle(&create, pid, &mut used, &external).unwrap();
        let Some(Value::ObjectPath(request)) = reply[0].body.first().cloned() else {
            panic!("CreateSession answered no request");
        };
        assert_eq!(service.held.len(), 1);
        let closed = service.rx.recv().unwrap();
        assert!(matches!(closed.kind, Kind::Close));
        service.tx.send(closed).unwrap();
        let mut answered = service.poll();
        assert!(service.held.is_empty());
        if answered.is_empty() {
            let created = service.rx.recv().unwrap();
            assert!(matches!(created.kind, Kind::Create));
            service.tx.send(created).unwrap();
            answered = service.poll();
        }
        let next_session = handle_path(SESSION_PREFIX, next, "next");
        assert_eq!(answered.len(), 2);
        assert_eq!(answered[0].path.as_deref(), Some(request.as_str()));
        assert_eq!(answered[0].body[0], Value::Uint32(2));
        assert_eq!(answered[1].path.as_deref(), Some(next_session.as_str()));
        assert_eq!(answered[1].member.as_deref(), Some("Closed"));
        assert_eq!(answered[1].destination.as_deref(), Some(next));
        assert!(service.sessions.is_empty() && service.requests.is_empty());
        if service.closing > 0 {
            let c = service.rx.recv().unwrap();
            assert!(matches!(c.kind, Kind::Close));
            service.tx.send(c).unwrap();
            assert!(service.poll().is_empty());
        }
        assert_eq!(service.closing, 0);

        let mut service = Shortcuts::new(test_service::endpoint());
        service.closing = 1;
        let cancelled = Arc::new(AtomicBool::new(false));
        let req = Some(format!("{REQUEST_PREFIX}/1_50/list"));
        assert!(service.spawn(
            SESSION.into(),
            req,
            None,
            Kind::List,
            Call::List,
            std::process::id(),
            cancelled.clone()
        ));
        assert_eq!(service.workers.load(Ordering::Acquire), 1);
        cancelled.store(true, Ordering::Release);
        send_accepted(&service, Kind::Close, None, usize::MAX);
        assert!(service.poll().is_empty() && service.held.is_empty());
        assert_eq!(service.workers.load(Ordering::Acquire), 0);
    }
}
