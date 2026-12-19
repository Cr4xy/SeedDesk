//! Public Camera v1 adapter. Request handles share the parent's namespace;
//! permissions and socket lifetime belong to the desktop generation.
use super::*;
use seeddesk_core::camera_portal::*;
use std::os::fd::OwnedFd;

pub const INTERFACE: &str = "org.freedesktop.portal.Camera";
pub const INTROSPECTION: &str = r#"<interface name="org.freedesktop.portal.Camera"><method name="AccessCamera"><arg type="a{sv}" direction="in"/><arg type="o" direction="out"/></method><method name="OpenPipeWireRemote"><arg type="a{sv}" direction="in"/><arg type="h" direction="out"/></method><property name="IsCameraPresent" type="b" access="read"/><property name="version" type="u" access="read"/></interface>"#;
pub type CameraCaller = seeddesk_core::service_principal::DelegatedProcessIdentity;
pub trait Backend: Send + Sync {
    fn start(&self) {}
    fn status(&self) -> Option<(CameraBackendStatus, u64)>;
    fn open(&self, owner: &str, grant: u64) -> Result<BackendRemote, CameraError>;
    fn revoke_owner(&self, owner: &str);
    fn revoke_remote(&self, lease: u64);
}
pub struct BackendRemote {
    pub fd: OwnedFd,
    pub shutdown: OwnedFd,
    pub lease: u64,
    pub epoch: u64,
}
struct Unavailable;
impl Backend for Unavailable {
    fn status(&self) -> Option<(CameraBackendStatus, u64)> {
        Some((CameraBackendStatus::Unavailable, 1))
    }
    fn open(&self, _: &str, _: u64) -> Result<BackendRemote, CameraError> {
        Err(CameraError::BackendUnavailable)
    }
    fn revoke_owner(&self, _: &str) {}
    fn revoke_remote(&self, _: u64) {}
}
struct RemoteGuard {
    backend: Arc<dyn Backend>,
    lease: u64,
}
impl Drop for RemoteGuard {
    fn drop(&mut self) {
        self.backend.revoke_remote(self.lease)
    }
}
fn open_authorized_remote(
    backend: Arc<dyn Backend>,
    owner: &str,
    ticket: CameraOpenTicket,
    cancelled: &AtomicBool,
) -> Result<(BackendRemote, RemoteGuard), CameraError> {
    let remote = backend.open(owner, ticket.grant)?;
    let guard = RemoteGuard {
        backend: backend.clone(),
        lease: remote.lease,
    };
    if cancelled.load(Ordering::Acquire) {
        return Err(CameraError::Cancelled);
    }
    if remote.epoch != ticket.backend_epoch
        || Some(remote.epoch) != backend.status().map(|status| status.1)
    {
        return Err(CameraError::Stale);
    }
    Ok((remote, guard))
}
struct Pending {
    owner: String,
    cancelled: Arc<AtomicBool>,
}
struct WatchLife {
    cancelled: Arc<AtomicBool>,
    finished: Arc<AtomicBool>,
}
struct Opening {
    finished: Arc<AtomicBool>,
    owner: String,
    call: Option<Message>,
    cancelled: Arc<AtomicBool>,
}
enum Answer {
    Access {
        path: String,
        reply: Result<CameraReply, CameraError>,
    },
    Open {
        id: u64,
        reply: Result<OwnedFd, CameraError>,
    },
    Ended {
        id: u64,
    },
}
#[derive(Clone)]
struct AnswerSender {
    tx: Sender<Answer>,
    wake: Option<Arc<crate::camera_observer::Wake>>,
}
impl AnswerSender {
    fn send(&self, answer: Answer) -> Result<(), mpsc::SendError<Answer>> {
        self.tx.send(answer)?;
        self.notify();
        Ok(())
    }
    fn notify(&self) {
        if let Some(wake) = &self.wake {
            wake.signal();
        }
    }
}
pub struct Camera {
    policy: PolicyEndpoint,
    backend: Arc<dyn Backend>,
    requests: BTreeMap<String, Pending>,
    owners: BTreeMap<String, CameraCaller>,
    owner_watches: BTreeMap<String, Vec<WatchLife>>,
    openings: BTreeMap<u64, Opening>,
    next_open: u64,
    workers: Arc<AtomicUsize>,
    tx: AnswerSender,
    wake: Option<Arc<crate::camera_observer::Wake>>,
    property_waiters: Vec<Message>,
    present: Option<bool>,
    rx: Receiver<Answer>,
}
impl Camera {
    pub fn new(policy: PolicyEndpoint) -> Self {
        let wake = crate::camera_observer::Wake::new().ok();
        #[cfg(test)]
        let backend: Arc<dyn Backend> = Arc::new(Unavailable);
        #[cfg(not(test))]
        let backend: Arc<dyn Backend> = wake
            .as_ref()
            .map(|wake| NativeBackend::new(wake.clone()))
            .map_or_else(
                || Arc::new(Unavailable) as Arc<dyn Backend>,
                |backend| Arc::new(backend),
            );
        Self::with_backend_and_wake(policy, backend, wake)
    }
    #[cfg(test)]
    fn with_backend(policy: PolicyEndpoint, backend: Arc<dyn Backend>) -> Self {
        Self::with_backend_and_wake(policy, backend, crate::camera_observer::Wake::new().ok())
    }
    fn with_backend_and_wake(
        policy: PolicyEndpoint,
        backend: Arc<dyn Backend>,
        wake: Option<Arc<crate::camera_observer::Wake>>,
    ) -> Self {
        let (tx, rx) = mpsc::channel();
        let tx = AnswerSender {
            tx,
            wake: wake.clone(),
        };
        Self {
            property_waiters: vec![],
            present: None,
            wake,
            policy,
            backend,
            requests: BTreeMap::new(),
            owners: BTreeMap::new(),
            owner_watches: BTreeMap::new(),
            openings: BTreeMap::new(),
            next_open: 1,
            workers: Arc::new(AtomicUsize::new(0)),
            tx,
            rx,
        }
    }
    pub fn pending(&self) -> bool {
        !self.property_waiters.is_empty()
            || !self.requests.is_empty()
            || self.openings.values().any(|p| p.call.is_some())
    }
    pub fn handle(
        &mut self,
        call: &Message,
        caller: Option<CameraCaller>,
        used: &mut impl HandleSet,
        external: &BTreeSet<String>,
    ) -> Option<Vec<Message>> {
        self.prune_finished();
        if call.path.as_deref() == Some(PORTAL_PATH) {
            if call.interface.as_deref() == Some(INTERFACE) {
                return Some(match call.member.as_deref() {
                    Some("AccessCamera") => {
                        self.backend.start();
                        vec![self.access(call, caller, used, external)]
                    }
                    Some("OpenPipeWireRemote") => {
                        self.backend.start();
                        self.open(call, caller)
                    }
                    _ => vec![unknown_method(call)],
                });
            }
            if (call.is(PROPERTIES_INTERFACE, "Get") || call.is(PROPERTIES_INTERFACE, "GetAll"))
                && call.body.first().and_then(Value::as_str) == Some(INTERFACE)
            {
                return Some(self.properties(call));
            }
        }
        let path = call.path.as_deref()?;
        if !self.requests.contains_key(path) {
            return None;
        }
        if call.is(INTROSPECTABLE_INTERFACE, "Introspect") && has_signature(call, "") {
            return Some(vec![Message::reply_to(
                call,
                vec![Value::Str(REQUEST_INTROSPECTION.into())],
            )]);
        }
        if call.is(PEER_INTERFACE, "Ping") && has_signature(call, "") {
            return Some(vec![Message::reply_to(call, vec![])]);
        }
        if call.interface.as_deref() == Some(REQUEST_INTERFACE) {
            if !call.is(REQUEST_INTERFACE, "Close") || !has_signature(call, "") {
                return Some(vec![invalid(call, "Close requires no arguments")]);
            }
            if self.requests[path].owner != call.sender.as_deref().unwrap_or("") {
                return Some(vec![not_allowed(
                    call,
                    "this request belongs to another caller",
                )]);
            }
            let p = self.requests.remove(path).expect("owned request");
            p.cancelled.store(true, Ordering::Release);
            // Closing its exact service connection withdraws the prompt. No
            // Response is emitted by Request.Close, including late results.
            return Some(vec![Message::reply_to(call, vec![])]);
        }
        None
    }
    fn access(
        &mut self,
        call: &Message,
        caller: Option<CameraCaller>,
        used: &mut impl HandleSet,
        external: &BTreeSet<String>,
    ) -> Message {
        if !has_signature(call, "a{sv}") {
            return invalid(call, "AccessCamera requires one option dictionary");
        }
        let Some(options) = exact_dictionary(call.body.first()) else {
            return invalid(call, "Camera options are invalid");
        };
        if options.as_array().is_none_or(|v| v.len() > 32) {
            return invalid(call, "Camera options exceed their bound");
        }
        let Some(owner) = call.sender.as_deref().filter(|s| valid_camera_sender(s)) else {
            return invalid(call, "the bus did not identify the caller");
        };
        let Some(caller) = caller.filter(|c| c.pid != 0 && c.start_ticks != 0) else {
            return not_allowed(call, "the caller could not be authenticated");
        };
        let token = match option_token(options, "handle_token") {
            Ok(token) => token,
            _ => return invalid(call, "handle_token is invalid"),
        };
        let Some(path) = camera_request_path(owner, &token) else {
            return invalid(call, "handle_token is invalid");
        };
        if used.contains(&path) || external.contains(&path) {
            return invalid(call, "the request handle was already used");
        }
        if self.requests.len() >= MAX_CAMERA_REQUESTS
            || self.owners.len() >= MAX_CAMERA_GRANTS && !self.owners.contains_key(owner)
        {
            return not_allowed(call, "the Camera request limit was reached");
        }
        let Some(permit) = CounterPermit::acquire(&self.workers, MAX_CAMERA_REQUESTS) else {
            return not_allowed(call, "the Camera worker limit was reached");
        };
        used.insert(path.clone());
        self.owners.insert(owner.into(), caller);
        let cancelled = Arc::new(AtomicBool::new(false));
        let finished = Arc::new(AtomicBool::new(false));
        self.owner_watches
            .entry(owner.into())
            .or_default()
            .push(WatchLife {
                cancelled: cancelled.clone(),
                finished: finished.clone(),
            });
        self.requests.insert(
            path.clone(),
            Pending {
                owner: owner.into(),
                cancelled: cancelled.clone(),
            },
        );
        let policy = self.policy.clone();
        let tx = self.tx.clone();
        let sender = owner.to_owned();
        let handle = path.clone();
        thread::spawn(move || {
            let _permit = permit;
            let body = encode_camera(&CameraRequest::new(CameraCall::Access {
                sender,
                request_handle: handle.clone(),
            }));
            let mut sent = false;
            let work = body.and_then(|body| {
                watch_policy(&policy, &body, None, caller, &cancelled, |bytes| {
                    if !sent {
                        sent = true;
                        let reply = decode_camera(&bytes);
                        let _ = tx.send(Answer::Access {
                            path: handle.clone(),
                            reply,
                        });
                    }
                    Ok(())
                })
            });
            if !sent {
                let _ = tx.send(Answer::Access {
                    path: handle,
                    reply: Err(work.err().unwrap_or(CameraError::BackendUnavailable)),
                });
            }
            finished.store(true, Ordering::Release);
            tx.notify();
        });
        Message::reply_to(call, vec![Value::ObjectPath(path)])
    }
    fn open(&mut self, call: &Message, caller: Option<CameraCaller>) -> Vec<Message> {
        if !has_signature(call, "a{sv}")
            || exact_dictionary(call.body.first())
                .and_then(Value::as_array)
                .is_none_or(|v| v.len() > 32)
        {
            return vec![invalid(
                call,
                "OpenPipeWireRemote requires one option dictionary",
            )];
        }
        let Some(owner) = call.sender.clone().filter(|s| valid_camera_sender(s)) else {
            return vec![invalid(call, "the bus did not identify the caller")];
        };
        let Some(caller) = caller.filter(|c| c.pid != 0 && c.start_ticks != 0) else {
            return vec![not_allowed(call, "the caller could not be authenticated")];
        };
        let Some(permit) = CounterPermit::acquire(&self.workers, MAX_CAMERA_REQUESTS) else {
            return vec![not_allowed(call, "the Camera worker limit was reached")];
        };
        if self.openings.len() >= MAX_CAMERA_REMOTES || self.next_open == u64::MAX {
            return vec![not_allowed(call, "the Camera remote limit was reached")];
        }
        let id = self.next_open;
        self.next_open += 1;
        let cancelled = Arc::new(AtomicBool::new(false));
        let finished = Arc::new(AtomicBool::new(false));
        self.openings.insert(
            id,
            Opening {
                finished: finished.clone(),
                owner: owner.clone(),
                call: Some(call.clone()),
                cancelled: cancelled.clone(),
            },
        );
        let backend = self.backend.clone();
        let policy = self.policy.clone();
        let tx = self.tx.clone();
        thread::spawn(move || {
            let _permit = permit;
            let mut sent = false;
            let body = encode_camera(&CameraRequest::new(CameraCall::AuthorizeOpen {
                sender: owner.clone(),
            }));
            let mut authorized = false;
            let work = body.and_then(|body| {
                watch_policy(&policy, &body, None, caller, &cancelled, |bytes| {
                    let ticket = match decode_camera::<CameraReply>(&bytes)? {
                        CameraReply::Open { ticket } if !authorized => {
                            authorized = true;
                            ticket
                        }
                        CameraReply::Refused { reason } => return Err(reason),
                        _ => return Err(CameraError::InvalidArgument),
                    };
                    let (remote, _guard) =
                        open_authorized_remote(backend.clone(), &owner, ticket, &cancelled)?;
                    let body = encode_camera(&CameraRequest::new(CameraCall::CommitRemote {
                        sender: owner.clone(),
                        ticket,
                    }))?;
                    let mut fd = Some(remote.fd);
                    watch_policy(
                        &policy,
                        &body,
                        Some(&remote.shutdown),
                        caller,
                        &cancelled,
                        |bytes| match decode_camera::<CameraReply>(&bytes)? {
                            CameraReply::RemoteReady if !sent => {
                                if cancelled.load(Ordering::Acquire) {
                                    return Err(CameraError::Cancelled);
                                }
                                sent = true;
                                let _ = tx.send(Answer::Open {
                                    id,
                                    reply: Ok(fd.take().expect("one remote handoff")),
                                });
                                Ok(())
                            }
                            CameraReply::Refused { reason } => Err(reason),
                            _ => Err(CameraError::InvalidArgument),
                        },
                    )
                })
            });
            if sent {
                let _ = tx.send(Answer::Ended { id });
            } else {
                let _ = tx.send(Answer::Open {
                    id,
                    reply: Err(work.err().unwrap_or(CameraError::BackendUnavailable)),
                });
            }
            finished.store(true, Ordering::Release);
            tx.notify();
        });
        vec![]
    }
    pub fn poll(&mut self) -> Vec<Message> {
        if let Some(wake) = &self.wake {
            wake.drain();
        }
        let mut messages = vec![];
        if let Some((status, _)) = self.backend.status() {
            let present = status == CameraBackendStatus::Ready;
            if self.present.is_some_and(|old| old != present) {
                messages.push(
                    Message::signal(PORTAL_PATH, PROPERTIES_INTERFACE, "PropertiesChanged")
                        .with_body(vec![
                            Value::Str(INTERFACE.into()),
                            dictionary(vec![("IsCameraPresent", Value::Bool(present))]),
                            Value::Array {
                                element: "s".into(),
                                items: vec![],
                            },
                        ]),
                );
            }
            self.present = Some(present);
            messages.extend(
                std::mem::take(&mut self.property_waiters)
                    .iter()
                    .map(|call| Self::property_reply(call, status)),
            );
        }
        while let Ok(answer) = self.rx.try_recv() {
            match answer {
                Answer::Access { path, reply, .. } => {
                    let Some(p) = self.requests.remove(&path) else {
                        continue;
                    };
                    if p.cancelled.load(Ordering::Acquire) {
                        continue;
                    }
                    let (code, results) = match reply {
                        Ok(CameraReply::Allowed { .. })
                            if self.owner_watches.get(&p.owner).is_some_and(|watches| {
                                watches.iter().any(|w| {
                                    !w.cancelled.load(Ordering::Acquire)
                                        && !w.finished.load(Ordering::Acquire)
                                })
                            }) =>
                        {
                            (RESPONSE_SUCCESS, empty_dictionary())
                        }
                        Ok(CameraReply::Allowed { .. }) => (
                            RESPONSE_CANCELLED,
                            dictionary(vec![("error", Value::Str("stale".into()))]),
                        ),
                        Ok(CameraReply::Cancelled) | Err(CameraError::Cancelled) => {
                            (RESPONSE_CANCELLED, empty_dictionary())
                        }
                        Ok(CameraReply::Refused {
                            reason: CameraError::Denied,
                        })
                        | Err(CameraError::Denied) => (
                            RESPONSE_CANCELLED,
                            dictionary(vec![("error", Value::Str("denied".into()))]),
                        ),
                        Ok(CameraReply::Refused { reason }) | Err(reason) => (
                            RESPONSE_OTHER,
                            dictionary(vec![("error", Value::Str(error_id(reason).into()))]),
                        ),
                        _ => (RESPONSE_OTHER, empty_dictionary()),
                    };
                    messages.push(response_signal(&path, &p.owner, code, results));
                }
                Answer::Open { id, reply } => {
                    let Some(p) = self.openings.get_mut(&id) else {
                        continue;
                    };
                    if p.cancelled.load(Ordering::Acquire) {
                        continue;
                    }
                    let Some(call) = p.call.take() else { continue };
                    match reply {
                        Ok(fd) => {
                            let mut message = Message::reply_to(&call, vec![]);
                            match message.attach_unix_fd(fd) {
                                Ok(value) => {
                                    message.body = vec![value];
                                    messages.push(message)
                                }
                                Err(_) => {
                                    p.cancelled.store(true, Ordering::Release);
                                    messages.push(not_allowed(
                                        &call,
                                        "the Camera remote could not be returned",
                                    ))
                                }
                            }
                        }
                        Err(reason) => {
                            p.cancelled.store(true, Ordering::Release);
                            messages.push(Message::error_to(
                                &call,
                                dbus_error(reason),
                                error_detail(reason),
                            ))
                        }
                    }
                }
                Answer::Ended { id } => {
                    self.openings.remove(&id);
                }
            }
        }
        self.prune_finished();
        messages
    }
    fn prune_finished(&mut self) {
        self.owner_watches.retain(|_, watches| {
            watches.retain(|w| {
                !w.finished.load(Ordering::Acquire) && !w.cancelled.load(Ordering::Acquire)
            });
            !watches.is_empty()
        });
        self.owners
            .retain(|owner, _| self.owner_watches.contains_key(owner));
        self.openings
            .retain(|_, p| p.call.is_some() || !p.finished.load(Ordering::Acquire));
    }
    pub fn disconnected(&mut self, owner: Option<&str>) {
        self.property_waiters
            .retain(|call| owner.is_some_and(|owner| call.sender.as_deref() != Some(owner)));
        let owners = self
            .owners
            .keys()
            .chain(self.requests.values().map(|p| &p.owner))
            .chain(self.openings.values().map(|p| &p.owner))
            .filter(|s| owner.is_none_or(|o| o == s.as_str()))
            .cloned()
            .collect::<BTreeSet<_>>();
        for sender in owners {
            self.backend.revoke_owner(&sender);
            if let Some(watches) = self.owner_watches.remove(&sender) {
                for watch in watches {
                    watch.cancelled.store(true, Ordering::Release)
                }
            }
            self.requests.retain(|_, p| {
                let keep = p.owner != sender;
                if !keep {
                    p.cancelled.store(true, Ordering::Release)
                }
                keep
            });
            self.openings.retain(|_, p| {
                let keep = p.owner != sender;
                if !keep {
                    p.cancelled.store(true, Ordering::Release)
                }
                keep
            });
            self.owners.remove(&sender);
        }
    }
    pub fn wake_descriptor(&self) -> Option<std::os::fd::BorrowedFd<'_>> {
        self.wake.as_ref().map(|wake| wake.fd())
    }
    fn properties(&mut self, call: &Message) -> Vec<Message> {
        if !(call.is(PROPERTIES_INTERFACE, "Get") && has_signature(call, "ss")
            || call.is(PROPERTIES_INTERFACE, "GetAll") && has_signature(call, "s"))
        {
            return vec![invalid(call, "Camera properties have an invalid signature")];
        }
        if call.is(PROPERTIES_INTERFACE, "Get") {
            match call.body.get(1).and_then(Value::as_str) {
                Some("version") => {
                    return vec![Self::property_reply(call, CameraBackendStatus::Unavailable)]
                }
                Some("IsCameraPresent") => {}
                _ => {
                    return vec![Message::error_to(
                        call,
                        UNKNOWN_PROPERTY,
                        "the Camera has no such property",
                    )]
                }
            }
        }
        self.backend.start();
        match self.backend.status() {
            Some((status, _)) => vec![Self::property_reply(call, status)],
            None if self.property_waiters.len() < MAX_CAMERA_REQUESTS => {
                self.property_waiters.push(call.clone());
                vec![]
            }
            None => vec![not_allowed(
                call,
                "the Camera discovery request limit was reached",
            )],
        }
    }
    fn property_reply(call: &Message, status: CameraBackendStatus) -> Message {
        answer_static_properties(
            call,
            &[
                ("version", Value::Uint32(CAMERA_VERSION)),
                (
                    "IsCameraPresent",
                    Value::Bool(status == CameraBackendStatus::Ready),
                ),
            ],
            &StaticProperties::simple(
                "the Camera has no such property",
                INVALID_ARGUMENT,
                "Camera properties have an invalid signature",
            ),
        )
    }
}
impl Drop for Camera {
    fn drop(&mut self) {
        self.disconnected(None)
    }
}
fn error_id(reason: CameraError) -> &'static str {
    match reason {
        CameraError::NoCamera => "no_camera",
        CameraError::BackendUnavailable => "backend_unavailable",
        CameraError::NewLoginNeeded => "new_login_needed",
        CameraError::Denied => "denied",
        CameraError::Cancelled => "cancelled",
        CameraError::Stale => "stale",
        CameraError::InvalidArgument => "invalid_argument",
        CameraError::NotAllowed => "not_allowed",
        CameraError::LimitReached => "limit_reached",
        CameraError::PersistenceFailed => "persistence_failed",
    }
}
fn dbus_error(reason: CameraError) -> &'static str {
    match reason {
        CameraError::InvalidArgument => INVALID_ARGUMENT,
        CameraError::BackendUnavailable | CameraError::NoCamera | CameraError::NewLoginNeeded => {
            "org.freedesktop.portal.Error.Failed"
        }
        _ => NOT_ALLOWED,
    }
}
fn watch_policy(
    policy: &PolicyEndpoint,
    body: &[u8],
    fd: Option<&OwnedFd>,
    caller: CameraCaller,
    cancelled: &AtomicBool,
    mut receive: impl FnMut(Vec<u8>) -> Result<(), CameraError>,
) -> Result<(), CameraError> {
    let mut refusal = None;
    let result = desktop_service::watch_with_descriptor_as_process(
        policy.path(),
        body,
        fd,
        Some(caller),
        cancelled,
        |bytes| {
            receive(bytes).map_err(|reason| {
                refusal = Some(reason);
                anyhow::anyhow!("Camera subscription refused: {}", error_id(reason))
            })
        },
    );
    result.map_err(|_| {
        refusal.unwrap_or_else(|| {
            if cancelled.load(Ordering::Acquire) {
                CameraError::Cancelled
            } else {
                CameraError::BackendUnavailable
            }
        })
    })
}

