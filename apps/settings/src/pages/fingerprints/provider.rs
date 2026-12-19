//! Installed fprintd's documented API. One finite task owns one connection,
//! exact provider owner/default object and current logind session. No templates,
//! PAM changes, helper commands or process-wide device watcher live here.
use super::{controller::SharedProgress, model::*};
#[cfg(not(test))]
use seeddesk_app_services::dbus::Connection;
use seeddesk_app_services::dbus::{
    Message, Value, MESSAGE_TYPE_ERROR, MESSAGE_TYPE_METHOD_RETURN, MESSAGE_TYPE_SIGNAL,
};
#[cfg(not(test))]
use std::path::Path;
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

const BUS: &str = "org.freedesktop.DBus";
const BUS_PATH: &str = "/org/freedesktop/DBus";
const SERVICE: &str = "net.reactivated.Fprint";
const MANAGER: &str = "/net/reactivated/Fprint/Manager";
const MANAGER_IFACE: &str = "net.reactivated.Fprint.Manager";
const DEVICE: &str = "net.reactivated.Fprint.Device";
const LOGIN: &str = "org.freedesktop.login1";
const LOGIN_PATH: &str = "/org/freedesktop/login1";
const SESSION: &str = "org.freedesktop.login1.Session";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
const TICK: Duration = Duration::from_millis(100);
const CALL_TIMEOUT: Duration = Duration::from_secs(90);
const IO_TIMEOUT: Duration = Duration::from_secs(2);

pub(super) trait Bus {
    fn uid(&mut self) -> Result<u32, Failure>;
    fn send(&mut self, message: Message) -> Result<u32, Failure>;
    fn receive(&mut self, timeout: Duration) -> Result<Option<Message>, Failure>;
}
#[cfg(not(test))]
struct SystemBus(seeddesk_app_services::dbus::Connection);
#[cfg(not(test))]
impl Bus for SystemBus {
    fn uid(&mut self) -> Result<u32, Failure> {
        seeddesk_app_services::dbus::current_uid().map_err(|_| Failure::AccountChanged)
    }
    fn send(&mut self, message: Message) -> Result<u32, Failure> {
        self.0.send_serial(message).map_err(|_| Failure::Transport)
    }
    fn receive(&mut self, timeout: Duration) -> Result<Option<Message>, Failure> {
        self.0
            .wait_for_message(timeout)
            .map_err(|_| Failure::Transport)
    }
}

pub(super) fn run(
    operation: Operation,
    cancelled: Arc<AtomicBool>,
    progress: SharedProgress,
) -> Result<Snapshot, Failure> {
    if cancelled.load(Ordering::Acquire) {
        return Err(Failure::Cancelled);
    }
    #[cfg(test)]
    {
        let _ = (operation, cancelled, progress);
        Err(Failure::ServiceUnavailable)
    }
    #[cfg(not(test))]
    {
        let mut connection =
            Connection::connect_with_timeout(Path::new("/run/dbus/system_bus_socket"), IO_TIMEOUT)
                .map_err(|_| Failure::ServiceUnavailable)?;
        connection
            .set_read_timeout(IO_TIMEOUT)
            .map_err(|_| Failure::Transport)?;
        connection
            .set_write_timeout(IO_TIMEOUT)
            .map_err(|_| Failure::Transport)?;
        run_with(SystemBus(connection), operation, cancelled, progress)
    }
}

struct Client<B> {
    bus: B,
    uid: u32,
    cancelled: Arc<AtomicBool>,
    progress: SharedProgress,
    owner: Option<String>,
    path: Option<String>,
    login_owner: Option<String>,
    session: Option<String>,
    revoked: Option<Failure>,
    claim_attempted: bool,
    enroll_attempted: bool,
    terminal: Option<Result<(), Failure>>,
    stages: Option<u32>,
    passed: u32,
}

