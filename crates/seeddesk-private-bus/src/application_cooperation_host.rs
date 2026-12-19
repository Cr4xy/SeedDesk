//! Broker-admitted leases share one source connection per live application bus.
//! Setup handshakes run only on the owned finite pool; all steady dispatch and
//! per-lease readiness stay on this loop. The broker alone retires the process.

use std::{
    any::Any,
    collections::{BTreeMap, BTreeSet},
    io,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::net::UnixStream,
    },
    sync::Arc,
};

use crate::{
    application_cooperation::{
        discovery::{PeerIdentity, SocketIdentity},
        registry::{Domain, LeaseId, Registry, SourceEvent, SourceSetupResult, Transport},
    },
    application_cooperation_startup::{Job, Pool},
};
use anyhow::{ensure, Context, Result};
use seeddesk_core::{
    application_cooperation::CooperationRegistry,
    cooperation_host::{ControlReader, HostBusIdentity, HostControl, HostReply, ReplyWriter},
    socket_end::EndOnDrop,
};

pub fn run_inherited() -> Result<()> {
    ensure!(
        std::env::args_os().count() == 2,
        "unexpected cooperation host arguments"
    );
    let fd = seeddesk_core::descriptor_slots::Slot::COOPERATION_CONTROL.number();
    // Only the broker's accepted launch recipe maps this capability. No path
    // or caller-provided address can introduce host control authority.
    ensure!(
        unsafe { libc::fcntl(fd, libc::F_GETFD) } >= 0,
        "the cooperation host has no inherited control socket"
    );
    // SAFETY: this entry point takes the single inherited descriptor once.
    let control = UnixStream::from(unsafe { OwnedFd::from_raw_fd(fd) });
    ensure!(
        unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } == 0,
        "the cooperation host could not protect its control descriptor"
    );
    let mut kind = 0_i32;
    let mut length = std::mem::size_of_val(&kind) as libc::socklen_t;
    let result = unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_TYPE,
            (&raw mut kind).cast(),
            &raw mut length,
        )
    };
    ensure!(
        result == 0 && kind == libc::SOCK_STREAM,
        "the cooperation control descriptor is not a stream socket"
    );
    // SAFETY: reads only this accepted helper's account identity.
    let uid = unsafe { libc::getuid() };
    Host::new(
        control,
        crate::application_cooperation_domains::Domains::default(),
        uid,
    )?
    .run()
}

pub trait HostDomains: Domain {
    fn register(
        &mut self,
        lease: LeaseId,
        bus: PeerIdentity,
        declaration: CooperationRegistry,
        application: String,
        registry: &mut Registry,
    ) -> Result<()>;
    fn ready(&self, lease: LeaseId, transport: &Transport) -> Result<bool>;
    fn deregister(
        &mut self,
        lease: LeaseId,
        registry: &mut Registry,
        transport: &mut Transport,
    ) -> Result<()>;
    fn turn(&mut self, registry: &mut Registry, transport: &mut Transport) -> Result<()>;
    fn poll_entries(&self) -> Vec<libc::pollfd>;
    fn has_buffered_messages(&self) -> bool;
    fn take_setup(&mut self, token: u64, transport: &Transport) -> Result<Option<Job>>;
    fn complete_setup(
        &mut self,
        result: Box<dyn Any + Send>,
        registry: &mut Registry,
        transport: &mut Transport,
    ) -> Vec<LeaseId>;
}

struct BusLease {
    bus: PeerIdentity,
    stream: EndOnDrop<UnixStream>,
}

pub struct Host<D> {
    // Cancel and join every handshake before dropping source/domain custody.
    pool: Pool,
    retry: Option<Job>,
    control: EndOnDrop<UnixStream>,
    reader: ControlReader,
    replies: ReplyWriter,
    registry: Registry,
    transport: Transport,
    domains: D,
    buses: BTreeMap<u64, BusLease>,
    awaiting: BTreeSet<u64>,
    next_job: u64,
    source_next: bool,
    uid: u32,
}