#[cfg(not(test))]
struct NativeBackend {
    observer: Mutex<Option<Arc<crate::camera_observer::Observer>>>,
    wake: Arc<crate::camera_observer::Wake>,
    failed: AtomicBool,
}
#[cfg(not(test))]
impl NativeBackend {
    fn new(wake: Arc<crate::camera_observer::Wake>) -> Self {
        Self {
            observer: Mutex::new(None),
            wake,
            failed: AtomicBool::new(false),
        }
    }
    fn holder(&self) -> Option<Arc<crate::camera_observer::Observer>> {
        self.observer
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }
}
#[cfg(not(test))]
impl Backend for NativeBackend {
    fn start(&self) {
        let mut holder = self.observer.lock().unwrap_or_else(|p| p.into_inner());
        if holder.is_none() && !self.failed.load(Ordering::Acquire) {
            match crate::camera_observer::Observer::new(self.wake.clone()) {
                Ok(observer) => *holder = Some(Arc::new(observer)),
                Err(_) => {
                    self.failed.store(true, Ordering::Release);
                    self.wake.signal();
                }
            }
        }
    }
    fn status(&self) -> Option<(CameraBackendStatus, u64)> {
        if self.failed.load(Ordering::Acquire) {
            Some((CameraBackendStatus::Unavailable, 0))
        } else {
            self.holder().and_then(|observer| observer.snapshot())
        }
    }
    fn open(&self, owner: &str, grant: u64) -> Result<BackendRemote, CameraError> {
        use crate::camera_pipewire::{CameraError as NativeError, CameraGrant, CameraScope};
        let observer = self.holder().ok_or(CameraError::BackendUnavailable)?;
        if !observer.valid() {
            return Err(CameraError::BackendUnavailable);
        }
        let mut native = observer.native.lock().unwrap_or_else(|p| p.into_inner());
        if !observer.valid() {
            return Err(CameraError::BackendUnavailable);
        }
        let remote = native
            .open_remote(CameraGrant {
                owner: owner.into(),
                grant: grant.to_string(),
                scope: CameraScope::All,
            })
            .map_err(|reason| match reason {
                NativeError::NoCamera => CameraError::NoCamera,
                NativeError::NewLogin => CameraError::NewLoginNeeded,
                #[cfg(test)]
                NativeError::StaleScope => CameraError::Stale,
                NativeError::Capacity => CameraError::LimitReached,
                _ => CameraError::BackendUnavailable,
            })?;
        if !observer.opened(remote.epoch) {
            native.revoke_lease(remote.lease);
            return Err(CameraError::BackendUnavailable);
        }
        Ok(BackendRemote {
            fd: remote.fd,
            shutdown: remote.shutdown,
            lease: remote.lease,
            epoch: remote.epoch,
        })
    }
    fn revoke_owner(&self, owner: &str) {
        if let Some(observer) = self.holder() {
            let locked = observer.native.try_lock();
            if let Ok(mut native) = locked {
                native.revoke_owner(owner);
            }
        }
    }
    fn revoke_remote(&self, lease: u64) {
        if let Some(observer) = self.holder() {
            observer
                .native
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .revoke_lease(lease);
        }
    }
}