pub(super) fn run_with<B: Bus>(
    mut bus: B,
    operation: Operation,
    cancelled: Arc<AtomicBool>,
    progress: SharedProgress,
) -> Result<Snapshot, Failure> {
    if cancelled.load(Ordering::Acquire) {
        return Err(Failure::Cancelled);
    }
    let uid = bus.uid()?;
    if operation.expected().is_some_and(|target| target.uid != uid) {
        return Err(Failure::AccountChanged);
    }
    let mut client = Client {
        bus,
        uid,
        cancelled,
        progress,
        owner: None,
        path: None,
        login_owner: None,
        session: None,
        revoked: None,
        claim_attempted: false,
        enroll_attempted: false,
        terminal: None,
        stages: None,
        passed: 0,
    };
    let result = client.perform(operation);
    let cleanup = client.cleanup();
    match result {
        Err(failure) => Err(failure),
        Ok(snapshot) => {
            cleanup?;
            client.current_owner()?;
            Ok(snapshot)
        }
    }
}

fn valid_owner(value: &str) -> bool {
    value.starts_with(':')
        && value.len() > 2
        && value.len() <= 255
        && value[1..]
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
}
fn valid_path(value: &str) -> bool {
    value.starts_with('/')
        && value != "/"
        && value.split('/').skip(1).all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        })
}
fn failure(name: &str) -> Failure {
    match name {
        "org.freedesktop.DBus.Error.ServiceUnknown"
        | "org.freedesktop.DBus.Error.Spawn.ServiceNotFound" => Failure::ServiceUnavailable,
        "org.freedesktop.DBus.Error.UnknownMethod"
        | "org.freedesktop.DBus.Error.UnknownInterface" => Failure::Unsupported,
        "net.reactivated.Fprint.Error.NoSuchDevice" => Failure::NoReader,
        "net.reactivated.Fprint.Error.PermissionDenied"
        | "org.freedesktop.DBus.Error.AccessDenied" => Failure::PermissionDenied,
        "net.reactivated.Fprint.Error.AlreadyInUse" => Failure::Busy,
        _ => Failure::Provider(name.to_owned()),
    }
}

