//! DynamicLauncher v1 transport on one application's authenticated private bus.
//! The generation owns consent, token authority, decoding and publication.

use super::*;
use crate::dynamic_launcher::icon;
use crate::dynamic_launcher::wire::{self, BlobKind, Call, Envelope, Failure, Reply};
use std::os::fd::{AsFd, BorrowedFd};
use std::sync::OnceLock;

pub const INTERFACE: &str = "org.freedesktop.portal.DynamicLauncher";
const MAX_OWNER_WATCHES: usize = 4;
const MAX_OPTIONS: usize = 32;
const MAX_OPTION_BYTES: usize = 16 * 1024;
const MAX_CLEANUPS: usize = 128;
const CLEANUP_ADMISSION_LIMIT: usize = 16;
const CLEANUP_THREADS: usize = 2;
// Shared portal paths cannot be reused during this helper's lifetime. Bound
// this feature's retained identities independently of its eight live workers;
// this is no claim about the generation/session's aggregate work allowance.
const MAX_ISSUED_HANDLES: usize = 4096;

pub const INTROSPECTION: &str = r#"<interface name="org.freedesktop.portal.DynamicLauncher">
<method name="PrepareInstall"><arg name="parent_window" type="s" direction="in"/><arg name="name" type="s" direction="in"/><arg name="icon_v" type="v" direction="in"/><arg name="options" type="a{sv}" direction="in"/><arg name="handle" type="o" direction="out"/></method>
<method name="RequestInstallToken"><arg name="name" type="s" direction="in"/><arg name="icon_v" type="v" direction="in"/><arg name="options" type="a{sv}" direction="in"/><arg name="token" type="s" direction="out"/></method>
<method name="Install"><arg name="token" type="s" direction="in"/><arg name="desktop_file_id" type="s" direction="in"/><arg name="desktop_entry" type="s" direction="in"/><arg name="options" type="a{sv}" direction="in"/></method>
<method name="Uninstall"><arg name="desktop_file_id" type="s" direction="in"/><arg name="options" type="a{sv}" direction="in"/></method>
<method name="GetDesktopEntry"><arg name="desktop_file_id" type="s" direction="in"/><arg name="contents" type="s" direction="out"/></method>
<method name="GetIcon"><arg name="desktop_file_id" type="s" direction="in"/><arg name="icon_v" type="v" direction="out"/><arg name="icon_format" type="s" direction="out"/><arg name="icon_size" type="u" direction="out"/></method>
<method name="Launch"><arg name="desktop_file_id" type="s" direction="in"/><arg name="options" type="a{sv}" direction="in"/></method>
<property name="version" type="u" access="read"/><property name="SupportedLauncherTypes" type="u" access="read"/>
</interface>"#;

pub fn requires_caller_pid(call: &Message) -> bool {
    call.kind == crate::dbus::MessageKind::MethodCall
        && call.path.as_deref() == Some(PORTAL_PATH)
        && call.interface.as_deref() == Some(INTERFACE)
        && matches!(
            call.member.as_deref(),
            Some(
                "PrepareInstall"
                    | "Install"
                    | "Uninstall"
                    | "GetDesktopEntry"
                    | "GetIcon"
                    | "Launch"
                    | "RequestInstallToken"
            )
        )
}

type Outcome<T> = std::result::Result<T, Failure>;

/// The fake policy server uses this same serialized, bounded boundary, while
/// advancing worker jobs explicitly rather than depending on thread timing.
trait Transport: Send + Sync {
    fn exchange(
        &self,
        body: &[u8],
        pid: u32,
        cancelled: &AtomicBool,
        consent: bool,
    ) -> Outcome<Vec<u8>>;
    fn watch(
        &self,
        body: &[u8],
        pid: u32,
        stop: &seeddesk_wait::Flag,
        receive: &mut dyn FnMut(Vec<u8>) -> Result<()>,
    ) -> Outcome<()>;
    #[cfg(test)]
    fn owner_closed(&self, _epoch: &str, _owner: &str) {}
}

struct PolicyTransport(PolicyEndpoint);
impl Transport for PolicyTransport {
    fn watch(
        &self,
        body: &[u8],
        pid: u32,
        stop: &seeddesk_wait::Flag,
        receive: &mut dyn FnMut(Vec<u8>) -> Result<()>,
    ) -> Outcome<()> {
        desktop_service::watch_cancellable(self.0.path(), body, Some(pid), stop, receive)
            .map_err(|_| Failure::Transport)
    }
    fn exchange(
        &self,
        body: &[u8],
        pid: u32,
        cancelled: &AtomicBool,
        consent: bool,
    ) -> Outcome<Vec<u8>> {
        desktop_service::call_cancellable(
            self.0.path(),
            body,
            None,
            Some(pid),
            if consent {
                portal::PORTAL_POLICY_TIMEOUT
            } else {
                portal::PORTAL_TRANSPORT_TIMEOUT
            },
            cancelled,
        )
        .map_err(|_| {
            if cancelled.load(Ordering::Acquire) {
                Failure::Cancelled
            } else {
                Failure::Transport
            }
        })
    }
}