fn error_detail(reason: CameraError) -> &'static str {
    match reason {
        CameraError::Denied => "Camera access was denied.",
        CameraError::NoCamera => "No camera is connected.",
        CameraError::BackendUnavailable => "The camera service is unavailable.",
        CameraError::NewLoginNeeded => {
            "The camera can be used after logging out and logging back in once."
        }
        CameraError::Cancelled => "The camera request was cancelled.",
        CameraError::Stale => "Camera access changed. Request access again.",
        CameraError::InvalidArgument => "The camera request is invalid.",
        CameraError::NotAllowed => "Camera access is not allowed for this caller.",
        CameraError::LimitReached => "The camera service has reached its connection limit.",
        CameraError::PersistenceFailed => "The camera choice could not be saved. Previous remembered permissions may still apply after restarting.",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dbus::MessageKind;
    use crate::portal_dbus::contract_test_support::{
        assert_error_reply, assert_owner_only_close, assert_properties_contract,
        assert_single_error, PropertiesContract,
    };

    struct Mock {
        socket: OwnedFd,
        epoch: u64,
    }
    impl Backend for Mock {
        fn status(&self) -> Option<(CameraBackendStatus, u64)> {
            Some((CameraBackendStatus::Ready, self.epoch))
        }
        fn open(&self, _: &str, _: u64) -> Result<BackendRemote, CameraError> {
            Ok(BackendRemote {
                fd: self.socket.try_clone().unwrap(),
                shutdown: self.socket.try_clone().unwrap(),
                lease: 1,
                epoch: self.epoch,
            })
        }
        fn revoke_owner(&self, _: &str) {
            seeddesk_core::socket_end::end_socket(&self.socket)
        }
        fn revoke_remote(&self, _: u64) {
            seeddesk_core::socket_end::end_socket(&self.socket)
        }
    }

    fn adapter() -> Camera {
        Camera::new(test_service::endpoint())
    }
    fn call(member: &str, body: Vec<Value>) -> Message {
        crate::test_dbus::portal_call(":1.20", 1, INTERFACE, member, body)
    }

    #[test]
    fn camera_properties_hotplug_and_lazy_observation_contracts() {
        struct Lazy {
            started: AtomicBool,
            starts: AtomicUsize,
        }
        impl Backend for Lazy {
            fn start(&self) {
                if !self.started.swap(true, Ordering::AcqRel) {
                    self.starts.fetch_add(1, Ordering::AcqRel);
                }
            }
            fn status(&self) -> Option<(CameraBackendStatus, u64)> {
                self.started
                    .load(Ordering::Acquire)
                    .then_some((CameraBackendStatus::NoCamera, 7))
            }
            fn open(&self, _: &str, _: u64) -> Result<BackendRemote, CameraError> {
                Err(CameraError::NoCamera)
            }
            fn revoke_owner(&self, _: &str) {}
            fn revoke_remote(&self, _: u64) {}
        }
        let backend = Arc::new(Lazy {
            started: AtomicBool::new(false),
            starts: AtomicUsize::new(0),
        });
        let mut lazy_cam = Camera::with_backend(test_service::endpoint(), backend.clone());
        assert!(lazy_cam.poll().is_empty());
        let ver = crate::test_dbus::property_get(":1.20", 1, PORTAL_PATH, INTERFACE, "version");
        assert_eq!(
            lazy_cam.properties(&ver)[0].body,
            vec![Value::Variant(Box::new(Value::Uint32(1)))]
        );
        assert_eq!(backend.starts.load(Ordering::Acquire), 0);
        let base_props = PropertiesContract {
            malformed_error: Some(INVALID_ARGUMENT),
            ..PropertiesContract::new(
                ":1.20",
                PORTAL_PATH,
                INTERFACE,
                &[
                    ("version", Value::Uint32(1)),
                    ("IsCameraPresent", Value::Bool(false)),
                ],
            )
        };
        let lazy_props = PropertiesContract {
            unknown_properties: &["Unknown"],
            ..base_props
        };
        assert_properties_contract(|m| Some(lazy_cam.properties(m)), &lazy_props);
        assert!(lazy_cam.poll().is_empty() && backend.starts.load(Ordering::Acquire) == 1);

        let mut cam = adapter();
        assert_properties_contract(|m| Some(cam.properties(m)), &base_props);

        // Cold presence defers Get until ready, then publishes hotplug PropertiesChanged signals.
        struct Presence(AtomicUsize);
        impl Backend for Presence {
            fn status(&self) -> Option<(CameraBackendStatus, u64)> {
                match self.0.load(Ordering::Acquire) {
                    0 => None,
                    1 => Some((CameraBackendStatus::NoCamera, 1)),
                    2 => Some((CameraBackendStatus::Ready, 1)),
                    _ => Some((CameraBackendStatus::Unavailable, 1)),
                }
            }
            fn open(&self, _: &str, _: u64) -> Result<BackendRemote, CameraError> {
                Err(CameraError::BackendUnavailable)
            }
            fn revoke_owner(&self, _: &str) {}
            fn revoke_remote(&self, _: u64) {}
        }
        let presence = Arc::new(Presence(AtomicUsize::new(0)));
        let mut cam = Camera::with_backend(test_service::endpoint(), presence.clone());
        let get_present =
            crate::test_dbus::property_get(":1.20", 1, PORTAL_PATH, INTERFACE, "IsCameraPresent");
        assert!(cam.properties(&get_present).is_empty() && cam.pending() && cam.poll().is_empty());
        assert_eq!(
            cam.properties(&ver)[0].body,
            vec![Value::Variant(Box::new(Value::Uint32(1)))]
        );
        presence.0.store(1, Ordering::Release);
        cam.wake.as_ref().unwrap().signal();
        let msgs = cam.poll();
        assert!(msgs.len() == 1 && !cam.pending());
        assert_eq!(msgs[0].body, [Value::Variant(Box::new(Value::Bool(false)))]);
        for val in [2, 3] {
            presence.0.store(val, Ordering::Release);
            cam.wake.as_ref().unwrap().signal();
            let msgs = cam.poll();
            assert_eq!(msgs.len(), 1);
            assert_eq!(msgs[0].kind, MessageKind::Signal);
            assert_eq!(msgs[0].member.as_deref(), Some("PropertiesChanged"));
            assert_eq!(msgs[0].body[0], Value::Str(INTERFACE.into()));
            assert_eq!(
                msgs[0].body[1].entry("IsCameraPresent"),
                Some(&Value::Bool(val == 2))
            );
            assert!(msgs[0].destination.is_none() && cam.poll().is_empty());
        }
        presence.0.store(0, Ordering::Release);
        for _ in 0..MAX_CAMERA_REQUESTS {
            assert!(cam.properties(&get_present).is_empty());
        }
        assert_error_reply(&cam.properties(&get_present), NOT_ALLOWED);
        cam.disconnected(Some(":1.20"));
        presence.0.store(2, Ordering::Release);
        assert!(
            cam.poll().iter().all(|m| m.kind == MessageKind::Signal)
                && cam.property_waiters.is_empty()
        );
    }

    #[test]
    fn camera_remote_guards_authority_tickets_and_open_validation() {
        use std::{io::Read, os::unix::net::UnixStream};
        for handed_off in [false, true] {
            let (socket, mut peer) = UnixStream::pair().unwrap();
            peer.set_nonblocking(true).unwrap();
            let backend: Arc<dyn Backend> = Arc::new(Mock {
                socket: socket.into(),
                epoch: 1,
            });
            let remote = backend.open("owner", 1).unwrap();
            let guard = RemoteGuard {
                backend: backend.clone(),
                lease: remote.lease,
            };
            let mut msg = Message::reply_to(
                &call("OpenPipeWireRemote", vec![empty_dictionary()]),
                vec![],
            );
            if handed_off {
                let v = msg.attach_unix_fd(remote.fd).unwrap();
                msg.body = vec![v];
            } else {
                drop(remote.fd);
            }
            drop(guard);
            let mut byte = [0];
            assert_eq!(peer.read(&mut byte).unwrap(), 0);
        }

        let (socket, mut peer) = UnixStream::pair().unwrap();
        peer.set_nonblocking(true).unwrap();
        let backend: Arc<dyn Backend> = Arc::new(Mock {
            socket: socket.into(),
            epoch: 2,
        });
        let ticket = CameraOpenTicket {
            id: 1,
            grant: 1,
            revision: 1,
            backend_epoch: 1,
        };
        assert!(matches!(
            open_authorized_remote(backend, ":1.20", ticket, &AtomicBool::new(false)),
            Err(CameraError::Stale)
        ));
        let mut byte = [0];
        assert_eq!(peer.read(&mut byte).unwrap(), 0);

        let mut cam = adapter();
        let wrong = call(
            "OpenPipeWireRemote",
            vec![
                Value::ObjectPath("/foreign/session".into()),
                empty_dictionary(),
            ],
        );
        assert_error_reply(
            &cam.open(
                &wrong,
                Some(CameraCaller {
                    pid: 1,
                    start_ticks: 1,
                }),
            ),
            INVALID_ARGUMENT,
        );
        assert_error_reply(
            &cam.open(&call("OpenPipeWireRemote", vec![empty_dictionary()]), None),
            NOT_ALLOWED,
        );
        assert!(cam.openings.is_empty());
    }

    #[test]
    fn camera_access_close_namespace_and_refusal_outcome_contracts() {
        // Watch completion preserves terminal denial & retires inventory.
        let mut cam = adapter();
        let path = camera_request_path(":1.20", "denied").unwrap();
        let cancelled = Arc::new(AtomicBool::new(false));
        cam.requests.insert(
            path.clone(),
            Pending {
                owner: ":1.20".into(),
                cancelled: cancelled.clone(),
            },
        );
        cam.owners.insert(
            ":1.20".into(),
            CameraCaller {
                pid: 1,
                start_ticks: 1,
            },
        );
        cam.owner_watches.insert(
            ":1.20".into(),
            vec![WatchLife {
                cancelled: cancelled.clone(),
                finished: Arc::new(AtomicBool::new(true)),
            }],
        );
        cam.tx
            .send(Answer::Access {
                path,
                reply: Ok(CameraReply::Refused {
                    reason: CameraError::Denied,
                }),
            })
            .unwrap();
        let msgs = cam.poll();
        assert!(msgs.len() == 1 && !cancelled.load(Ordering::Acquire));
        assert_eq!(msgs[0].body[0], Value::Uint32(RESPONSE_CANCELLED));
        assert!(cam.owners.is_empty() && cam.owner_watches.is_empty());

        // Owner-only Close suppresses late worker answer.
        let path = camera_request_path(":1.20", "request").unwrap();
        let cancelled = Arc::new(AtomicBool::new(false));
        cam.requests.insert(
            path.clone(),
            Pending {
                owner: ":1.20".into(),
                cancelled: cancelled.clone(),
            },
        );
        let mut used = BTreeSet::new();
        assert_owner_only_close(
            |m| cam.handle(m, None, &mut used, &BTreeSet::new()),
            &path,
            REQUEST_INTERFACE,
            ":1.20",
            ":1.21",
            NOT_ALLOWED,
        );
        assert!(cancelled.load(Ordering::Acquire));
        cam.tx
            .send(Answer::Access {
                path,
                reply: Ok(CameraReply::Allowed { grant: 1 }),
            })
            .unwrap();
        assert!(cam.poll().is_empty());

        // Namespace collision, bad options, and worker bound without history exhaustion.
        let caller = Some(CameraCaller {
            pid: 1,
            start_ticks: 1,
        });
        let mut used: BTreeSet<_> = (0..2_048)
            .map(|i| camera_request_path(":1.20", &format!("old_{i}")).unwrap())
            .collect();
        let ext = BTreeSet::from([camera_request_path(":1.20", "collision").unwrap()]);
        let access_call = |tok: Value| {
            call(
                "AccessCamera",
                vec![dictionary(vec![("handle_token", tok)])],
            )
        };
        assert_single_error(
            &cam.access(
                &access_call(Value::Str("collision".into())),
                caller,
                &mut used,
                &ext,
            ),
            INVALID_ARGUMENT,
        );
        assert_single_error(
            &cam.access(
                &access_call(Value::Uint32(42)),
                caller,
                &mut used,
                &BTreeSet::new(),
            ),
            INVALID_ARGUMENT,
        );
        cam.workers.store(MAX_CAMERA_REQUESTS, Ordering::Release);
        let reply = cam.access(
            &access_call(Value::Str("fresh".into())),
            caller,
            &mut used,
            &BTreeSet::new(),
        );
        cam.workers.store(0, Ordering::Release);
        assert_single_error(&reply, NOT_ALLOWED);
        assert_eq!(
            reply.body,
            [Value::Str("the Camera worker limit was reached".into())]
        );
        assert!(cam.requests.is_empty() && used.len() == 2_048);

        for (i, reason, code) in [
            (1, CameraError::Denied, RESPONSE_CANCELLED),
            (2, CameraError::NoCamera, RESPONSE_OTHER),
            (3, CameraError::BackendUnavailable, RESPONSE_OTHER),
            (4, CameraError::NewLoginNeeded, RESPONSE_OTHER),
        ] {
            let p = camera_request_path(":1.20", &format!("request{i}")).unwrap();
            let pending = Pending {
                owner: ":1.20".into(),
                cancelled: Arc::new(AtomicBool::new(false)),
            };
            cam.requests.insert(p.clone(), pending);
            cam.tx
                .send(Answer::Access {
                    path: p.clone(),
                    reply: Ok(CameraReply::Refused { reason }),
                })
                .unwrap();
            let msgs = cam.poll();
            assert_eq!(msgs.len(), 1);
            crate::portal_dbus::contract_test_support::assert_portal_response(
                &msgs[0], ":1.20", &p, code,
            );
            assert_eq!(
                msgs[0].body[1].entry("error").and_then(Value::as_str),
                Some(error_id(reason))
            );
        }
        // Apps read these exact words to tell the person a new login is all
        // the camera needs; the Camera app matches them.
        assert_eq!(error_id(CameraError::NewLoginNeeded), "new_login_needed");
        assert_eq!(
            error_detail(CameraError::NewLoginNeeded),
            "The camera can be used after logging out and logging back in once."
        );
        assert_ne!(
            error_id(CameraError::NewLoginNeeded),
            error_id(CameraError::BackendUnavailable)
        );
    }
}