impl<B: Bus> Client<B> {
    fn ensure(&self) -> Result<(), Failure> {
        if self.cancelled.load(Ordering::Acquire) {
            return Err(Failure::Cancelled);
        }
        self.revoked.clone().map_or(Ok(()), Err)
    }
    fn rpc(&mut self, request: Message, cleaning: bool) -> Result<Message, Failure> {
        if !cleaning {
            self.ensure()?;
        }
        let destination = request.destination.clone().ok_or(Failure::InvalidReply)?;
        let serial = self.bus.send(request)?;
        let deadline = Instant::now() + if cleaning { IO_TIMEOUT } else { CALL_TIMEOUT };
        loop {
            if !cleaning {
                self.ensure()?;
            }
            if Instant::now() >= deadline {
                return Err(Failure::Transport);
            }
            let Some(message) = self.bus.receive(TICK)? else {
                continue;
            };
            self.observe(&message);
            if !cleaning {
                self.ensure()?;
            }
            if message.reply_serial != Some(serial) {
                continue;
            }
            if message.sender.as_deref() != Some(destination.as_str())
                && !(message.kind == MESSAGE_TYPE_ERROR && message.sender.as_deref() == Some(BUS))
            {
                return Err(Failure::InvalidReply);
            }
            return match message.kind {
                MESSAGE_TYPE_METHOD_RETURN => Ok(message),
                MESSAGE_TYPE_ERROR => Err(failure(
                    message.error_name.as_deref().ok_or(Failure::InvalidReply)?,
                )),
                _ => Err(Failure::InvalidReply),
            };
        }
    }
    fn raw(
        &mut self,
        destination: &str,
        path: &str,
        interface: &str,
        member: &str,
        body: Vec<Value>,
        cleaning: bool,
    ) -> Result<Message, Failure> {
        self.rpc(
            Message::call(destination, path, interface, member, body),
            cleaning,
        )
    }
    fn owner(&mut self, service: &str, cleaning: bool) -> Result<String, Failure> {
        let reply = self.raw(
            BUS,
            BUS_PATH,
            BUS,
            "GetNameOwner",
            vec![Value::Str(service.into())],
            cleaning,
        )?;
        match reply.body.as_slice() {
            [Value::Str(owner)] if valid_owner(owner) => Ok(owner.clone()),
            _ => Err(Failure::InvalidReply),
        }
    }
    fn subscribe(&mut self, rule: String) -> Result<(), Failure> {
        let reply = self.raw(
            BUS,
            BUS_PATH,
            BUS,
            "AddMatch",
            vec![Value::Str(rule)],
            false,
        )?;
        if reply.body.is_empty() {
            Ok(())
        } else {
            Err(Failure::InvalidReply)
        }
    }
    fn property(
        &mut self,
        owner: &str,
        path: &str,
        interface: &str,
        name: &str,
    ) -> Result<Value, Failure> {
        let reply = self.raw(
            owner,
            path,
            PROPERTIES,
            "Get",
            vec![Value::Str(interface.into()), Value::Str(name.into())],
            false,
        )?;
        match reply.body.as_slice() {
            [Value::Variant(value)] => Ok(*value.clone()),
            _ => Err(Failure::InvalidReply),
        }
    }
    fn session_guard(&mut self) -> Result<(), Failure> {
        for service in [LOGIN, SERVICE] {
            self.subscribe(format!("type='signal',sender='{BUS}',interface='{BUS}',member='NameOwnerChanged',arg0='{service}'"))?;
        }
        let owner = self
            .owner(LOGIN, false)
            .map_err(|_| Failure::SessionUnavailable)?;
        self.login_owner = Some(owner.clone());
        let reply = self.raw(
            &owner,
            LOGIN_PATH,
            "org.freedesktop.login1.Manager",
            "GetSessionByPID",
            vec![Value::U32(std::process::id())],
            false,
        )?;
        let path = match reply.body.as_slice() {
            [Value::ObjectPath(path)]
                if valid_path(path) && path.starts_with("/org/freedesktop/login1/session/") =>
            {
                path.clone()
            }
            _ => return Err(Failure::SessionUnavailable),
        };
        self.session = Some(path.clone());
        self.subscribe(format!("type='signal',sender='{owner}',path='{path}'"))?;
        let user = self.property(&owner, &path, SESSION, "User")?;
        if !matches!(user, Value::Struct(ref parts) if matches!(parts.as_slice(), [Value::U32(uid), Value::ObjectPath(_)] if *uid == self.uid))
        {
            return Err(Failure::AccountChanged);
        }
        let active = self
            .property(&owner, &path, SESSION, "Active")?
            .as_bool()
            .ok_or(Failure::InvalidReply)?;
        let locked = self
            .property(&owner, &path, SESSION, "LockedHint")?
            .as_bool()
            .ok_or(Failure::InvalidReply)?;
        if !active || locked {
            return Err(Failure::Locked);
        }
        if self.owner(LOGIN, false)? != owner {
            return Err(Failure::SessionUnavailable);
        }
        self.ensure()
    }
    fn binding(&mut self, expected: Option<&Target>) -> Result<(), Failure> {
        let owner = match self.owner(SERVICE, false) {
            Ok(owner) => owner,
            Err(Failure::Provider(name)) if name == "org.freedesktop.DBus.Error.NameHasNoOwner" => {
                if expected.is_some() {
                    return Err(Failure::OwnerLost);
                }
                self.raw(
                    BUS,
                    BUS_PATH,
                    BUS,
                    "StartServiceByName",
                    vec![Value::Str(SERVICE.into()), Value::U32(0)],
                    false,
                )?;
                self.owner(SERVICE, false)?
            }
            Err(failure) => return Err(failure),
        };
        if expected.is_some_and(|target| target.owner != owner) {
            return Err(Failure::OwnerLost);
        }
        self.owner = Some(owner.clone());
        let reply = self.raw(
            &owner,
            MANAGER,
            MANAGER_IFACE,
            "GetDefaultDevice",
            vec![],
            false,
        )?;
        let path = match reply.body.as_slice() {
            [Value::ObjectPath(path)] if valid_path(path) && path != MANAGER => path.clone(),
            _ => return Err(Failure::InvalidReply),
        };
        if expected.is_some_and(|target| target.path != path) {
            return Err(Failure::ReaderChanged);
        }
        self.path = Some(path);
        self.current_owner()
    }
    fn current_owner(&mut self) -> Result<(), Failure> {
        self.ensure()?;
        if self.bus.uid()? != self.uid {
            return Err(Failure::AccountChanged);
        }
        let current = self.owner(SERVICE, false).map_err(|error| match error {
            Failure::Provider(name) if name == "org.freedesktop.DBus.Error.NameHasNoOwner" => {
                Failure::OwnerLost
            }
            other => other,
        })?;
        if self.owner.as_ref() != Some(&current) {
            return Err(Failure::OwnerLost);
        }
        Ok(())
    }
    fn device(&mut self, member: &str, body: Vec<Value>) -> Result<Message, Failure> {
        self.current_owner()?;
        let owner = self.owner.clone().ok_or(Failure::InvalidReply)?;
        let path = self.path.clone().ok_or(Failure::InvalidReply)?;
        let mut request = Message::call(&owner, &path, DEVICE, member, body);
        // Only deliberate mutations may ask the session's normal PolicyKit agent.
        if matches!(member, "Claim" | "EnrollStart" | "DeleteEnrolledFinger") {
            request.flags |= 4;
        }
        self.rpc(request, false)
    }
    fn empty_device(&mut self, member: &str, body: Vec<Value>) -> Result<(), Failure> {
        if self.device(member, body)?.body.is_empty() {
            Ok(())
        } else {
            Err(Failure::InvalidReply)
        }
    }
    fn list(&mut self) -> Result<Vec<Finger>, Failure> {
        match self.device("ListEnrolledFingers", vec![Value::Str(String::new())]) {
            Err(Failure::Provider(name))
                if name == "net.reactivated.Fprint.Error.NoEnrolledPrints" =>
            {
                Ok(Vec::new())
            }
            Ok(reply) => match reply.body.as_slice() {
                [Value::Array { element, items }] if element == "s" => {
                    let mut fingers = Vec::new();
                    for item in items {
                        let Value::Str(name) = item else {
                            return Err(Failure::InvalidReply);
                        };
                        let finger = Finger::parse(name).ok_or(Failure::Unsupported)?;
                        if fingers.contains(&finger) {
                            return Err(Failure::InvalidReply);
                        }
                        fingers.push(finger);
                    }
                    fingers.sort();
                    Ok(fingers)
                }
                _ => Err(Failure::InvalidReply),
            },
            Err(failure) => Err(failure),
        }
    }
    fn reader(&mut self) -> Result<Reader, Failure> {
        let owner = self.owner.clone().ok_or(Failure::InvalidReply)?;
        let path = self.path.clone().ok_or(Failure::InvalidReply)?;
        let name = self
            .property(&owner, &path, DEVICE, "name")?
            .as_str()
            .filter(|name| !name.is_empty())
            .ok_or(Failure::InvalidReply)?
            .to_owned();
        let scan_type = match self.property(&owner, &path, DEVICE, "scan-type")?.as_str() {
            Some("press") => ScanType::Press,
            Some("swipe") => ScanType::Swipe,
            _ => return Err(Failure::Unsupported),
        };
        Ok(Reader {
            name,
            scan_type,
            stages: self.stages,
        })
    }
    /// Whether the reader the page shows is the only one fprintd offers. With
    /// several, the page cannot know which one the person is touching, so an
    /// enrolment is refused before it claims anything.
    fn only_reader(&mut self) -> Result<(), Failure> {
        let owner = self.owner.clone().ok_or(Failure::InvalidReply)?;
        let reply = self.raw(&owner, MANAGER, MANAGER_IFACE, "GetDevices", vec![], false)?;
        let [Value::Array { element, items }] = reply.body.as_slice() else {
            return Err(Failure::InvalidReply);
        };
        if element != "o" {
            return Err(Failure::InvalidReply);
        }
        let mut readers = Vec::with_capacity(items.len());
        for item in items {
            let Value::ObjectPath(path) = item else {
                return Err(Failure::InvalidReply);
            };
            readers.push(path);
        }
        match readers.as_slice() {
            [only] if Some(*only) == self.path.as_ref() => Ok(()),
            [] | [_] => Err(Failure::ReaderChanged),
            _ => Err(Failure::SeveralReaders),
        }
    }
    fn perform(&mut self, operation: Operation) -> Result<Snapshot, Failure> {
        self.session_guard()?;
        self.binding(operation.expected())?;
        let mut reader = self.reader()?;
        let before = self.list()?;
        match &operation {
            Operation::Refresh { .. } => {}
            Operation::Enroll { finger, .. } | Operation::Delete { finger, .. } => {
                let enrolling = matches!(operation, Operation::Enroll { .. });
                if before.contains(finger) == enrolling {
                    return Err(Failure::StaleSelection);
                }
                // Before the claim, so a refusal leaves nothing to release.
                if enrolling {
                    self.only_reader()?;
                }
                self.claim_attempted = true;
                // Empty username is fprintd's authenticated current client. It
                // cannot be supplied by Settings, a field, or an environment var.
                self.empty_device("Claim", vec![Value::Str(String::new())])?;
                if enrolling {
                    let owner = self.owner.clone().ok_or(Failure::InvalidReply)?;
                    let path = self.path.clone().ok_or(Failure::InvalidReply)?;
                    self.stages = match self.property(&owner, &path, DEVICE, "num-enroll-stages")? {
                        Value::I32(stages) if stages > 0 => Some(stages as u32),
                        Value::I32(-1) => None,
                        _ => return Err(Failure::InvalidReply),
                    };
                    reader.stages = self.stages;
                    self.subscribe(format!("type='signal',sender='{owner}',path='{path}',interface='{DEVICE}',member='EnrollStatus'"))?;
                    self.enroll_attempted = true;
                    self.publish(EnrollStatus::Started);
                    self.empty_device("EnrollStart", vec![Value::Str(finger.as_str().into())])?;
                    while self.terminal.is_none() {
                        self.ensure()?;
                        if let Some(message) = self.bus.receive(TICK)? {
                            self.observe(&message);
                        }
                    }
                    self.terminal.take().ok_or(Failure::InvalidReply)??;
                    self.empty_device("EnrollStop", vec![])?;
                    self.enroll_attempted = false;
                } else {
                    self.empty_device(
                        "DeleteEnrolledFinger",
                        vec![Value::Str(finger.as_str().into())],
                    )?;
                }
            }
        }
        let enrolled = if matches!(operation, Operation::Refresh { .. }) {
            before
        } else {
            self.list()?
        };
        if let Operation::Enroll { finger, .. } = &operation {
            if !enrolled.contains(finger) {
                return Err(Failure::InvalidReply);
            }
        }
        if let Operation::Delete { finger, .. } = &operation {
            if enrolled.contains(finger) {
                return Err(Failure::InvalidReply);
            }
        }
        self.current_owner()?;
        Ok(Snapshot {
            target: Target {
                uid: self.uid,
                owner: self.owner.clone().ok_or(Failure::InvalidReply)?,
                path: self.path.clone().ok_or(Failure::InvalidReply)?,
                revision: operation.revision(),
            },
            reader,
            enrolled,
        })
    }
    fn publish(&self, status: EnrollStatus) {
        if let Ok(mut progress) = self.progress.lock() {
            *progress = Some(Progress {
                status,
                stages_passed: self.passed,
                stages_total: self.stages,
            });
        }
    }
    fn observe(&mut self, message: &Message) {
        if message.kind != MESSAGE_TYPE_SIGNAL {
            return;
        }
        if message.sender.as_deref() == Some(BUS)
            && message.path.as_deref() == Some(BUS_PATH)
            && message.interface.as_deref() == Some(BUS)
            && message.member.as_deref() == Some("NameOwnerChanged")
        {
            if let [Value::Str(name), Value::Str(_), Value::Str(new)] = message.body.as_slice() {
                if name == SERVICE && self.owner.as_ref().is_some_and(|owner| owner != new) {
                    self.revoked = Some(Failure::OwnerLost);
                }
                if name == LOGIN && self.login_owner.as_ref().is_some_and(|owner| owner != new) {
                    self.revoked = Some(Failure::SessionUnavailable);
                }
            }
        }
        if message.sender.as_ref() == self.login_owner.as_ref()
            && self.session.is_some()
            && message.path.as_ref() == self.session.as_ref()
        {
            if message.interface.as_deref() == Some(SESSION)
                && message.member.as_deref() == Some("Lock")
            {
                self.revoked = Some(Failure::Locked);
            }
            if message.interface.as_deref() == Some(PROPERTIES)
                && message.member.as_deref() == Some("PropertiesChanged")
            {
                if let [Value::Str(interface), changed, Value::Array { items, .. }] =
                    message.body.as_slice()
                {
                    if interface == SESSION {
                        if changed.entry("LockedHint").and_then(Value::as_bool) == Some(true)
                            || changed.entry("Active").and_then(Value::as_bool) == Some(false)
                        {
                            self.revoked = Some(Failure::Locked);
                        }
                        if items
                            .iter()
                            .any(|item| matches!(item.as_str(), Some("LockedHint" | "Active")))
                        {
                            self.revoked = Some(Failure::SessionUnavailable);
                        }
                    }
                }
            }
        }
        if !self.enroll_attempted
            || self.terminal.is_some()
            || message.sender.as_ref() != self.owner.as_ref()
            || message.path.as_ref() != self.path.as_ref()
            || message.interface.as_deref() != Some(DEVICE)
            || message.member.as_deref() != Some("EnrollStatus")
        {
            return;
        }
        let [Value::Str(status), Value::Bool(done)] = message.body.as_slice() else {
            self.terminal = Some(Err(Failure::InvalidReply));
            return;
        };
        let progress = match (status.as_str(), *done) {
            ("enroll-stage-passed", false) => {
                self.passed = self.passed.saturating_add(1);
                if let Some(stages) = self.stages {
                    self.passed = self.passed.min(stages);
                }
                Some(EnrollStatus::StagePassed)
            }
            ("enroll-retry-scan", false) => Some(EnrollStatus::RetryScan),
            ("enroll-swipe-too-short", false) => Some(EnrollStatus::SwipeTooShort),
            ("enroll-finger-not-centered", false) => Some(EnrollStatus::NotCentered),
            ("enroll-remove-and-retry", false) => Some(EnrollStatus::RemoveAndRetry),
            ("enroll-completed", true) => {
                self.terminal = Some(Ok(()));
                Some(EnrollStatus::Completed)
            }
            ("enroll-failed", true) => {
                self.terminal = Some(Err(Failure::EnrollFailed));
                None
            }
            ("enroll-data-full", true) => {
                self.terminal = Some(Err(Failure::StorageFull));
                None
            }
            ("enroll-duplicate", true) => {
                self.terminal = Some(Err(Failure::Duplicate));
                None
            }
            ("enroll-disconnected", true) => {
                self.revoked = Some(Failure::Disconnected);
                self.terminal = Some(Err(Failure::Disconnected));
                None
            }
            ("enroll-unknown-error", true) => {
                self.terminal = Some(Err(Failure::EnrollFailed));
                None
            }
            _ => {
                self.terminal = Some(Err(Failure::InvalidReply));
                None
            }
        };
        if let Some(status) = progress {
            self.publish(status);
        }
    }
    fn cleanup(&mut self) -> Result<(), Failure> {
        if !self.claim_attempted {
            return Ok(());
        }
        let Some(owner) = self.owner.clone() else {
            return Ok(());
        };
        let Some(path) = self.path.clone() else {
            return Ok(());
        };
        // The old unique owner is never silently replaced, even for cleanup.
        // Closing the connection also releases fprintd's client-owned claim.
        if self.revoked == Some(Failure::Disconnected)
            || self.owner(SERVICE, true).as_ref() != Ok(&owner)
        {
            return Ok(());
        }
        let mut failure = None;
        for member in if self.enroll_attempted {
            vec!["EnrollStop", "Release"]
        } else {
            vec!["Release"]
        } {
            match self.raw(&owner, &path, DEVICE, member, vec![], true) {
                Ok(reply) if reply.body.is_empty() => {}
                Err(Failure::Provider(name))
                    if matches!(
                        name.as_str(),
                        "net.reactivated.Fprint.Error.NoActionInProgress"
                            | "net.reactivated.Fprint.Error.ClaimDevice"
                    ) => {}
                Err(error) => {
                    failure.get_or_insert(error);
                }
                Ok(_) => {
                    failure.get_or_insert(Failure::InvalidReply);
                }
            }
        }
        failure.map_or(Ok(()), Err)
    }
}
