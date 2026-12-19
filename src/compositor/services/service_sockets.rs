//! Broker custody of revocable, authenticated Unix stream endpoints.
//!
//! Policy lives in the generation. Every lease keeps its original service
//! request as a registration, and shutdown ends every duplicated or forked
//! descriptor without waiting for the helper to cooperate.

use super::*;
use crate::desktop_protocol::{
    DesktopServiceSocketFailure as Failure, DesktopServiceSocketLease, DesktopServiceSocketOutcome,
    DesktopServiceSocketRevocation as Revocation, MAX_SERVICE_SOCKET_LEASES,
    MAX_SERVICE_SOCKET_LEASES_PER_APPLICATION,
};
use crate::socket_end::EndOnDrop;
use seeddesk_core::service_principal::DelegatedProcessIdentity;

/// Readable when a held socket or process ends. Ordinary queued socket bytes
/// belong to its protocol reader and never wake this observer.
#[derive(Debug)]
struct Endings {
    queue: OwnedFd,
    held: Vec<OwnedFd>,
}

impl Endings {
    fn new() -> io::Result<Self> {
        // SAFETY: epoll_create1 has no pointer arguments and returns a new fd.
        let fd = unsafe { libc::epoll_create1(libc::EPOLL_CLOEXEC) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            // SAFETY: the successful call returned this owned descriptor.
            queue: unsafe { OwnedFd::from_raw_fd(fd) },
            held: Vec::new(),
        })
    }

    fn add(&mut self, fd: &impl AsFd, events: u32) -> io::Result<()> {
        let held = fd.as_fd().try_clone_to_owned()?;
        self.observe(&held, events)?;
        self.held.push(held);
        Ok(())
    }

    fn observe(&self, held: &impl AsFd, events: u32) -> io::Result<()> {
        let mut event = libc::epoll_event { events, u64: 0 };
        // SAFETY: both descriptors are held and event is initialized.
        if unsafe {
            libc::epoll_ctl(
                self.queue.as_raw_fd(),
                libc::EPOLL_CTL_ADD,
                held.as_fd().as_raw_fd(),
                &mut event,
            )
        } < 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    fn socket(&mut self, fd: &impl AsFd) -> io::Result<()> {
        self.add(
            fd,
            (libc::EPOLLRDHUP | libc::EPOLLHUP | libc::EPOLLERR) as u32,
        )
    }
}

impl AsFd for Endings {
    fn as_fd(&self) -> std::os::fd::BorrowedFd<'_> {
        self.queue.as_fd()
    }
}

/// A request or lease owns its registration, including every early-return and
/// revocation path. The one-shot source only wakes the ordinary retirement pass.
pub(super) struct LifetimeWatch {
    handle: LoopHandle<'static, Runtime>,
    token: smithay::reexports::calloop::RegistrationToken,
    processes: Vec<(DesktopApplicationInstance, seeddesk_wait::Process)>,
}

impl LifetimeWatch {
    fn install(handle: &LoopHandle<'static, Runtime>, endings: Endings) -> Result<Self> {
        let token = handle.insert_source(
            Generic::new(endings, Interest::READ, Mode::Level),
            |_, _, _| Ok(PostAction::Remove),
        )?;
        Ok(Self {
            handle: handle.clone(),
            token,
            processes: Vec::new(),
        })
    }

    pub(super) fn for_socket(
        handle: &LoopHandle<'static, Runtime>,
        socket: &impl AsFd,
    ) -> Option<Self> {
        let mut endings = Endings::new().ok()?;
        endings.socket(socket).ok()?;
        Self::install(handle, endings).ok()
    }