#[derive(Clone)]
struct Context {
    transport: Arc<dyn Transport>,
    epoch: String,
    owner: String,
    pid: u32,
    watch: Option<Arc<OwnerWatch>>,
}
impl Context {
    fn call(&self, call: Call, cancelled: &AtomicBool) -> Outcome<Reply> {
        if let Some(watch) = &self.watch {
            watch.wait(cancelled)?;
        }
        self.call_unwatched(call, cancelled)
    }
    fn call_unwatched(&self, call: Call, cancelled: &AtomicBool) -> Outcome<Reply> {
        if cancelled.load(Ordering::Acquire) {
            return Err(Failure::Cancelled);
        }
        let consent = matches!(call, Call::PrepareInstall { .. });
        let body = Envelope {
            service: wire::SERVICE.into(),
            version: wire::VERSION,
            bus_epoch: self.epoch.clone(),
            sender: self.owner.clone(),
            call,
        }
        .encode()
        .map_err(|_| Failure::InvalidArgument)?;
        let bytes = self
            .transport
            .exchange(&body, self.pid, cancelled, consent)?;
        let reply = Reply::decode(&bytes).map_err(|_| Failure::Transport)?;
        if let Reply::Refused { reason } = reply {
            Err(reason)
        } else {
            Ok(reply)
        }
    }
    fn cleanup(&self, call: Call) {
        // Best effort exact-transfer cleanup can still run with a live PID;
        // closing the retained watch is the authoritative revocation after
        // delegate death, transport loss, or generation replacement.
        if !matches!(
            self.call_unwatched(call, &AtomicBool::new(false)),
            Ok(Reply::Released)
        ) {
            // A refused/uncertain withdrawal cannot retain an unissued grant.
            // The original socket is the revoke-only credential, including
            // while a replacement generation revalidates the caller's image.
            if let Some(watch) = &self.watch {
                watch.stop();
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum WatchStatus {
    Pending,
    Ready,
    Released,
    Failed(Failure),
}
struct OwnerWatch {
    status: seeddesk_wait::Shared<WatchStatus>,
    cancelled: AtomicBool,
    stop: seeddesk_wait::Flag,
    wake: Arc<seeddesk_wait::Wake>,
    _permit: CounterPermit,
    #[cfg(test)]
    context: Context,
    #[cfg(test)]
    closed: AtomicBool,
}
impl OwnerWatch {
    fn status(&self) -> WatchStatus {
        *self.status.lock()
    }
    fn set(&self, status: WatchStatus) {
        self.status.update(|current| *current = status);
        let _ = self.wake.wake();
    }
    fn notify_cancelled(&self) {
        self.status.notify_all();
    }
    fn receive(&self, bytes: &[u8]) -> Result<()> {
        let reply = match Reply::decode(bytes) {
            Ok(reply) => reply,
            Err(error) => {
                self.set(WatchStatus::Failed(Failure::Transport));
                return Err(error);
            }
        };
        match (self.status(), reply) {
            (WatchStatus::Ready | WatchStatus::Pending, Reply::OwnerRevalidating) => {
                self.set(WatchStatus::Pending);
                Ok(())
            }
            (WatchStatus::Pending, Reply::OwnerWatching) => {
                self.set(WatchStatus::Ready);
                Ok(())
            }
            (WatchStatus::Ready | WatchStatus::Pending, Reply::Released) => {
                self.set(WatchStatus::Released);
                Err(anyhow!("launcher owner watch was released"))
            }
            (WatchStatus::Pending, Reply::Refused { reason }) => {
                self.set(WatchStatus::Failed(reason));
                Err(anyhow!("launcher owner watch was refused"))
            }
            _ => {
                self.set(WatchStatus::Failed(Failure::Transport));
                Err(anyhow!("launcher owner watch returned an unexpected reply"))
            }
        }
    }
    fn wait(&self, cancelled: &AtomicBool) -> Outcome<()> {
        let status = self
            .status
            .wait_until(&seeddesk_wait::Forever, |status| {
                cancelled.load(Ordering::Acquire)
                    || self.cancelled.load(Ordering::Acquire)
                    || !matches!(status, WatchStatus::Pending)
            })
            .expect("forever wait never times out");
        if cancelled.load(Ordering::Acquire) {
            return Err(Failure::Cancelled);
        }
        match *status {
            WatchStatus::Released => Err(Failure::Transport),
            WatchStatus::Failed(reason) => Err(reason),
            // Retiring a terminal watch stops its socket, but must not
            // replace the admission refusal a queued worker is to report.
            // Explicit operation cancellation above still wins.
            _ if self.cancelled.load(Ordering::Acquire) => Err(Failure::Cancelled),
            WatchStatus::Ready => Ok(()),
            WatchStatus::Pending => Err(Failure::Cancelled),
        }
    }
    fn stop(&self) {
        self.cancelled.store(true, Ordering::Release);
        self.stop.raise();
        self.status.notify_all();
        let _ = self.wake.wake();
        #[cfg(test)]
        if !self.closed.swap(true, Ordering::AcqRel) {
            self.context
                .transport
                .owner_closed(&self.context.epoch, &self.context.owner);
        }
    }
}
impl Drop for OwnerWatch {
    fn drop(&mut self) {
        self.stop();
    }
}

struct CleanupJob {
    context: Context,
    call: Call,
    _permit: CounterPermit,
}
#[derive(Clone)]
struct Cleanup {
    jobs: Arc<OnceLock<Sender<CleanupJob>>>,
    pending: Arc<AtomicUsize>,
    manual: bool,
    #[cfg(test)]
    manual_rx: Arc<OnceLock<Mutex<Receiver<CleanupJob>>>>,
}
impl Cleanup {
    fn new(manual: bool) -> Self {
        Self {
            jobs: Arc::new(OnceLock::new()),
            pending: Arc::new(AtomicUsize::new(0)),
            manual,
            #[cfg(test)]
            manual_rx: Arc::new(OnceLock::new()),
        }
    }
    fn jobs(&self) -> &Sender<CleanupJob> {
        self.jobs.get_or_init(|| {
            let (jobs, rx) = mpsc::channel::<CleanupJob>();
            if self.manual {
                #[cfg(test)]
                {
                    self.manual_rx.set(Mutex::new(rx)).ok().unwrap();
                }
            } else {
                let rx = Arc::new(Mutex::new(rx));
                for _ in 0..CLEANUP_THREADS {
                    let rx = rx.clone();
                    let _ = thread::Builder::new()
                        .name("launcher-cleanup".into())
                        .spawn(move || loop {
                            let job = rx.lock().unwrap_or_else(|p| p.into_inner()).recv();
                            let Ok(job) = job else {
                                break;
                            };
                            job.context.cleanup(job.call);
                        });
                }
            }
            jobs
        })
    }
    fn submit(&self, context: Context, call: Call) {
        // Public work stops at CLEANUP_ADMISSION_LIMIT pending cleanups.
        // The separate MAX_CLEANUPS reserve covers all watched owners, jobs,
        // and queued answers even when every owner disappears together.
        let Some(permit) = CounterPermit::acquire(&self.pending, MAX_CLEANUPS) else {
            if let Some(watch) = &context.watch {
                watch.stop();
            }
            return;
        };
        if let Err(error) = self.jobs().send(CleanupJob {
            context,
            call,
            _permit: permit,
        }) {
            // If no cleanup thread could start, close the owner's retained
            // connection so its unissued approval cannot survive withdrawal.
            if let Some(watch) = &error.0.context.watch {
                watch.stop();
            }
        }
    }
    #[cfg(test)]
    fn advance(&self) {
        let Some(rx) = self.manual_rx.get() else {
            return;
        };
        let rx = rx.lock().unwrap();
        while let Ok(job) = rx.try_recv() {
            job.context.cleanup(job.call);
        }
    }
}

/// Cancellation is also sent after a late answer, so withdrawal that overtook
/// PrepareInstall cannot leave a later approval alive. Delivery disarms it.
struct Approval {
    context: Context,
    cleanup: Cleanup,
    handle: Option<String>,
}
impl Drop for Approval {
    fn drop(&mut self) {
        if let Some(request_handle) = self.handle.take() {
            self.cleanup
                .submit(self.context.clone(), Call::CancelRequest { request_handle });
        }
    }
}

struct Pending {
    owner: String,
    cancelled: Arc<AtomicBool>,
}
struct Owner {
    pid: u32,
    watch: Arc<OwnerWatch>,
}
impl Drop for Owner {
    fn drop(&mut self) {
        self.watch.stop();
    }
}
enum Operation {
    Prepare {
        call: Call,
        icon: Vec<u8>,
    },
    Install {
        token: String,
        id: String,
        entry: Vec<u8>,
    },
    Direct(Call),
}
struct Work {
    context: Context,
    key: u64,
    handle: Option<String>,
    // Metadata-only header; never clone the up-to-4 MiB method body.
    header: Message,
    operation: Option<Operation>,
    cancelled: Arc<AtomicBool>,
    approval: Option<Approval>,
    permit: CounterPermit,
}
struct Answer {
    work: Work,
    result: Outcome<Vec<Value>>,
}
struct Unflushed {
    owner: String,
    _permit: CounterPermit,
    approval: Option<Approval>,
}

pub struct DynamicLaunchers {
    transport: Arc<dyn Transport>,
    epoch: String,
    supported: u32,
    next_key: u64,
    issued_handles: usize,
    owners: BTreeMap<String, Owner>,
    requests: BTreeMap<String, u64>,
    pending: BTreeMap<u64, Pending>,
    workers: Arc<AtomicUsize>,
    watches: Arc<AtomicUsize>,
    tx: Sender<Answer>,
    rx: Receiver<Answer>,
    cleanup: Cleanup,
    unflushed: Vec<Unflushed>,
    wake: Option<Arc<seeddesk_wait::Wake>>,
    #[cfg(test)]
    manual: Option<Vec<Work>>,
}

impl DynamicLaunchers {
    pub fn new(policy: PolicyEndpoint, supported_launcher_types: u32) -> Self {
        #[cfg(test)]
        {
            // Tests must never ask for consent on the person's live desktop.
            // SAFETY: getuid always succeeds and reads no caller-controlled data.
            let live = desktop_service::socket_path(unsafe { libc::getuid() });
            assert_ne!(policy.path(), live.as_path());
        }
        Self::with_transport(
            Arc::new(PolicyTransport(policy)),
            supported_launcher_types,
            false,
        )
    }
    fn with_transport(transport: Arc<dyn Transport>, supported: u32, manual: bool) -> Self {
        let (tx, rx) = mpsc::channel();
        #[cfg(test)]
        let epoch = if manual {
            "test_epoch".into()
        } else {
            uuid::Uuid::new_v4().simple().to_string()
        };
        #[cfg(not(test))]
        let epoch = uuid::Uuid::new_v4().simple().to_string();
        Self {
            transport,
            epoch,
            supported: supported & 3,
            next_key: 0,
            issued_handles: 0,
            owners: BTreeMap::new(),
            requests: BTreeMap::new(),
            pending: BTreeMap::new(),
            workers: Arc::new(AtomicUsize::new(0)),
            watches: Arc::new(AtomicUsize::new(0)),
            tx,
            rx,
            cleanup: Cleanup::new(manual),
            unflushed: Vec::new(),
            wake: None,
            #[cfg(test)]
            manual: manual.then(Vec::new),
        }
    }
    #[cfg(any(test, feature = "test-support"))]
    pub fn request_handles(&self) -> impl Iterator<Item = &str> {
        self.requests.keys().map(String::as_str)
    }
    pub fn wait_duration(&self) -> Option<Duration> {
        // Once admitted, socket/stop/completion descriptors drive every owner
        // transition and reply. Retained tokens need no periodic helper wake.
        if self.wake.is_some() {
            return None;
        }
        if self.workers.load(Ordering::Acquire) != 0
            || self.cleanup.pending.load(Ordering::Acquire) != 0
        {
            Some(PENDING_POLL)
        } else if !self.owners.is_empty() {
            Some(ACTIVE_POLL)
        } else if self.watches.load(Ordering::Acquire) != 0 {
            Some(PENDING_POLL)
        } else {
            None
        }
    }
    pub fn wake_fd(&self) -> Option<BorrowedFd<'_>> {
        self.wake.as_ref().map(|wake| wake.as_fd())
    }
    fn completion_wake(&mut self) -> Outcome<Arc<seeddesk_wait::Wake>> {
        if self.wake.is_none() {
            self.wake = Some(Arc::new(
                seeddesk_wait::Wake::new().map_err(|_| Failure::Transport)?,
            ));
        }
        Ok(self.wake.as_ref().expect("initialized wake").clone())
    }
    pub fn messages_flushed(&mut self) {
        for mut delivered in self.unflushed.drain(..) {
            if let Some(approval) = &mut delivered.approval {
                approval.handle = None;
            }
        }
    }
    pub fn disconnect(&mut self) {
        let owners: BTreeSet<_> = self
            .owners
            .keys()
            .cloned()
            .chain(self.pending.values().map(|p| p.owner.clone()))
            .chain(self.unflushed.iter().map(|p| p.owner.clone()))
            .collect();
        for owner in owners {
            self.sender_disconnected(&owner);
        }
    }
    pub fn sender_disconnected(&mut self, sender: &str) {
        for pending in self.pending.values().filter(|p| p.owner == sender) {
            pending.cancelled.store(true, Ordering::Release);
        }
        self.requests
            .retain(|_, key| self.pending.get(key).is_none_or(|p| p.owner != sender));
        self.pending.retain(|_, p| p.owner != sender);
        self.unflushed.retain(|p| p.owner != sender);
        self.owners.remove(sender);
    }
    fn context(&self, owner: &str, pid: u32) -> Context {
        Context {
            transport: self.transport.clone(),
            epoch: self.epoch.clone(),
            owner: owner.into(),
            pid,
            watch: self.owners.get(owner).map(|o| o.watch.clone()),
        }
    }
    fn retire_watches(&mut self) {
        self.owners.retain(|_, owner| {
            matches!(
                owner.watch.status(),
                WatchStatus::Pending | WatchStatus::Ready
            ) && !owner.watch.cancelled.load(Ordering::Acquire)
        });
    }
    fn begin_watch(&mut self, context: Context) -> Outcome<Arc<OwnerWatch>> {
        let permit =
            CounterPermit::acquire(&self.watches, MAX_OWNER_WATCHES).ok_or(Failure::Limit)?;
        let body = Envelope {
            service: wire::SERVICE.into(),
            version: 1,
            bus_epoch: context.epoch.clone(),
            sender: context.owner.clone(),
            call: Call::WatchOwner,
        }
        .encode()
        .map_err(|_| Failure::InvalidArgument)?;
        let watch = Arc::new(OwnerWatch {
            status: seeddesk_wait::Shared::new(WatchStatus::Pending),
            cancelled: AtomicBool::new(false),
            stop: seeddesk_wait::Flag::new().map_err(|_| Failure::Transport)?,
            wake: self.completion_wake()?,
            _permit: permit,
            #[cfg(test)]
            context: context.clone(),
            #[cfg(test)]
            closed: AtomicBool::new(false),
        });
        #[cfg(test)]
        if self.manual.is_some() {
            match context
                .transport
                .exchange(&body, context.pid, &watch.cancelled, false)
            {
                Ok(bytes) => {
                    let _ = watch.receive(&bytes);
                }
                Err(reason) => watch.set(WatchStatus::Failed(reason)),
            }
            return Ok(watch);
        }
        let active = watch.clone();
        thread::Builder::new()
            .name("launcher-owner".into())
            .spawn(move || {
                let _ = context
                    .transport
                    .watch(&body, context.pid, &active.stop, &mut |bytes| {
                        active.receive(&bytes)
                    });
                if matches!(active.status(), WatchStatus::Pending | WatchStatus::Ready) {
                    active.set(WatchStatus::Failed(Failure::Transport));
                }
            })
            .map_err(|_| Failure::Transport)?;
        Ok(watch)
    }
    fn start(&mut self, work: Work) -> bool {
        #[cfg(test)]
        if let Some(queue) = &mut self.manual {
            queue.push(work);
            return true;
        }
        let tx = self.tx.clone();
        let key = work.key;
        let handle = work.handle.clone();
        let wake = match self.completion_wake() {
            Ok(wake) => wake,
            Err(_) => {
                self.pending.remove(&key);
                if let Some(handle) = handle {
                    self.requests.remove(&handle);
                }
                return false;
            }
        };
        if thread::Builder::new()
            .name("launcher-policy".into())
            .spawn(move || {
                let _ = tx.send(work.run());
                let _ = wake.wake();
            })
            .is_err()
        {
            self.pending.remove(&key);
            if let Some(handle) = handle {
                self.requests.remove(&handle);
            }
            return false;
        }
        true
    }
    #[cfg(test)]
    fn advance(&mut self) {
        let jobs = std::mem::take(self.manual.as_mut().unwrap());
        for work in jobs {
            self.tx.send(work.run()).ok().unwrap();
            if let Some(wake) = &self.wake {
                wake.wake().unwrap();
            }
        }
        self.cleanup.advance();
    }

    pub fn handle(
        &mut self,
        call: &Message,
        caller_pid: Option<u32>,
        used_handles: &mut impl HandleSet,
        external_handles: &BTreeSet<String>,
    ) -> Option<Vec<Message>> {
        if call.kind != crate::dbus::MessageKind::MethodCall {
            return None;
        }
        let path = call.path.as_deref()?;
        if let Some(key) = self.requests.get(path).copied() {
            let owner = self.pending.get(&key)?.owner.clone();
            return Some(vec![dispatch_owned_request(
                call,
                &owner,
                "This launcher request belongs to another caller.",
                RequestArgsCheck::EmptyBodyAndNoFdsOrInvalid(
                    "This request method takes no arguments or descriptors.",
                ),
                REQUEST_INTROSPECTION,
                || {
                    let pending = self.pending.remove(&key).unwrap();
                    pending.cancelled.store(true, Ordering::Release);
                    self.requests.remove(path);
                    if let Some(owner) = self.owners.get(&pending.owner) {
                        owner.watch.notify_cancelled();
                        self.cleanup.submit(
                            self.context(&pending.owner, owner.pid),
                            Call::CancelRequest {
                                request_handle: path.into(),
                            },
                        );
                    }
                },
            )]);
        }
        if path != PORTAL_PATH {
            return None;
        }
        if call.interface.as_deref() == Some(PROPERTIES_INTERFACE)
            && matches!(call.body.first(), Some(Value::Str(s)) if s == INTERFACE)
        {
            return Some(vec![self.property(call)]);
        }
        if call.interface.as_deref() != Some(INTERFACE) {
            return None;
        }
        Some(
            self.method(call, caller_pid, used_handles, external_handles)
                .unwrap_or_else(|e| vec![e]),
        )
    }
    fn property(&self, call: &Message) -> Message {
        answer_static_properties(
            call,
            &[
                ("version", Value::Uint32(1)),
                ("SupportedLauncherTypes", Value::Uint32(self.supported)),
            ],
            &StaticProperties {
                unknown_property: "This launcher property is not available.",
                invalid_args_error: INVALID_ARGUMENT,
                invalid_args_message: "The launcher property arguments are invalid.",
                reject_fds_message: Some("Launcher properties take no descriptors."),
                read_only_message: Some("Launcher properties cannot be changed."),
            },
        )
    }
    #[allow(clippy::result_large_err)] // The error is the caller's complete D-Bus reply.
    fn method(
        &mut self,
        call: &Message,
        pid: Option<u32>,
        used: &mut impl HandleSet,
        external: &BTreeSet<String>,
    ) -> std::result::Result<Vec<Message>, Message> {
        self.retire_watches();
        let member = call.member.as_deref().unwrap_or_default();
        // No public-helper path creates silent-install authority, even for a
        // caller whose claimed app ID or earlier token looks trusted.
        if member == "RequestInstallToken" {
            return Err(not_allowed(call, "Installation requires confirmation."));
        }
        let signature = match member {
            "PrepareInstall" => "ssva{sv}",
            "Install" => "sssa{sv}",
            "Uninstall" | "Launch" => "sa{sv}",
            "GetDesktopEntry" | "GetIcon" => "s",
            _ => return Err(unknown_method(call)),
        };
        if !has_signature(call, signature) || call.unix_fd_count() != 0 {
            return Err(invalid(
                call,
                "The launcher arguments or descriptors are invalid.",
            ));
        }
        let owner = call
            .sender
            .as_deref()
            .ok_or_else(|| not_allowed(call, "The bus could not identify the caller."))?;
        let pid = pid.filter(|p| *p != 0).ok_or_else(|| {
            not_allowed(call, "The bus could not identify the application process.")
        })?;
        self.context(owner, pid)
            .call_envelope_valid()
            .map_err(|_| not_allowed(call, "The bus sender is invalid."))?;
        let opts = if matches!(member, "GetDesktopEntry" | "GetIcon") {
            None
        } else {
            Some(
                options(call.body.last().unwrap())
                    .ok_or_else(|| invalid(call, "The launcher options are invalid."))?,
            )
        };
        let (operation, handle) = match member {
            "PrepareInstall" => {
                let options = opts.as_ref().unwrap();
                let parent = text(&call.body[0], 4096, true)
                    .filter(|s| parent_window(s))
                    .ok_or_else(|| invalid(call, "The parent window is invalid."))?;
                let name = text(&call.body[1], 4096, false)
                    .ok_or_else(|| invalid(call, "The launcher name is invalid."))?;
                let launcher_type = typed_u32(options, "launcher_type", 1)
                    .map_err(|_| invalid(call, "The launcher type must be a whole number."))?;
                if !matches!(launcher_type, 1 | 2) || self.supported & launcher_type == 0 {
                    return Err(invalid(call, "This launcher type is unavailable."));
                }
                if self.issued_handles == MAX_ISSUED_HANDLES {
                    return Err(not_allowed(
                        call,
                        "Too many launcher requests were made in this application session.",
                    ));
                }
                let icon = parse_icon(&call.body[2]).ok_or_else(|| {
                    invalid(call, "Use a PNG byte icon within the launcher size limit.")
                })?;
                let target = typed_text(options, "target", 8192, true)
                    .map_err(|_| invalid(call, "The web target must be text."))?;
                if launcher_type == 2 && target.as_deref().is_none_or(|s| !web_target(s)) {
                    return Err(invalid(
                        call,
                        "A web launcher needs an HTTP or HTTPS target.",
                    ));
                }
                let editable_name = typed_bool(options, "editable_name", true)
                    .map_err(|_| invalid(call, "The name editing option must be a boolean."))?;
                // Parse the optional request, but this first implementation
                // always returns the original immutable icon.
                typed_bool(options, "editable_icon", false)
                    .map_err(|_| invalid(call, "The icon editing option must be a boolean."))?;
                let modal = typed_bool(options, "modal", true)
                    .map_err(|_| invalid(call, "The modal option must be a boolean."))?;
                let token = match options.get("handle_token") {
                    Some(Value::Str(s)) if valid_token(s) => s.clone(),
                    None => format!("seeddesk_{}", uuid::Uuid::new_v4().simple()),
                    _ => return Err(invalid(call, "The request token is invalid.")),
                };
                let request = handle_path(REQUEST_PREFIX, owner, &token);
                if used.contains(&request) || external.contains(&request) {
                    return Err(not_allowed(
                        call,
                        "This launcher request handle has already been used.",
                    ));
                }
                let operation = Call::PrepareInstall {
                    request_handle: request.clone(),
                    parent_window: parent.into(),
                    name: name.into(),
                    icon_transfer: "pending".into(),
                    launcher_type,
                    target,
                    editable_name,
                    editable_icon: false,
                    modal,
                };
                validate_operation(&self.context(owner, pid), &operation)
                    .map_err(|_| invalid(call, "The launcher request is invalid."))?;
                (
                    Operation::Prepare {
                        call: operation,
                        icon,
                    },
                    Some(request),
                )
            }
            "Install" => {
                let token = text(&call.body[0], 145, false)
                    .ok_or_else(|| invalid(call, "The installation token is invalid."))?;
                let id = text(&call.body[1], 255, false)
                    .ok_or_else(|| invalid(call, "The desktop file identifier is invalid."))?;
                let Value::Str(entry) = &call.body[2] else {
                    unreachable!()
                };
                if entry.is_empty() || entry.len() > wire::MAX_ENTRY_BYTES || entry.contains('\0') {
                    return Err(invalid(call, "The desktop entry is empty or too large."));
                }
                let operation = Call::Install {
                    token: token.into(),
                    desktop_file_id: id.into(),
                    entry_transfer: "pending".into(),
                };
                validate_operation(&self.context(owner, pid), &operation).map_err(|_| {
                    invalid(
                        call,
                        "The installation token or desktop identifier is invalid.",
                    )
                })?;
                (
                    Operation::Install {
                        token: token.into(),
                        id: id.into(),
                        entry: entry.as_bytes().to_vec(),
                    },
                    None,
                )
            }
            _ => {
                let id = text(&call.body[0], 255, false)
                    .ok_or_else(|| invalid(call, "The desktop file identifier is invalid."))?
                    .to_owned();
                let operation = match member {
                    "Uninstall" => Call::Uninstall {
                        desktop_file_id: id,
                    },
                    "GetDesktopEntry" => Call::GetDesktopEntry {
                        desktop_file_id: id,
                    },
                    "GetIcon" => Call::GetIcon {
                        desktop_file_id: id,
                    },
                    "Launch" => Call::Launch {
                        desktop_file_id: id,
                        activation_token: typed_text(
                            opts.as_ref().unwrap(),
                            "activation_token",
                            4096,
                            false,
                        )
                        .map_err(|_| invalid(call, "The activation token must be text."))?,
                    },
                    _ => unreachable!(),
                };
                validate_operation(&self.context(owner, pid), &operation)
                    .map_err(|_| invalid(call, "The launcher identifier or option is invalid."))?;
                (Operation::Direct(operation), None)
            }
        };
        if self.cleanup.pending.load(Ordering::Acquire) >= CLEANUP_ADMISSION_LIMIT
            || (!self.owners.contains_key(owner) && self.owners.len() >= MAX_OWNER_WATCHES)
        {
            return Err(not_allowed(call, "Too many launcher requests are waiting."));
        }
        if self.owners.get(owner).is_some_and(|o| o.pid != pid) {
            return Err(not_allowed(call, "The caller process changed."));
        }
        let permit = CounterPermit::acquire(&self.workers, portal::MAX_PORTAL_REQUESTS)
            .ok_or_else(|| not_allowed(call, "Too many launcher requests are waiting."))?;
        let key = self.next_key.checked_add(1).ok_or_else(|| {
            not_allowed(
                call,
                "This launcher service has exhausted its request budget.",
            )
        })?;
        self.next_key = key;
        if !self.owners.contains_key(owner) {
            let watch = self
                .begin_watch(self.context(owner, pid))
                .map_err(|e| failure_reply(call, e))?;
            self.owners.insert(owner.into(), Owner { pid, watch });
        }
        let context = self.context(owner, pid);
        let cancelled = Arc::new(AtomicBool::new(false));
        let approval = handle.as_ref().map(|handle| Approval {
            context: context.clone(),
            cleanup: self.cleanup.clone(),
            handle: Some(handle.clone()),
        });
        let mut header = Message::call("", PORTAL_PATH, INTERFACE, member);
        header.sender = Some(owner.into());
        header.serial = call.serial;
        self.pending.insert(
            key,
            Pending {
                owner: owner.into(),
                cancelled: cancelled.clone(),
            },
        );
        if let Some(handle) = &handle {
            self.requests.insert(handle.clone(), key);
            used.insert(handle.clone());
            self.issued_handles += 1;
        }
        let response = handle
            .as_ref()
            .map(|handle| Message::reply_to(call, vec![Value::ObjectPath(handle.clone())]));
        if !self.start(Work {
            context,
            key,
            handle,
            header,
            operation: Some(operation),
            cancelled,
            approval,
            permit,
        }) {
            return Err(not_allowed(
                call,
                "The desktop could not start the launcher request.",
            ));
        }
        Ok(response.into_iter().collect())
    }
    pub fn poll(&mut self) -> Vec<Message> {
        // Clear before observing state/queue. A completion racing the clear
        // either appears in this drain or leaves the descriptor readable.
        if let Some(wake) = &self.wake {
            let _ = wake.clear();
        }
        let mut messages = Vec::new();
        while let Ok(answer) = self.rx.try_recv() {
            let Answer {
                mut work,
                mut result,
            } = answer;
            let Some(pending) = self.pending.remove(&work.key) else {
                continue;
            };
            if let Some(handle) = &work.handle {
                self.requests.remove(handle);
            }
            if pending.cancelled.load(Ordering::Acquire) {
                continue;
            }
            if work.handle.is_some()
                && work.context.watch.as_ref().is_none_or(|w| {
                    w.status() != WatchStatus::Ready || w.cancelled.load(Ordering::Acquire)
                })
            {
                result = Err(Failure::Transport);
                work.approval.take();
            }
            let message = if let Some(handle) = &work.handle {
                let (code, results) = match result {
                    Ok(body) => {
                        let mut body = body.into_iter();
                        (
                            RESPONSE_SUCCESS,
                            dictionary(vec![
                                ("name", body.next().unwrap()),
                                ("icon", body.next().unwrap()),
                                ("token", body.next().unwrap()),
                            ]),
                        )
                    }
                    Err(reason) => (
                        if reason == Failure::Cancelled {
                            RESPONSE_CANCELLED
                        } else {
                            RESPONSE_OTHER
                        },
                        dictionary(vec![("error", Value::Str(failure_text(reason).into()))]),
                    ),
                };
                response_signal(handle, &pending.owner, code, results)
            } else {
                match result {
                    Ok(body) => Message::reply_to(&work.header, body),
                    Err(reason) => failure_reply(&work.header, reason),
                }
            };
            // Do not retain upload or icon buffers after constructing the reply.
            messages.push(message);
            self.unflushed.push(Unflushed {
                owner: pending.owner,
                _permit: work.permit,
                approval: work.approval.take(),
            });
        }
        self.retire_watches();
        messages
    }
}
impl Drop for DynamicLaunchers {
    fn drop(&mut self) {
        self.disconnect();
    }
}

fn validate_operation(context: &Context, call: &Call) -> Outcome<()> {
    Envelope {
        service: wire::SERVICE.into(),
        version: 1,
        bus_epoch: context.epoch.clone(),
        sender: context.owner.clone(),
        call: call.clone(),
    }
    .validate()
    .map_err(|_| Failure::InvalidArgument)
}
impl Context {
    fn call_envelope_valid(&self) -> Outcome<()> {
        validate_operation(self, &Call::Capabilities)
    }
}

struct Execution<'a> {
    context: &'a Context,
    operation: &'a Operation,
    cancelled: &'a AtomicBool,
}
impl Work {
    fn run(mut self) -> Answer {
        let operation = self.operation.take().unwrap();
        let ready = self
            .context
            .watch
            .as_ref()
            .ok_or(Failure::Transport)
            .and_then(|watch| watch.wait(&self.cancelled));
        let mut result = ready.and_then(|_| {
            execute(&Execution {
                context: &self.context,
                operation: &operation,
                cancelled: &self.cancelled,
            })
        });
        drop(operation);
        if self.cancelled.load(Ordering::Acquire) {
            result = Err(Failure::Cancelled);
        }
        if result.is_err() {
            self.approval.take();
        }
        Answer { work: self, result }
    }
}

/// Exactly one upload/read sequence runs on a worker; no large blob enters
/// the relay envelope. Temporary transfers are released on every exit path.
fn execute(work: &Execution<'_>) -> Outcome<Vec<Value>> {
    let context = work.context;
    let cancelled = work.cancelled;
    match work.operation {
        Operation::Prepare { call, icon } => {
            let transfer = upload(context, BlobKind::Icon, icon, cancelled)?;
            let mut call = call.clone();
            let Call::PrepareInstall { icon_transfer, .. } = &mut call else {
                unreachable!()
            };
            *icon_transfer = transfer.clone();
            let result = context.call(call, cancelled);
            context.cleanup(Call::AbortUpload { transfer });
            match result? {
                Reply::Prepared { name, token } => Ok(vec![
                    Value::Str(name),
                    icon_value(icon.clone()),
                    Value::Str(token),
                ]),
                _ => Err(Failure::Transport),
            }
        }
        Operation::Install { token, id, entry } => {
            let transfer = upload(context, BlobKind::DesktopEntry, entry, cancelled)?;
            let result = context.call(
                Call::Install {
                    token: token.clone(),
                    desktop_file_id: id.clone(),
                    entry_transfer: transfer.clone(),
                },
                cancelled,
            );
            // Aborting an already consumed transfer never rolls back an owned
            // file receipt. A lost answer leaves publication explicitly unsure.
            context.cleanup(Call::AbortUpload { transfer });
            match result {
                Ok(Reply::Installed { .. }) => Ok(Vec::new()),
                Err(Failure::Transport | Failure::Cancelled) | Ok(_) => Err(Failure::Unconfirmed),
                Err(e) => Err(e),
            }
        }
        Operation::Direct(call) => {
            let reply = context.call(call.clone(), cancelled);
            let committing = matches!(call, Call::Uninstall { .. } | Call::Launch { .. });
            let reply = match reply {
                Err(Failure::Transport | Failure::Cancelled) if committing => {
                    return Err(Failure::Unconfirmed)
                }
                other => other?,
            };
            match (call, reply) {
                (Call::Uninstall { .. }, Reply::Uninstalled { .. })
                | (Call::Launch { .. }, Reply::Launched) => Ok(Vec::new()),
                (Call::GetDesktopEntry { .. }, Reply::DesktopEntry { transfer, bytes }) => {
                    let blob =
                        read_blob(context, &transfer, bytes, wire::MAX_ENTRY_BYTES, cancelled);
                    context.cleanup(Call::ReleaseBlob { transfer });
                    let entry = String::from_utf8(blob?).map_err(|_| Failure::Transport)?;
                    if entry.contains('\0') {
                        return Err(Failure::Transport);
                    }
                    Ok(vec![Value::Str(entry)])
                }
                (
                    Call::GetIcon { .. },
                    Reply::Icon {
                        transfer,
                        bytes,
                        format,
                        size,
                    },
                ) => {
                    let blob =
                        read_blob(context, &transfer, bytes, wire::MAX_ICON_BYTES, cancelled);
                    context.cleanup(Call::ReleaseBlob { transfer });
                    let blob = blob?;
                    if format != "png"
                        || !icon::inspect_png_header(&blob).is_ok_and(|header| header.width == size)
                    {
                        return Err(Failure::Transport);
                    }
                    Ok(vec![
                        icon_value(blob),
                        Value::Str(format),
                        Value::Uint32(size),
                    ])
                }
                _ if committing => Err(Failure::Unconfirmed),
                _ => Err(Failure::Transport),
            }
        }
    }
}
fn upload(
    context: &Context,
    kind: BlobKind,
    bytes: &[u8],
    cancelled: &AtomicBool,
) -> Outcome<String> {
    let Reply::UploadReady { transfer } = context.call(
        Call::BeginUpload {
            kind,
            bytes: bytes.len() as u32,
        },
        cancelled,
    )?
    else {
        return Err(Failure::Transport);
    };
    let result = (|| {
        for (index, chunk) in bytes.chunks(wire::MAX_CHUNK_BYTES).enumerate() {
            let offset = index * wire::MAX_CHUNK_BYTES;
            let reply = context.call(
                Call::Upload {
                    transfer: transfer.clone(),
                    offset: offset as u32,
                    bytes: chunk.to_vec(),
                },
                cancelled,
            )?;
            if !matches!(reply, Reply::Uploaded { next_offset } if next_offset as usize == offset + chunk.len())
            {
                return Err(Failure::Transport);
            }
        }
        Ok(transfer.clone())
    })();
    if result.is_err() {
        context.cleanup(Call::AbortUpload { transfer });
    }
    result
}
fn read_blob(
    context: &Context,
    transfer: &str,
    total: u32,
    maximum: usize,
    cancelled: &AtomicBool,
) -> Outcome<Vec<u8>> {
    let total = total as usize;
    if total == 0 || total > maximum {
        return Err(Failure::Transport);
    }
    let mut result = Vec::with_capacity(total);
    while result.len() < total {
        let Reply::Blob {
            offset,
            bytes,
            done,
        } = context.call(
            Call::ReadBlob {
                transfer: transfer.into(),
                offset: result.len() as u32,
            },
            cancelled,
        )?
        else {
            return Err(Failure::Transport);
        };
        if offset as usize != result.len()
            || bytes.is_empty()
            || bytes.len() > wire::MAX_CHUNK_BYTES
            || bytes.len() > total - result.len()
            || done != (result.len() + bytes.len() == total)
        {
            return Err(Failure::Transport);
        }
        result.extend(bytes);
    }
    Ok(result)
}

fn icon_value(bytes: Vec<u8>) -> Value {
    Value::Variant(Box::new(Value::Struct(vec![
        Value::Str("bytes".into()),
        Value::Variant(Box::new(Value::Bytes(bytes))),
    ])))
}
fn parse_icon(value: &Value) -> Option<Vec<u8>> {
    let Value::Variant(serialized) = value else {
        return None;
    };
    let bytes = icon::serialized_bytes(serialized).ok()?;
    icon::inspect_png_header(&bytes).ok()?;
    Some(bytes.into_owned())
}
fn text(value: &Value, maximum: usize, empty: bool) -> Option<&str> {
    match value {
        Value::Str(s)
            if s.len() <= maximum
                && (empty || !s.is_empty())
                && !s.chars().any(char::is_control) =>
        {
            Some(s)
        }
        _ => None,
    }
}
fn parent_window(parent: &str) -> bool {
    parent.is_empty()
        || parent.strip_prefix("x11:").is_some_and(|s| {
            !s.is_empty() && s.len() <= 16 && s.bytes().all(|b| b.is_ascii_hexdigit())
        })
        || parent
            .strip_prefix("wayland:")
            .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_graphic()))
}
fn web_target(target: &str) -> bool {
    target
        .strip_prefix("https://")
        .or_else(|| target.strip_prefix("http://"))
        .is_some_and(|s| {
            !s.is_empty() && !s.starts_with('/') && !s.chars().any(char::is_whitespace)
        })
}
fn typed_text(
    options: &BTreeMap<&str, &Value>,
    key: &str,
    maximum: usize,
    empty: bool,
) -> Outcome<Option<String>> {
    match options.get(key) {
        None => Ok(None),
        Some(v) => text(v, maximum, empty)
            .map(|s| Some(s.into()))
            .ok_or(Failure::InvalidArgument),
    }
}
fn typed_bool(options: &BTreeMap<&str, &Value>, key: &str, default: bool) -> Outcome<bool> {
    match options.get(key) {
        None => Ok(default),
        Some(Value::Bool(b)) => Ok(*b),
        _ => Err(Failure::InvalidArgument),
    }
}
fn typed_u32(options: &BTreeMap<&str, &Value>, key: &str, default: u32) -> Outcome<u32> {
    match options.get(key) {
        None => Ok(default),
        Some(Value::Uint32(n)) => Ok(*n),
        _ => Err(Failure::InvalidArgument),
    }
}
fn options(value: &Value) -> Option<BTreeMap<&str, &Value>> {
    let Value::Array { element, items } = value else {
        return None;
    };
    if element != "{sv}" || items.len() > MAX_OPTIONS {
        return None;
    }
    let mut result = BTreeMap::new();
    let mut budget = MAX_OPTION_BYTES;
    for item in items {
        let Value::DictEntry(key, value) = item else {
            return None;
        };
        let Value::Str(key) = key.as_ref() else {
            return None;
        };
        let Value::Variant(value) = value.as_ref() else {
            return None;
        };
        if key.is_empty()
            || key.len() > 128
            || !key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
        {
            return None;
        }
        budget = budget.checked_sub(key.len())?;
        ordinary(value, 0, &mut budget)?;
        if result.insert(key.as_str(), value.as_ref()).is_some() {
            return None;
        }
    }
    Some(result)
}
/// Extension keys are ignored as the portal convention requires, but their
/// values still obey a shared byte/depth budget and may never hide handles.
fn ordinary(value: &Value, depth: usize, budget: &mut usize) -> Option<()> {
    if depth > 8 {
        return None;
    }
    *budget = budget.checked_sub(8)?;
    match value {
        Value::UnixFd(_) => return None,
        Value::Str(s) | Value::ObjectPath(s) | Value::Signature(s) => {
            *budget = budget.checked_sub(s.len())?;
        }
        Value::Bytes(b) => {
            *budget = budget.checked_sub(b.len())?;
        }
        Value::Variant(v) => ordinary(v, depth + 1, budget)?,
        Value::Array { element, items } => {
            if items.len() > 256 {
                return None;
            }
            if element == "{sv}" {
                exact_dictionary(Some(value))?;
            }
            let mut keys = Vec::new();
            for item in items {
                if item.signature() != *element {
                    return None;
                }
                if element.starts_with('{') {
                    let Value::DictEntry(key, _) = item else {
                        return None;
                    };
                    if keys.contains(&key.as_ref()) {
                        return None;
                    }
                    keys.push(key.as_ref());
                }
                ordinary(item, depth + 1, budget)?;
            }
        }
        Value::Struct(items) => {
            for item in items {
                ordinary(item, depth + 1, budget)?;
            }
        }
        Value::DictEntry(k, v) => {
            ordinary(k, depth + 1, budget)?;
            ordinary(v, depth + 1, budget)?;
        }
        _ => {}
    }
    Some(())
}
fn failure_text(reason: Failure) -> &'static str {
    match reason {
        Failure::Cancelled => "The request was cancelled.",
        Failure::InvalidArgument => "The launcher arguments are invalid.",
        Failure::NotAllowed => {
            "This application is not allowed to perform that launcher operation."
        }
        Failure::Unsupported => "This launcher operation is unavailable.",
        Failure::Limit => "Too many launcher requests are waiting.",
        Failure::NotFound => "The launcher was not found.",
        Failure::SourceChanged => "The launcher source changed before the operation finished.",
        Failure::Conflict => "An existing file prevents this launcher operation.",
        Failure::Transport => "The desktop could not answer the launcher request.",
        Failure::Unconfirmed => {
            "The launcher operation may have finished, but its result could not be confirmed."
        }
    }
}
fn failure_reply(call: &Message, reason: Failure) -> Message {
    let name = match reason {
        Failure::InvalidArgument => INVALID_ARGUMENT,
        Failure::NotAllowed => NOT_ALLOWED,
        _ => "org.freedesktop.portal.Error.Failed",
    };
    Message::error_to(call, name, failure_text(reason))
}

#[cfg(test)]
mod tests;