impl<D: HostDomains> Host<D> {
    pub fn new(control: UnixStream, domains: D, uid: u32) -> Result<Self> {
        control.set_nonblocking(true)?;
        Ok(Self {
            pool: Pool::new()?,
            retry: None,
            control: EndOnDrop::new(control),
            reader: ControlReader::default(),
            replies: ReplyWriter::default(),
            registry: Registry::default(),
            transport: Transport::new(uid),
            domains,
            buses: BTreeMap::new(),
            awaiting: BTreeSet::new(),
            next_job: 1,
            source_next: true,
            uid,
        })
    }

    pub fn run(mut self) -> Result<()> {
        loop {
            if !self.control_turn()? {
                return Ok(());
            }
            self.turn()?;
            self.replies.flush(&self.control)?;
            // Zero leases is intentionally idle. Only the broker can fence
            // its admission mailbox and then send Stop or end control.
            if self.pool.has_completed()
                || self.transport.has_buffered_messages()
                || self.domains.has_buffered_messages()
            {
                continue;
            }
            let mut control = poll_entry(self.control.as_raw_fd());
            if self.replies.wants_write() {
                control.events |= libc::POLLOUT;
            }
            let mut entries = vec![control, poll_entry(self.pool.fd().as_raw_fd())];
            entries.extend(
                self.buses
                    .values()
                    .map(|lease| poll_entry(lease.stream.as_raw_fd())),
            );
            entries.extend(self.transport.poll_entries());
            entries.extend(self.domains.poll_entries());
            // SAFETY: all descriptors and initialized entries live through poll.
            let result =
                unsafe { libc::poll(entries.as_mut_ptr(), entries.len() as libc::nfds_t, -1) };
            if result < 0 && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                return Err(io::Error::last_os_error().into());
            }
        }
    }

    fn control_turn(&mut self) -> Result<bool> {
        let Some((command, mut descriptors)) = self.reader.read(&self.control)? else {
            return Ok(true);
        };
        let Some(lease) = command.lease() else {
            return Ok(false);
        };
        ensure!(
            !self.buses.contains_key(&lease),
            "the broker reused a live cooperation lease"
        );
        let result = match command {
            HostControl::RegisterLaunch {
                bus,
                registry,
                separate,
                application,
                ..
            } => {
                if separate {
                    Err(anyhow::anyhow!("Separate launch has no cooperation lease"))
                } else {
                    let stream =
                        UnixStream::from(descriptors.pop().context("missing launch lease")?);
                    let connected =
                        UnixStream::from(descriptors.pop().context("missing bus proof")?);
                    self.register_bus(lease, bus, registry, application, connected, stream)
                }
            }
            HostControl::Stop {} => unreachable!("stop has no lease"),
        };
        match result {
            Ok(()) => {
                self.awaiting.insert(lease);
            }
            Err(error) => self.refuse(lease, &error)?,
        }
        Ok(true)
    }

    fn register_bus(
        &mut self,
        lease: u64,
        registered: HostBusIdentity,
        declaration: CooperationRegistry,
        application: String,
        connected: UnixStream,
        stream: UnixStream,
    ) -> Result<()> {
        let bus = checked_bus(&registered, &connected, self.uid)?;
        stream.set_nonblocking(true)?;
        self.domains.register(
            LeaseId(lease),
            bus.clone(),
            declaration,
            application,
            &mut self.registry,
        )?;
        self.buses.insert(
            lease,
            BusLease {
                bus,
                stream: EndOnDrop::new(stream),
            },
        );
        // This raw FD proves the daemon, while Transport owns its single,
        // separately authenticated source connection on the same endpoint.
        drop(connected);
        Ok(())
    }

    fn events(&mut self, events: Vec<SourceEvent>) -> Result<()> {
        for event in events {
            if let Err(error) =
                self.domains
                    .source_event(&event, &mut self.registry, &mut self.transport)
            {
                // Adapters fence the failing connection. The source remains
                // available to the other domains and application buses.
                eprintln!("cooperation_domain_event_failed: {error:#}");
            }
            if let SourceEvent::Removed { bus } = event {
                self.end_bus(&bus)?;
            }
        }
        Ok(())
    }

    fn end_bus(&mut self, bus: &PeerIdentity) -> Result<()> {
        let leases = self
            .buses
            .iter()
            .filter(|(_, entry)| &entry.bus == bus)
            .map(|(lease, _)| *lease)
            .collect::<Vec<_>>();
        for lease in leases {
            if self.awaiting.contains(&lease) {
                self.refuse(
                    lease,
                    &anyhow::anyhow!("the application bus ended during setup"),
                )?;
            } else {
                self.release_bus(lease);
            }
        }
        self.registry.release_bus(bus);
        Ok(())
    }

    fn release_bus(&mut self, lease: u64) {
        if let Err(error) =
            self.domains
                .deregister(LeaseId(lease), &mut self.registry, &mut self.transport)
        {
            eprintln!("cooperation_domain_release_failed: {error:#}");
        }
        self.buses.remove(&lease);
        self.awaiting.remove(&lease);
    }

    fn refuse(&mut self, lease: u64, error: &anyhow::Error) -> Result<()> {
        self.release_bus(lease);
        eprintln!("cooperation_lease_refused: {error:#}");
        self.replies.enqueue(HostReply::Refused { lease })
    }

    fn complete_jobs(&mut self) -> Result<()> {
        for completed in self.pool.drain() {
            match completed.result.downcast::<SourceSetupResult>() {
                Ok(result) => {
                    let bus = result.bus().clone();
                    match self.transport.complete_setup(*result, &self.registry) {
                        Ok(events) => self.events(events)?,
                        Err(error) => {
                            eprintln!("cooperation_source_setup_failed: {error:#}");
                            self.end_bus(&bus)?;
                        }
                    }
                }
                Err(result) => {
                    let failed = self.domains.complete_setup(
                        result,
                        &mut self.registry,
                        &mut self.transport,
                    );
                    for LeaseId(lease) in failed {
                        if self.awaiting.contains(&lease) {
                            self.refuse(
                                lease,
                                &anyhow::anyhow!("the controller connection could not start"),
                            )?;
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn source_job(&mut self, token: u64) -> Option<Job> {
        let setup = self.transport.take_setups_up_to(1).pop()?;
        let cancel = setup.cancel_handle();
        Some(Job::new(
            token,
            move || setup.open(),
            Arc::new(move || cancel.cancel()),
        ))
    }

    fn schedule_jobs(&mut self) -> Result<()> {
        if let Some(job) = self.retry.take() {
            if let Err(job) = self.pool.try_submit(job) {
                self.retry = Some(job);
                return Ok(());
            }
        }
        while self.pool.available() != 0 {
            let token = self.next_job;
            self.next_job = self
                .next_job
                .checked_add(1)
                .context("cooperation job identity exhausted")?;
            self.source_next = !self.source_next;
            let job = if self.source_next {
                if let Some(job) = self.source_job(token) {
                    Some(job)
                } else {
                    self.domains.take_setup(token, &self.transport)?
                }
            } else {
                let domain = self.domains.take_setup(token, &self.transport)?;
                domain.or_else(|| self.source_job(token))
            };
            let Some(job) = job else {
                break;
            };
            if let Err(job) = self.pool.try_submit(job) {
                self.retry = Some(job);
                break;
            }
        }
        Ok(())
    }

    fn acknowledge_ready(&mut self) -> Result<()> {
        for lease in self.awaiting.iter().copied().collect::<Vec<_>>() {
            let Some(entry) = self.buses.get(&lease) else {
                continue;
            };
            if !self.transport.ready(&entry.bus) {
                continue;
            }
            match self.domains.ready(LeaseId(lease), &self.transport) {
                Ok(true) => {
                    self.awaiting.remove(&lease);
                    self.replies.enqueue(HostReply::Ready { lease })?;
                }
                Ok(false) => {}
                Err(error) => self.refuse(lease, &error)?,
            }
        }
        Ok(())
    }

    fn turn(&mut self) -> Result<()> {
        self.complete_jobs()?;
        let ended = self
            .buses
            .iter()
            .filter_map(|(id, lease)| {
                let mut byte: u8 = 0;
                // A lifetime-only lease admits no application bytes.
                let received = unsafe {
                    libc::recv(
                        lease.stream.as_raw_fd(),
                        (&raw mut byte).cast(),
                        1,
                        libc::MSG_DONTWAIT | libc::MSG_PEEK,
                    )
                };
                (received >= 0
                    || io::Error::last_os_error().kind() != io::ErrorKind::WouldBlock
                    || !lease.bus.socket.is_current())
                .then_some(*id)
            })
            .collect::<Vec<_>>();
        for lease in ended {
            if self.awaiting.contains(&lease) {
                self.refuse(
                    lease,
                    &anyhow::anyhow!("the launch lease ended during setup"),
                )?;
            } else {
                self.release_bus(lease);
            }
        }
        match self.transport.reconcile(&self.registry) {
            Ok(events) => self.events(events)?,
            Err(error) => eprintln!("cooperation_source_reconcile_failed: {error:#}"),
        }
        let events = self.transport.pump();
        self.events(events)?;
        if let Err(error) = self.domains.turn(&mut self.registry, &mut self.transport) {
            eprintln!("cooperation_domain_turn_failed: {error:#}");
        }
        // Domain discovery may have changed exact interests. Settle them and
        // dispatch all already buffered replies before acknowledging startup.
        match self.transport.reconcile(&self.registry) {
            Ok(events) => self.events(events)?,
            Err(error) => eprintln!("cooperation_source_reconcile_failed: {error:#}"),
        }
        let events = self.transport.pump();
        self.events(events)?;
        self.schedule_jobs()?;
        if !self.transport.has_buffered_messages() && !self.domains.has_buffered_messages() {
            self.acknowledge_ready()?;
        }
        Ok(())
    }
}

fn checked_bus(
    registered: &HostBusIdentity,
    connected: &UnixStream,
    uid: u32,
) -> Result<PeerIdentity> {
    let socket = SocketIdentity {
        path: registered.socket_path.clone(),
        device: registered.socket_device,
        inode: registered.socket_inode,
    };
    ensure!(socket.is_current(), "registered cooperation socket changed");
    ensure!(
        connected.peer_addr()?.as_pathname() == Some(socket.path.as_path()),
        "registered cooperation descriptor names another endpoint"
    );
    let mut credentials: libc::ucred = unsafe { std::mem::zeroed() };
    let mut length = std::mem::size_of_val(&credentials) as libc::socklen_t;
    let result = unsafe {
        libc::getsockopt(
            connected.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&raw mut credentials).cast(),
            &raw mut length,
        )
    };
    ensure!(
        result == 0 && length as usize == std::mem::size_of_val(&credentials),
        "registered cooperation descriptor has no kernel peer"
    );
    ensure!(
        credentials.uid == uid
            && credentials.pid > 0
            && credentials.pid as u32 == registered.peer_pid,
        "registered cooperation daemon changed"
    );
    let process = seeddesk_core::unix_socket::peer_pidfd(connected)?;
    let expected = seeddesk_core::process_facts::ProcessReference {
        pid: registered.peer_pid,
        start_ticks: registered.peer_start_ticks,
    };
    ensure!(
        seeddesk_core::process_facts::reference(
            &std::path::PathBuf::from(format!("/proc/{}", expected.pid)),
            expected.pid
        )? == Some(expected),
        "registered cooperation daemon incarnation changed"
    );
    ensure!(
        !readable(process.as_raw_fd())?,
        "registered cooperation daemon ended"
    );
    Ok(PeerIdentity {
        socket,
        guid: registered.guid.clone(),
    })
}

fn poll_entry(fd: i32) -> libc::pollfd {
    libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    }
}

fn readable(fd: i32) -> Result<bool> {
    let mut entry = poll_entry(fd);
    loop {
        let result = unsafe { libc::poll(&raw mut entry, 1, 0) };
        if result >= 0 {
            return Ok(result != 0);
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error.into());
        }
    }
}

#[cfg(test)]
#[path = "application_cooperation_host_tests.rs"]
mod tests;