    pub(super) fn new(
        handle: &LoopHandle<'static, Runtime>,
        socket: &impl AsFd,
        helper: DesktopApplicationInstance,
        owner: DesktopApplicationInstance,
        subject: Option<&ServiceSubject>,
    ) -> Option<Self> {
        let install = || -> Result<Self> {
            let mut endings = Endings::new()?;
            endings.socket(socket)?;
            let mut processes = Vec::new();
            for instance in [helper, owner] {
                if let DesktopApplicationInstance::Process { pid, .. } = instance {
                    let process = seeddesk_wait::Process::pin(pid)?.context("process ended")?;
                    ensure!(process_live(instance), "process changed or ended");
                    endings.observe(&process, libc::EPOLLIN as u32)?;
                    processes.push((instance, process));
                }
            }
            if let Some(subject) = subject {
                endings.add(&subject.process, libc::EPOLLIN as u32)?;
            }
            let mut watch = Self::install(handle, endings)?;
            watch.processes = processes;
            Ok(watch)
        };
        match install() {
            Ok(watch) => Some(watch),
            Err(error) => {
                debug!(event = "service_lifetime_watch_unavailable", %error);
                None
            }
        }
    }
}

impl Drop for LifetimeWatch {
    fn drop(&mut self) {
        self.handle.remove(self.token);
    }
}

/// Exact authenticated caller custody. The process handle is retained for the
/// whole registration, so helper/forked socket copies cannot prolong access
/// after the delegated caller exits or its numeric PID is reused.
pub(super) struct ServiceSubject {
    birth: DelegatedProcessIdentity,
    process: seeddesk_wait::Process,
}

impl ServiceSubject {
    pub(super) fn pin(birth: DelegatedProcessIdentity) -> Result<Arc<Self>> {
        birth.validate()?;
        let identity = DesktopApplicationInstance::Process {
            pid: birth.pid,
            start_ticks: birth.start_ticks,
        };
        ensure!(process_live(identity), "the service caller has ended");
        let process =
            seeddesk_wait::Process::pin(birth.pid)?.context("the service caller has ended")?;
        ensure!(
            process_live(identity) && !process.ended()?,
            "the service caller changed or ended"
        );
        Ok(Arc::new(Self { birth, process }))
    }

    pub(super) fn live(&self) -> bool {
        self.process.ended().is_ok_and(|ended| !ended)
    }

    pub(super) fn birth(&self) -> DelegatedProcessIdentity {
        self.birth
    }
}

struct Lease {
    fact: DesktopServiceSocketLease,
    endpoint: EndOnDrop<OwnedFd>,
    helper: DesktopApplicationInstance,
    subject: Option<Arc<ServiceSubject>>,
    ending_watch: Option<LifetimeWatch>,
}

pub(super) struct ServiceSockets {
    leases: BTreeMap<u64, Lease>,
    next_id: Option<u64>,
}

impl ServiceSockets {
    pub(super) fn new() -> Self {
        Self {
            leases: BTreeMap::new(),
            next_id: Some(1),
        }
    }
}

/// Each pidfd was pinned and checked against the authenticated birth at
/// registration. Reuse it even between dispatch and retirement, when the
/// process may have just exited. Only the fallback reopens /proc each turn.
pub(super) fn watched_live(
    watch: Option<&LifetimeWatch>,
    instance: DesktopApplicationInstance,
) -> bool {
    if let Some((_, process)) = watch.and_then(|watch| {
        watch
            .processes
            .iter()
            .find(|(identity, _)| *identity == instance)
    }) {
        return process.ended().is_ok_and(|ended| !ended);
    }
    process_live(instance)
}

pub(super) fn process_live(instance: DesktopApplicationInstance) -> bool {
    match instance {
        DesktopApplicationInstance::Process { pid, start_ticks } => {
            start_ticks != 0
                && process_state_and_start_ticks(pid).is_ok_and(|(state, ticks)| {
                    ticks == start_ticks && !matches!(state, 'Z' | 'X' | 'x')
                })
        }
        DesktopApplicationInstance::Launch { serial } => serial != 0,
    }
}

fn socket_integer(socket: &OwnedFd, name: libc::c_int) -> Result<libc::c_int> {
    let mut value = 0;
    let mut length = std::mem::size_of_val(&value) as libc::socklen_t;
    // SAFETY: both writable outputs have the declared sizes and socket is held.
    ensure!(
        unsafe {
            libc::getsockopt(
                socket.as_raw_fd(),
                libc::SOL_SOCKET,
                name,
                (&raw mut value).cast(),
                &raw mut length,
            )
        } == 0
            && length as usize == std::mem::size_of_val(&value),
        "invalid socket option"
    );
    Ok(value)
}

