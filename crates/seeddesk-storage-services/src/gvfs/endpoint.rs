//! Exact endpoint calls. Original serials bind ordinary replies lacking path/interface.
//!
//! Deadline scopes (seconds), intentionally distinct:
//! - bootstrap: the existing daemon_owner5 Bound, including tracker matches,
//!   list/owner verification and RegisterFuse; transport authentication is separate;
//! - runtime metadata: one cumulative local5 transaction;
//! - QueryInfo60; MTP scan/open/close60, its listings included;
//! - a listing someone asked for: 60 without news, so only silence ends it;
//! - native Pull1800 including preflight; actual Mount/Unmount1800;
//! - existing command frames5, service synchronous wait30, public framing40.
//!
//! Apart from that listing, no batch, progress, signal, Cancel ACK or successful
//! stage resets a deadline. A folder has no size limit, so its time has none.
//! GVfs1.54.4 gdaemonfile.c467/565 overrides file proxies to G_MAXINT: the
//! finite file limits above deliberately tighten those calls. Enumerator-next
//! uses60 upstream, as each batch of a listing does here. Mount
//! and Unmount explicitly use1800 upstream. Publication and the fixed64KiB,
//! terminal-length local copy keep their existing bounds and durability rules.
//! Unknown native termination transfers custody to whole-owner exit/reaping;
//! it cannot certify completion or free a stage/attempt on a Cancel ACK.
use super::tracker_protocol::{invalid, Key};
use super::*;
use crate::dbus::{Message, MessageKind, Value};
use seeddesk_core::clock::{Until, Watchdog};
use seeddesk_wait::Bound;
use std::{
    collections::BTreeSet,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Simple,
    Enumeration,
    Pull,
    Open,
}
pub struct Response {
    pub message: Message,
    pub entries: Vec<Entry>,
    pub total: Option<u64>,
    pub local_failure: Option<Failure>,
}
pub struct Call {
    pub lease: lease_registry::Lease,
    pub member: &'static str,
    pub body: Vec<Value>,
    pub kind: Kind,
    pub callback: Option<String>,
    pub handle: Option<Handle>,
    pub bound: Arc<Until>,
    pub answer: mpsc::Sender<Result<Response, Failure>>,
    /// Where a listing's entries go as they arrive. Each batch gives such a
    /// call its whole time again. Dropped once `answer` was given.
    pub parts: Option<mpsc::Sender<Vec<Entry>>>,
}
/// How long a listing may say nothing before its backend counts as hung.
const LISTING_SILENCE_SECONDS: u64 = 60;
fn listing_silence() -> Arc<Until> {
    bound("gvfs.enumerate", LISTING_SILENCE_SECONDS)
}
/// What one listing may hold in memory: millions of names, far beyond any
/// folder in use, so that a server answering without end cannot take the
/// machine's memory.
const LISTING_MEMORY: usize = 512 * 1024 * 1024;
pub enum Request {
    Call(Box<Call>),
    Refresh(Arc<Until>, mpsc::Sender<()>),
    Fence(Arc<Until>, Arc<AtomicBool>),
    Cancel(Handle),
    Forget(Handle),
}
#[derive(Clone)]
pub struct Client {
    pub sender: mpsc::Sender<Request>,
    pub registry: Arc<Mutex<lease_registry::Registry>>,
    pub output: native::Output,
}
pub fn bound(name: &'static str, seconds: u64) -> Arc<Until> {
    Arc::new(Watchdog::named(name).within(Duration::from_secs(seconds)))
}
pub fn lost() -> Failure {
    Failure::new(FailureKind::Disconnected,"The native connection ended before its operation was confirmed. Refresh the source list to restart it.")
}
impl Client {
    pub fn fatal(&self, failure: Failure) -> ! {
        native::terminal_receipt(&self.output, failure, None);
        // No stack unwinding: pending stage/attempt custody passes to the
        // supervisor, which reaps every descendant before scratch cleanup.
        std::process::exit(1)
    }
    fn submit(&self, request: Request) -> Result<(), Failure> {
        self.sender.try_send(request).map_err(|_| busy())
    }
    pub fn refresh(&self) -> Result<BTreeSet<Key>, Failure> {
        let bound = bound("gvfs.tracker_control", 5);
        let (tx, rx) = mpsc::sync_channel(1).map_err(io_failure)?;
        self.submit(Request::Refresh(Arc::clone(&bound), tx))?;
        if !matches!(rx.recv_within(&*bound), Ok(Ok(Some(())))) {
            self.fatal(lost());
        }
        let state = self.registry.lock().unwrap();
        if !state.complete {
            return Err(invalid());
        }
        Ok(state.keys())
    }
    pub fn fence(&self, deadline: Arc<Until>) -> Result<Arc<AtomicBool>, Failure> {
        let done = Arc::new(AtomicBool::new(false));
        self.submit(Request::Fence(deadline, Arc::clone(&done)))?;
        Ok(done)
    }
    pub fn call(
        &self,
        lease: lease_registry::Lease,
        member: &'static str,
        mut body: Vec<Value>,
        kind: Kind,
        handle: Option<Handle>,
        bound: Arc<Until>,
    ) -> Result<Response, Failure> {
        let callback = matches!(kind, Kind::Enumeration | Kind::Pull).then(callback_path);
        if let Some(path) = &callback {
            match kind {
                Kind::Enumeration => body[1] = Value::Str(path.clone()),
                Kind::Pull => body[4] = Value::ObjectPath(path.clone()),
                _ => {}
            }
        }
        let (tx, rx) = mpsc::sync_channel(1).map_err(io_failure)?;
        self.submit(Request::Call(Box::new(Call {
            lease,
            member,
            body,
            kind,
            callback,
            handle,
            bound: Arc::clone(&bound),
            answer: tx,
            parts: None,
        })))?;
        match rx.recv_within(&*bound) {
            Ok(Ok(Some(response))) => response,
            _ => self.fatal(lost()),
        }
    }
    /// A listing of any length: `part` gets its entries as they arrive, and
    /// `None` whenever nothing more came for `hold`. What no part carried is
    /// in the response.
    pub fn stream(
        &self,
        lease: lease_registry::Lease,
        member: &'static str,
        mut body: Vec<Value>,
        hold: Duration,
        part: impl FnMut(Option<Vec<Entry>>),
    ) -> Result<Response, Failure> {
        let callback = callback_path();
        body[1] = Value::Str(callback.clone());
        let (tx, rx) = mpsc::sync_channel(1).map_err(io_failure)?;
        let (parts, arriving) = mpsc::sync_channel(PARTS_WAITING).map_err(io_failure)?;
        self.submit(Request::Call(Box::new(Call {
            lease,
            member,
            body,
            kind: Kind::Enumeration,
            callback: Some(callback),
            handle: None,
            bound: listing_silence(),
            answer: tx,
            parts: Some(parts),
        })))?;
        if !receive_parts(&arriving, hold, part) {
            self.fatal(lost());
        }
        match rx.try_recv() {
            Ok(response) => response,
            Err(_) => self.fatal(lost()),
        }
    }
    pub fn forget(&self, handle: Handle) {
        if self.submit(Request::Forget(handle)).is_err() {
            self.fatal(lost());
        }
    }
    pub fn cancel(&self, handle: Handle) -> Result<(), Failure> {
        self.submit(Request::Cancel(handle)).map_err(|_| lost())
    }
}
fn callback_path() -> String {
    format!("/org/seeddesk/GVfs/o{}", uuid::Uuid::new_v4().simple())
}
/// How many batches wait for the worker handing them on. Past that they
/// gather in the actor, which never waits for a worker.
const PARTS_WAITING: usize = 32;
/// Hands on every batch until the actor ends the listing; false once it said
/// nothing for longer than the actor itself allows a backend.
fn receive_parts(
    arriving: &mpsc::Receiver<Vec<Entry>>,
    hold: Duration,
    mut part: impl FnMut(Option<Vec<Entry>>),
) -> bool {
    let mut silence = listing_silence();
    // Since when something is held back, however quickly more follows it.
    let mut held: Option<Until> = None;
    loop {
        let waited = match &held {
            Some(hold) => arriving.recv_within(hold),
            None => arriving.recv_within(&*silence),
        };
        match waited {
            Ok(Ok(Some(entries))) => {
                silence = listing_silence();
                part(Some(entries));
                if held
                    .get_or_insert_with(|| Watchdog::named("gvfs.enumerate_hold").within(hold))
                    .remaining()
                    .is_none()
                {
                    held = None;
                    part(None);
                }
            }
            Ok(Ok(None)) if held.is_some() => {
                held = None;
                part(None);
            }
            Ok(Err(_)) => return true,
            Ok(Ok(None)) | Err(_) => return false,
        }
    }
}
pub struct Pending {
    pub call: Call,
    result: Option<Message>,
    entries: Vec<Entry>,
    names: std::collections::HashSet<String>,
    total: Option<u64>,
    done: bool,
    cancel_serial: Option<u32>,
    local_failure: Option<Failure>,
    budget: usize,
}
pub struct Operations {
    pub pending: BTreeMap<u32, Pending>,
    pub fences: Vec<(Arc<Until>, Arc<AtomicBool>)>,
    pub cancelled: BTreeSet<Handle>,
}
impl Operations {
    pub fn new() -> Self {
        Self {
            pending: BTreeMap::new(),
            fences: Vec::new(),
            cancelled: BTreeSet::new(),
        }
    }
    pub fn admit(
        &mut self,
        call: Call,
        connection: &mut crate::dbus::Connection,
    ) -> Result<(), Failure> {
        // A Fence and its first Call may share one actor batch; recheck the outer envelope before
        // dispatching.
        self.check()?;
        if self.pending.len() >= 12 {
            let _ = call.answer.try_send(Err(busy()));
            return Ok(());
        }
        if call.bound.remaining().is_none() {
            return Err(lost());
        }
        let mut message = Message::call(
            &call.lease.key.owner,
            &call.lease.key.path,
            "org.gtk.vfs.Mount",
            call.member,
        )
        .with_body(call.body.clone());
        message.flags |= 2; // NO_AUTO_START: no stale route may activate a replacement.
        let serial = connection.send(message).map_err(|_| lost())?;
        if serial == 0 || self.pending.contains_key(&serial) {
            return Err(lost());
        }
        let cancelled = call
            .handle
            .as_ref()
            .filter(|h| self.cancelled.contains(*h))
            .cloned();
        self.pending.insert(
            serial,
            Pending {
                call,
                result: None,
                entries: Vec::new(),
                names: std::collections::HashSet::new(),
                total: None,
                done: false,
                cancel_serial: None,
                local_failure: None,
                budget: 0,
            },
        );
        if let Some(handle) = cancelled {
            self.cancel(&handle, connection)?;
        }
        Ok(())
    }
    pub fn cancel(
        &mut self,
        handle: &Handle,
        connection: &mut crate::dbus::Connection,
    ) -> Result<(), Failure> {
        if self.cancelled.len() >= MAX_MOUNTS + MAX_IMPORTS && !self.cancelled.contains(handle) {
            return Err(busy());
        }
        self.cancelled.insert(handle.clone());
        for (serial, pending) in &mut self.pending {
            if pending.call.handle.as_ref() != Some(handle) || pending.cancel_serial.is_some() {
                continue;
            }
            let mut request = Message::call(
                &pending.call.lease.key.owner,
                "/org/gtk/vfs/Daemon",
                "org.gtk.vfs.Daemon",
                "Cancel",
            )
            .with_body(vec![Value::Uint32(*serial)]);
            request.flags |= 2;
            pending.cancel_serial = Some(connection.send(request).map_err(|_| lost())?);
            // This is cancellation intent, never original terminal completion.
        }
        Ok(())
    }
    pub fn observe(
        &mut self,
        message: Message,
        connection: &mut crate::dbus::Connection,
    ) -> Result<(), Failure> {
        if let Some(p) = message.reply_serial.and_then(|serial| {
            self.pending
                .values()
                .find(|p| p.cancel_serial == Some(serial))
        }) {
            if message.sender.as_deref() != Some(&p.call.lease.key.owner)
                || message.unix_fd_count() != 0
                || !matches!(message.kind, MessageKind::MethodReturn | MessageKind::Error)
            {
                return Err(invalid());
            }
            if message.kind == MessageKind::MethodReturn && !message.body.is_empty() {
                return Err(invalid());
            }
            // A cancellation reply acknowledges intent only; retain the original call.
            return Ok(());
        }
        if matches!(message.kind, MessageKind::MethodReturn | MessageKind::Error) {
            if message.sender.as_deref() == Some(crate::dbus::BUS_SERVICE)
                && message.unix_fd_count() == 0
                && message.kind == MessageKind::Error
                && matches!(
                    message.error_name.as_deref(),
                    Some(
                        "org.freedesktop.DBus.Error.ServiceUnknown"
                            | "org.freedesktop.DBus.Error.NameHasNoOwner"
                    )
                )
            {
                if let Some(pending) = message
                    .reply_serial
                    .and_then(|serial| self.pending.remove(&serial))
                {
                    // The authenticated driver refused delivery, so this is a
                    // local admission failure, never a backend terminal reply.
                    let _ = pending.call.answer.try_send(Err(lost()));
                }
                return Ok(());
            }
            if let Some(pending) = message.reply_serial.and_then(|s| self.pending.get_mut(&s)) {
                if message.sender.as_deref() != Some(&pending.call.lease.key.owner) {
                    return Err(invalid());
                }
                let fds = if pending.call.kind == Kind::Open
                    && message.kind == MessageKind::MethodReturn
                {
                    1
                } else {
                    0
                };
                if message.unix_fd_count() != fds {
                    return Err(invalid());
                }
                if message.kind == MessageKind::Error {
                    if !matches!(message.body.as_slice(),[Value::Str(s)] if s.len()<=MAX_URI && !s.contains('\0'))
                        || message.error_name.is_none()
                    {
                        return Err(invalid());
                    }
                } else if match pending.call.kind {
                    Kind::Open if pending.call.member == "OpenForWrite" => !matches!(
                        message.body.as_slice(),
                        [Value::UnixFd(0), Value::Bool(_), Value::Uint64(_)]
                    ),
                    Kind::Open => {
                        !matches!(message.body.as_slice(), [Value::UnixFd(0), Value::Bool(_)])
                    }
                    Kind::Simple if pending.call.member == "QueryInfo" => {
                        message.body.len() != 1 || message.body[0].signature() != "a(suv)"
                    }
                    _ => !message.body.is_empty(),
                } {
                    return Err(invalid());
                }
                pending.result = Some(message);
            }
        } else if message.kind == MessageKind::MethodCall {
            let Some(pending) = self
                .pending
                .values_mut()
                .find(|p| p.call.callback.as_deref() == message.path.as_deref())
            else {
                connection
                    .send(Message::error_to(
                        &message,
                        "org.freedesktop.DBus.Error.UnknownObject",
                        "That native operation has ended.",
                    ))
                    .map_err(|_| lost())?;
                return Ok(());
            };
            if message.sender.as_deref() != Some(&pending.call.lease.key.owner)
                || message.unix_fd_count() != 0
            {
                return Err(invalid());
            }
            match pending.call.kind {
                Kind::Enumeration
                    if message.is("org.gtk.vfs.Enumerator", "GotInfo") && !pending.done =>
                {
                    let [Value::Array { element, items }] = message.body.as_slice() else {
                        return Err(invalid());
                    };
                    if element != "a(suv)" {
                        return Err(invalid());
                    }
                    for item in items {
                        if pending.local_failure.is_some() {
                            continue;
                        }
                        match native_info::entry(item) {
                            Ok(entry) => {
                                pending.budget += std::mem::size_of::<Entry>()
                                    + 2 * entry.name.len()
                                    + entry.display_name.len();
                                if pending.budget > LISTING_MEMORY {
                                    pending.local_failure = Some(Failure::new(
                                        FailureKind::Limit,
                                        "The source kept sending names without end.",
                                    ));
                                } else if !pending.names.insert(entry.name.clone()) {
                                    pending.local_failure = Some(invalid());
                                } else {
                                    pending.entries.push(entry);
                                }
                            }
                            Err(failure) => pending.local_failure = Some(failure),
                        }
                    }
                    if let Some(parts) = &pending.call.parts {
                        pending.call.bound = listing_silence();
                        if !pending.entries.is_empty() {
                            // A full channel keeps them here for the next batch.
                            if let Err(std::sync::mpsc::TrySendError::Full(entries)) =
                                parts.try_send(std::mem::take(&mut pending.entries))
                            {
                                pending.entries = entries;
                            }
                        }
                    }
                }
                Kind::Enumeration
                    if message.is("org.gtk.vfs.Enumerator", "Done")
                        && message.body.is_empty()
                        && !pending.done =>
                {
                    pending.done = true
                }
                Kind::Pull if message.is("org.gtk.vfs.Progress", "Progress") => {
                    let [Value::Uint64(_), Value::Uint64(total)] = message.body.as_slice() else {
                        return Err(invalid());
                    };
                    pending.total = progress_total(*total);
                }
                _ => return Err(invalid()),
            }
            connection
                .send(Message::reply_to(&message, Vec::new()))
                .map_err(|_| lost())?;
        }
        let complete = self
            .pending
            .iter()
            .filter_map(|(s, p)| {
                p.result
                    .as_ref()
                    .filter(|m| {
                        m.kind == MessageKind::Error || p.call.kind != Kind::Enumeration || p.done
                    })
                    .map(|_| *s)
            })
            .collect::<Vec<_>>();
        for serial in complete {
            let p = self.pending.remove(&serial).unwrap();
            let _ = p.call.answer.try_send(Ok(Response {
                message: p.result.unwrap(),
                entries: p.entries,
                total: p.total,
                local_failure: p.local_failure,
            }));
        }
        Ok(())
    }
    pub fn owner_lost(&mut self, owner: &str) -> Result<(), Failure> {
        if self
            .pending
            .values()
            .any(|p| p.call.lease.key.owner == owner && p.call.kind != Kind::Simple)
        {
            return Err(lost());
        }
        let serials = self
            .pending
            .iter()
            .filter(|(_, p)| p.call.lease.key.owner == owner)
            .map(|(s, _)| *s)
            .collect::<Vec<_>>();
        for serial in serials {
            let pending = self.pending.remove(&serial).unwrap();
            let _ = pending.call.answer.try_send(Err(lost()));
        }
        Ok(())
    }
    pub fn forget(&mut self, handle: &Handle) {
        self.cancelled.remove(handle);
    }
    pub fn check(&mut self) -> Result<(), Failure> {
        self.fences
            .retain(|(_, done)| !done.load(Ordering::Acquire));
        if self
            .pending
            .values()
            .any(|p| p.call.bound.remaining().is_none())
            || self.fences.iter().any(|(b, _)| b.remaining().is_none())
        {
            return Err(lost());
        }
        Ok(())
    }
    pub fn deadline(&self) -> Option<&Until> {
        self.pending
            .values()
            .map(|p| &*p.call.bound)
            .chain(self.fences.iter().map(|(b, _)| &**b))
            .min_by_key(|b| b.remaining().unwrap_or_default())
    }
}
#[cfg(test)]
#[path = "test_endpoint.rs"]
mod tests;

// Only opaque GIO callbacks lack the original authenticated native reply.
// Direct exact-endpoint error replies ARE native terminal failures, even when
// their native error code describes an internal timeout.
pub fn uncertain(failure: &Failure) -> bool {
    failure
        .native
        .as_ref()
        .is_some_and(|n| match n.domain.as_str() {
            "g-io-error-quark" => n.code == 24,
            "g-dbus-error-quark" => matches!(n.code, 4 | 12 | 15 | 20),
            _ => false,
        })
}

pub fn progress_total(total: u64) -> Option<u64> {
    (total <= i64::MAX as u64).then_some(total)
}