fn endpoint_closed(socket: &OwnedFd) -> bool {
    let mut watched = libc::pollfd {
        fd: socket.as_raw_fd(),
        events: libc::POLLRDHUP,
        revents: 0,
    };
    // SAFETY: a single held socket and one writable poll entry, no blocking.
    let result = unsafe { libc::poll(&raw mut watched, 1, 0) };
    (result < 0 && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted)
        || watched.revents & (libc::POLLRDHUP | libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0
}

fn validate_socket(socket: &OwnedFd, uid: u32) -> Result<()> {
    ensure!(
        socket_integer(socket, libc::SO_DOMAIN)? == libc::AF_UNIX,
        "not a Unix socket"
    );
    ensure!(
        socket_integer(socket, libc::SO_TYPE)? == libc::SOCK_STREAM,
        "not a stream socket"
    );
    ensure!(
        socket_integer(socket, libc::SO_ACCEPTCONN)? == 0,
        "a listener is not an endpoint"
    );
    ensure!(
        socket_integer(socket, libc::SO_ERROR)? == 0,
        "socket has an error"
    );
    let mut address = std::mem::MaybeUninit::<libc::sockaddr_storage>::uninit();
    let mut length = std::mem::size_of::<libc::sockaddr_storage>() as libc::socklen_t;
    // SAFETY: address has room for every socket address, and socket is held.
    ensure!(
        unsafe {
            libc::getpeername(
                socket.as_raw_fd(),
                address.as_mut_ptr().cast(),
                &raw mut length,
            )
        } == 0,
        "socket is not connected"
    );
    let mut credentials = std::mem::MaybeUninit::<libc::ucred>::uninit();
    length = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: credentials has the declared size and is read only on success.
    ensure!(
        unsafe {
            libc::getsockopt(
                socket.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                credentials.as_mut_ptr().cast(),
                &raw mut length,
            )
        } == 0
            && length as usize == std::mem::size_of::<libc::ucred>(),
        "socket has no credentials"
    );
    // SAFETY: getsockopt initialized the complete credentials value above.
    ensure!(
        unsafe { credentials.assume_init() }.uid == uid,
        "socket peer belongs to another user"
    );
    ensure!(!endpoint_closed(socket), "socket has ended");
    Ok(())
}

impl Runtime {
    pub(super) fn adopt_service_socket(
        &mut self,
        request: u64,
        application_instance: DesktopApplicationInstance,
    ) {
        let outcome = match self.adopt_service_socket_now(request, application_instance) {
            Ok(lease) => DesktopServiceSocketOutcome::Adopted { lease },
            Err(reason) => DesktopServiceSocketOutcome::Refused { reason },
        };
        self.dispatch_desktop_event(DesktopEvent::ServiceSocketAdopted {
            request,
            application_instance,
            outcome,
        });
    }

    fn adopt_service_socket_now(
        &mut self,
        request: u64,
        owner: DesktopApplicationInstance,
    ) -> std::result::Result<DesktopServiceSocketLease, Failure> {
        let pending = self
            .desktop_service_requests
            .iter_mut()
            .find(|pending| pending.request == request)
            .ok_or(Failure::RequestUnavailable)?;
        if pending.active_desktop || pending.application_instance != owner {
            return Err(Failure::WrongOwner);
        }
        // Consume only after authenticating the exact request and owner. Every
        // subsequent refusal shuts the offered endpoint down, duplicates too.
        let endpoint = pending
            .descriptor
            .take()
            .ok_or(Failure::DescriptorUnavailable)?;
        if pending.transport_retired
            || desktop_service::connection_closed(&pending.connection)
            || !process_live(pending.helper_process)
            || pending
                .subject
                .as_ref()
                .is_some_and(|subject| !subject.live())
        {
            return Err(Failure::RequestUnavailable);
        }
        if self.input_suspended {
            return Err(Failure::SessionInactive);
        }
        if !process_live(owner)
            || matches!(owner, DesktopApplicationInstance::Launch { .. })
                && !self
                    .application_children
                    .iter()
                    .any(|application| application.instance == owner)
        {
            return Err(Failure::WrongOwner);
        }
        validate_socket(&endpoint, self.application_session.uid)
            .map_err(|_| Failure::InvalidSocket)?;
        if self.service_sockets.leases.len() >= MAX_SERVICE_SOCKET_LEASES
            || self
                .service_sockets
                .leases
                .values()
                .filter(|lease| lease.fact.application_instance == owner)
                .count()
                >= MAX_SERVICE_SOCKET_LEASES_PER_APPLICATION
        {
            return Err(Failure::Capacity);
        }
        // checked_add exhausts the namespace permanently rather than wrapping
        // into an old token. A request owns at most one endpoint.
        let id = self.service_sockets.next_id.ok_or(Failure::Capacity)?;
        if self
            .service_sockets
            .leases
            .values()
            .any(|lease| lease.fact.request == request)
        {
            return Err(Failure::DescriptorUnavailable);
        }
        self.service_sockets.next_id = id.checked_add(1);
        let fact = DesktopServiceSocketLease {
            id,
            request,
            application_instance: owner,
        };
        let ending_watch = LifetimeWatch::new(
            &self.loop_handle,
            &*endpoint,
            pending.helper_process,
            owner,
            pending.subject.as_deref(),
        );
        self.service_sockets.leases.insert(
            id,
            Lease {
                fact,
                endpoint,
                helper: pending.helper_process,
                subject: pending.subject.clone(),
                ending_watch,
            },
        );
        self.publish_service_sockets();
        Ok(fact)
    }

    fn publish_service_sockets(&mut self) {
        self.wayland.desktop_service_sockets = self
            .service_sockets
            .leases
            .values()
            .map(|lease| lease.fact)
            .collect();
    }

    fn revoke_service_socket(&mut self, fact: DesktopServiceSocketLease, reason: Revocation) {
        if !self
            .service_sockets
            .leases
            .get(&fact.id)
            .is_some_and(|lease| lease.fact == fact)
        {
            return;
        }
        // EndOnDrop calls shutdown before any event or canonical removal is
        // visible. Closing one fd alone leaves forked copies usable.
        drop(self.service_sockets.leases.remove(&fact.id));
        self.publish_service_sockets();
        self.dispatch_desktop_event(DesktopEvent::ServiceSocketRevoked {
            lease: fact,
            reason,
        });
    }

    /// Apply only explicit revocations in an admitted response before its
    /// visual state. The ordinary action pass is idempotent afterwards.
    pub(super) fn revoke_service_sockets_before_response(&mut self, action: &DesktopAction) {
        let actions = match action {
            DesktopAction::Batch { actions }
                if actions.len() <= MAX_DESKTOP_ACTIONS
                    && !actions
                        .iter()
                        .any(|action| matches!(action, DesktopAction::Batch { .. })) =>
            {
                actions.as_slice()
            }
            DesktopAction::Batch { .. } => return,
            action => std::slice::from_ref(action),
        };
        for action in actions {
            if let DesktopAction::RevokeServiceSockets { leases } = action {
                self.revoke_service_sockets(leases.clone());
            }
        }
    }

    pub(super) fn revoke_service_sockets(&mut self, leases: Vec<DesktopServiceSocketLease>) {
        if leases.len() > MAX_SERVICE_SOCKET_LEASES {
            return;
        }
        for lease in leases {
            self.revoke_service_socket(lease, Revocation::Requested);
        }
    }

    pub(super) fn revoke_service_sockets_for_request(&mut self, request: u64) {
        let facts = self
            .service_sockets
            .leases
            .values()
            .filter(|lease| lease.fact.request == request)
            .map(|lease| lease.fact)
            .collect::<Vec<_>>();
        for fact in facts {
            self.revoke_service_socket(fact, Revocation::RegistrationClosed);
        }
    }

    pub(super) fn revoke_all_service_sockets(&mut self) {
        let facts = self.wayland.desktop_service_sockets.clone();
        for fact in facts {
            self.revoke_service_socket(fact, Revocation::SessionInactive);
        }
    }

    /// Only failed observer setup needs the bounded fallback.
    pub(super) fn service_lifetimes_need_poll(&self) -> bool {
        self.service_sockets
            .leases
            .values()
            .any(|lease| lease.ending_watch.is_none())
            || self
                .desktop_service_requests
                .iter()
                .any(|pending| !pending.transport_retired && pending.ending_watch.is_none())
    }

    pub(super) fn maintain_service_sockets(&mut self) {
        let ended = self
            .service_sockets
            .leases
            .values()
            .filter_map(|lease| {
                let reason = if !watched_live(lease.ending_watch.as_ref(), lease.helper) {
                    Revocation::HelperExited
                } else if lease
                    .subject
                    .as_ref()
                    .is_some_and(|subject| !subject.live())
                    || !watched_live(lease.ending_watch.as_ref(), lease.fact.application_instance)
                    || matches!(
                        lease.fact.application_instance,
                        DesktopApplicationInstance::Launch { .. }
                    ) && !self
                        .application_children
                        .iter()
                        .any(|application| application.instance == lease.fact.application_instance)
                {
                    Revocation::OwnerExited
                } else if !self.desktop_service_requests.iter().any(|pending| {
                    pending.request == lease.fact.request
                        && pending.application_instance == lease.fact.application_instance
                        && !pending.transport_retired
                        && !desktop_service::connection_closed(&pending.connection)
                }) {
                    Revocation::RegistrationClosed
                } else if endpoint_closed(&lease.endpoint) {
                    Revocation::EndpointClosed
                } else {
                    return None;
                };
                Some((lease.fact, reason))
            })
            .collect::<Vec<_>>();
        for (fact, reason) in ended {
            self.revoke_service_socket(fact, reason);
        }
    }
}

#[cfg(test)]
mod lifetime_tests {
    use super::*;

    #[test]
    fn registration_keeps_the_handle_for_the_authenticated_birth_only() {
        let event_loop: EventLoop<'static, Runtime> = EventLoop::try_new().unwrap();
        let (socket, _peer) = UnixStream::pair().unwrap();
        let pid = std::process::id();
        let (_, start_ticks) = process_state_and_start_ticks(pid).unwrap();
        let helper = DesktopApplicationInstance::Process { pid, start_ticks };
        let owner = DesktopApplicationInstance::Launch { serial: 1 };
        let watch = LifetimeWatch::new(&event_loop.handle(), &socket, helper, owner, None).unwrap();
        assert_eq!(watch.processes.len(), 1);
        assert!(watched_live(Some(&watch), helper));
        assert!(watched_live(Some(&watch), owner));
        let reused = DesktopApplicationInstance::Process {
            pid,
            start_ticks: start_ticks + 1,
        };
        assert!(!watched_live(Some(&watch), reused));
        assert!(LifetimeWatch::new(&event_loop.handle(), &socket, reused, owner, None).is_none());
        assert!(watched_live(None, helper));
    }

    #[test]
    fn socket_endings_ignore_payload_and_notice_half_close() {
        let (socket, mut peer) = UnixStream::pair().unwrap();
        let mut endings = Endings::new().unwrap();
        endings.socket(&socket).unwrap();
        peer.write_all(b"belongs to the protocol").unwrap();
        assert!(!seeddesk_wait::ready(
            &endings,
            seeddesk_wait::Interest::Readable,
            &seeddesk_wait::Now
        )
        .unwrap());
        peer.shutdown(Shutdown::Write).unwrap();
        assert!(seeddesk_wait::ready(
            &endings,
            seeddesk_wait::Interest::Readable,
            &seeddesk_wait::Now
        )
        .unwrap());
        let mut payload = [0; 23];
        (&socket).read_exact(&mut payload).unwrap();
        assert_eq!(&payload, b"belongs to the protocol");
    }
}
