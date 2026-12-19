//! The sole endpoint authority extends the already registered launch/daemon.
//! A path, GUID, application label or numeric PID cannot create this proof.
use super::*;
use seeddesk_core::{
    dbus::{Connection, Message, MessageKind, Value},
    desktop_protocol::{ApplicationLaunchFailureKind, TransferBusBinding},
    desktop_service::launch_bus::{
        LaunchBusAnswer, LaunchBusRefusal, LaunchBusRefusalKind, Registration, REGISTERED_ANSWER,
    },
    process_facts::{ExecutableIdentity, ProcessReference},
    socket_end::EndOnDrop,
};
use std::{
    ffi::{CString, OsStr},
    os::{
        fd::BorrowedFd,
        unix::{ffi::OsStrExt, fs::FileTypeExt},
    },
    path::Component,
    sync::Arc,
};

/// Nontransferable native evidence. Serialized binding data cannot recreate it.
#[derive(Clone)]
pub(crate) struct RegisteredBusIdentity(Arc<RegisteredBus>, Option<Arc<ApprovedRelay>>);

struct RegisteredBus {
    owner: DesktopApplicationInstance,
    binding: TransferBusBinding,
    launcher: ProcessFacts,
    daemon: ProcessFacts,
    launcher_process: OwnedFd,
    daemon_process: OwnedFd,
    control: EndOnDrop<OwnedFd>,
    root: File,
    socket: File,
    // These retain original process directories, root/namespaces and images;
    // no later registry entry supplies the identity of an existing proof.
    _pins: Vec<File>,
}

impl RegisteredBusIdentity {
    pub(crate) fn owner(&self) -> DesktopApplicationInstance {
        self.0.owner
    }
    pub(crate) fn binding(&self) -> &TransferBusBinding {
        &self.0.binding
    }
    pub(crate) fn handles(&self) -> Vec<BorrowedFd<'_>> {
        let mut handles = vec![
            self.0.control.as_fd(),
            self.0.launcher_process.as_fd(),
            self.0.daemon_process.as_fd(),
        ];
        if let Some(peer) = &self.1 {
            handles.push(peer.process.as_fd());
        }
        handles
    }
    pub(super) fn withdrawn(&self) -> bool {
        desktop_service::connection_closed(&self.0.control)
    }
    pub(crate) fn revalidate(&self) -> bool {
        let retained = &self.0;
        if desktop_service::connection_closed(&retained.control)
            || retained.binding.validate().is_err()
        {
            return false;
        }
        let Some(mut facts) = retained.facts() else {
            return false;
        };
        if let Some(peer) = &self.1 {
            let Ok(handle) = peer.process.try_clone() else {
                return false;
            };
            facts.handles.push(handle);
            if !facts
                .observe(peer.facts.key)
                .is_some_and(|current| peer.facts.same_relay_identity(current))
            {
                return false;
            }
        }
        retained_caller_matches(
            &mut facts,
            retained.launcher,
            retained.daemon,
            retained.daemon,
        ) && retained.socket.metadata().ok().is_some_and(|metadata| {
            metadata.file_type().is_socket()
                && metadata.dev() == retained.binding.socket_device
                && metadata.ino() == retained.binding.socket_inode
        }) && retained
            .root
            .metadata()
            .ok()
            .is_some_and(|metadata| FileIdentity::of(&metadata) == retained.daemon.domain.root)
            && open_socket(&retained.root, &retained.binding.socket)
                .ok()
                .is_some_and(|(socket, _)| {
                    socket.metadata().ok().is_some_and(|metadata| {
                        metadata.dev() == retained.binding.socket_device
                            && metadata.ino() == retained.binding.socket_inode
                    })
                })
            && retained_caller_matches(
                &mut facts,
                retained.launcher,
                retained.daemon,
                retained.daemon,
            )
            && self.1.as_ref().is_none_or(|peer| {
                facts
                    .observe(peer.facts.key)
                    .is_some_and(|current| peer.facts.same_relay_identity(current))
            })
            && facts.all_alive()
            && !desktop_service::connection_closed(&retained.control)
    }

    fn connected(&self, stream: &UnixStream) -> bool {
        let retained = &self.0;
        let Some(mut facts) = retained.facts() else {
            return false;
        };
        let Ok(handle) = seeddesk_core::unix_socket::peer_pidfd(stream) else {
            return false;
        };
        let Some((pid, uid, kind)) = socket_peer(stream) else {
            return false;
        };
        kind == libc::SOCK_STREAM
            && pid == retained.daemon.key.pid
            && uid == retained.daemon.uid
            && stream.peer_addr().ok().is_some_and(|address| {
                address
                    .as_pathname()
                    .is_some_and(|path| path.as_os_str().as_bytes() == retained.binding.socket)
            })
            && process_handle_alive(&handle)
            && facts.observe(retained.daemon.key) == Some(retained.daemon)
            && facts.all_alive()
            && process_handle_alive(&handle)
    }
}

impl RegisteredBus {
    fn facts(&self) -> Option<ProcFacts> {
        Some(ProcFacts {
            handles: vec![
                self.launcher_process.try_clone().ok()?,
                self.daemon_process.try_clone().ok()?,
            ],
            protected_domains: Vec::new(),
        })
    }
}

fn socket_peer(stream: &UnixStream) -> Option<(u32, u32, i32)> {
    let mut credentials = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut length = std::mem::size_of_val(&credentials) as libc::socklen_t;
    // SAFETY: each output buffer has exactly the size supplied to getsockopt.
    if unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&raw mut credentials).cast(),
            &mut length,
        )
    } != 0
        || length as usize != std::mem::size_of_val(&credentials)
        || credentials.pid <= 0
    {
        return None;
    }
    let mut kind: i32 = 0;
    length = std::mem::size_of_val(&kind) as libc::socklen_t;
    // SAFETY: kind is writable for the complete SO_TYPE result.
    if unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_TYPE,
            (&raw mut kind).cast(),
            &mut length,
        )
    } != 0
        || length as usize != std::mem::size_of_val(&kind)
    {
        return None;
    }
    Some((credentials.pid as u32, credentials.uid, kind))
}

/// Walk the retained original daemon root without following any symlink.
/// Unsupported names fail closed; every traversed directory stays pinned.
fn open_socket(root: &File, path: &[u8]) -> io::Result<(File, Vec<File>)> {
    let path = Path::new(OsStr::from_bytes(path));
    if !path.is_absolute() {
        return Err(io::Error::other("bus name is not absolute"));
    }
    let mut parts = path.components().skip(1).peekable();
    let mut directory = root.try_clone()?;
    let mut pins = Vec::new();
    while let Some(part) = parts.next() {
        let Component::Normal(name) = part else {
            return Err(io::Error::other("unsupported bus name"));
        };
        let name = CString::new(name.as_bytes()).map_err(io::Error::other)?;
        let flags = libc::O_PATH
            | libc::O_CLOEXEC
            | libc::O_NOFOLLOW
            | if parts.peek().is_some() {
                libc::O_DIRECTORY
            } else {
                0
            };
        // SAFETY: the owned directory and terminated component remain live.
        let raw = unsafe { libc::openat(directory.as_raw_fd(), name.as_ptr(), flags) };
        if raw < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: successful openat transferred one newly owned descriptor.
        let opened = unsafe { File::from_raw_fd(raw) };
        if parts.peek().is_none() {
            if !opened.metadata()?.file_type().is_socket() {
                return Err(io::Error::other("bus name is not a socket"));
            }
            pins.push(directory);
            return Ok((opened, pins));
        }
        pins.push(directory);
        directory = opened;
    }
    Err(io::Error::other("bus name has no final component"))
}

fn pin_domain(process: ProcessFacts) -> Result<Vec<File>> {
    let mut pins = vec![File::open(format!("/proc/{}", process.key.pid))?];
    for (suffix, expected) in [
        ("root", process.domain.root),
        ("ns/mnt", process.domain.mount),
        ("ns/user", process.domain.user),
        ("ns/pid", process.domain.pid),
    ] {
        let pin = File::open(format!("/proc/{}/{suffix}", process.key.pid))?;
        ensure!(
            FileIdentity::of(&pin.metadata()?) == expected,
            "bus process domain changed while pinning"
        );
        pins.push(pin);
    }
    Ok(pins)
}

// Metadata loss refuses use but cannot replace an endpoint epoch. Only an
// ended original control lease makes replacement safe for every held clone.
fn registration_slot_available(current: Option<&RegisteredBusIdentity>) -> bool {
    current.is_none_or(RegisteredBusIdentity::withdrawn)
}

#[derive(Clone, Copy, Debug)]
struct BusRegistrationRefusalCause {
    kind: LaunchBusRefusalKind,
    reason: &'static str,
}

impl std::fmt::Display for BusRegistrationRefusalCause {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.reason)
    }
}

impl std::error::Error for BusRegistrationRefusalCause {}

fn is_launch_worker_busy(error: &anyhow::Error) -> bool {
    let busy_cause = format!(
        "application launch cause: {:?}",
        ApplicationLaunchFailureKind::Busy
    );
    error.chain().any(|cause| {
        let message = cause.to_string();
        message == busy_cause || message.starts_with("program startup is busy")
    })
}

fn is_descriptor_exhaustion(error: &anyhow::Error) -> bool {
    seeddesk_core::descriptor_limit::exhausted_now()
        || error
            .chain()
            .filter_map(|cause| cause.downcast_ref::<io::Error>())
            .any(seeddesk_core::descriptor_limit::is_exhaustion)
}

fn classify_bus_registration_refusal(error: &anyhow::Error) -> LaunchBusAnswer {
    if is_launch_worker_busy(error) {
        return LaunchBusAnswer::Busy(LaunchBusRefusal {
            kind: LaunchBusRefusalKind::Busy,
            reason: LaunchBusRefusalKind::Busy.default_reason().to_owned(),
        });
    }
    if is_descriptor_exhaustion(error) {
        return LaunchBusAnswer::Refused(LaunchBusRefusal {
            kind: LaunchBusRefusalKind::DescriptorsExhausted,
            reason: LaunchBusRefusalKind::DescriptorsExhausted
                .default_reason()
                .to_owned(),
        });
    }
    if let Some(cause) = error
        .chain()
        .find_map(|cause| cause.downcast_ref::<BusRegistrationRefusalCause>())
    {
        return LaunchBusAnswer::Refused(LaunchBusRefusal {
            kind: cause.kind,
            reason: cause.reason.to_owned(),
        });
    }
    for cause in error.chain() {
        let message = cause.to_string();
        if message == "the launch is no longer tracked"
            || message == "the retained original daemon is gone"
        {
            return LaunchBusAnswer::Refused(LaunchBusRefusal {
                kind: LaunchBusRefusalKind::LaunchEnded,
                reason: LaunchBusRefusalKind::LaunchEnded
                    .default_reason()
                    .to_owned(),
            });
        }
        if message.contains("launches already hold a private bus") {
            return LaunchBusAnswer::Refused(LaunchBusRefusal {
                kind: LaunchBusRefusalKind::VerificationFailed,
                reason: "too many launches already hold a private bus".to_owned(),
            });
        }
        if message.starts_with("start the program-launch worker")
            || message.starts_with("insert program-start completion")
        {
            return LaunchBusAnswer::Refused(LaunchBusRefusal {
                kind: LaunchBusRefusalKind::VerificationFailed,
                reason: "SeedDesk could not start private bus verification".to_owned(),
            });
        }
    }
    LaunchBusAnswer::Refused(LaunchBusRefusal {
        kind: LaunchBusRefusalKind::VerificationFailed,
        reason: LaunchBusRefusalKind::VerificationFailed
            .default_reason()
            .to_owned(),
    })
}

fn send_bus_registration_refusal(connection: &OwnedFd, answer: &LaunchBusAnswer) {
    if let Ok(encoded) = answer.encode() {
        let _ = desktop_service::answer_call(connection, &encoded);
    } else {
        let _ = desktop_service::answer_call(connection, b"unverified");
    }
}

impl Runtime {
    pub(crate) fn registered_application_bus(
        &mut self,
        owner: DesktopApplicationInstance,
    ) -> Option<RegisteredBusIdentity> {
        #[cfg(test)]
        if let Some(proof) = self.service_principal_relays.test_endpoints.get(&owner) {
            return proof.revalidate().then(|| proof.clone());
        }
        self.service_principal_relays.prune();
        let mut matches = self
            .service_principal_relays
            .domains
            .values()
            .filter(|domain| domain.owner == owner)
            .filter_map(|domain| domain.endpoint.as_ref());
        let proof = matches.next()?.clone();
        if matches.next().is_some() || !proof.revalidate() {
            return None;
        }
        Some(proof)
    }

    pub(crate) fn verify_registered_bus(
        &mut self,
        owner: DesktopApplicationInstance,
        connected: &UnixStream,
    ) -> Option<RegisteredBusIdentity> {
        let proof = self.registered_application_bus(owner)?;
        (proof.connected(connected) && proof.revalidate()).then_some(proof)
    }

    pub(crate) fn registered_cooperation_bus(
        &mut self,
        peer_pid: u32,
        owner: DesktopApplicationInstance,
        connected: &UnixStream,
    ) -> Option<RegisteredBusIdentity> {
        let identity = self.application_identity_for_process(peer_pid)?;
        if identity.instance != owner {
            return None;
        }
        let mut proof = self.verify_registered_bus(owner, connected)?;
        if peer_pid != proof.0.launcher.key.pid {
            let mut facts = proof.0.facts()?;
            let peer = facts.observe(ProcessKey {
                pid: peer_pid,
                start_ticks: process_start_ticks(peer_pid).ok()?,
            })?;
            self.service_principal_relays.verified(owner, peer)?;
            self.service_principal_relays
                .service_domain(owner, proof.0.launcher, peer)?;
            if peer.domain != proof.0.launcher.domain || peer.uid != proof.0.launcher.uid {
                return None;
            }
            let retained = self.service_principal_relays.approved.get(&peer.key)?;
            proof.1 = Some(Arc::new(ApprovedRelay {
                owner: retained.owner,
                facts: retained.facts,
                executable: retained.executable.try_clone().ok()?,
                process: retained.process.try_clone().ok()?,
            }));
        }
        proof.revalidate().then_some(proof)
    }

    #[cfg(test)]
    pub(in crate::compositor) fn clear_registered_bus_endpoint_for_test(
        &mut self,
        owner: DesktopApplicationInstance,
    ) -> bool {
        let mut cleared = false;
        for domain in self.service_principal_relays.domains.values_mut() {
            if domain.owner == owner && domain.endpoint.take().is_some() {
                cleared = true;
            }
        }
        cleared
    }

    pub(in crate::compositor) fn register_application_bus(
        &mut self,
        mut call: IncomingServiceCall,
        identity: &ApplicationConnectionIdentity,
        origin: &DesktopServiceOrigin,
    ) {
        let prepared = self.prepare_application_bus(&mut call, identity, origin);
        let (proof, connected, registration) = match prepared {
            Ok(prepared) => prepared,
            Err(error) => {
                Self::log_registration_refused(&identity.application_id, "bus", &error);
                let refusal = classify_bus_registration_refusal(&error);
                send_bus_registration_refusal(&call.connection, &refusal);
                desktop_service::shutdown_call(&call.connection);
                return;
            }
        };
        let application_id = identity.application_id.clone();
        // Hold a second Arc across launch_worker: if worker startup fails, dropping the closure's
        // proof would otherwise trigger EndOnDrop on proof.0.control before the explicit refusal
        // reply is sent.
        let control_guard = proof.clone();
        // The existing bounded worker/completion facility keeps daemon I/O off
        // input dispatch and owns results until completion. Verification also
        // ends on control EOF or process loss; it creates no standing worker.
        let started = self.launch_worker(
            None,
            move || {
                let verified = verify_endpoint(&proof, connected, &registration);
                (proof, verified)
            },
            move |runtime, (proof, verified)| {
                let ready = verified.and_then(|()| {
                    ensure!(
                        proof.revalidate(),
                        BusRegistrationRefusalCause {
                            kind: LaunchBusRefusalKind::VerificationFailed,
                            reason: "the private bus changed during verification",
                        }
                    );
                    let domain = runtime
                        .service_principal_relays
                        .domains
                        .get_mut(&proof.0.launcher.key)
                        .context(BusRegistrationRefusalCause {
                            kind: LaunchBusRefusalKind::LaunchEnded,
                            reason: "the launch ended during verification",
                        })?;
                    ensure!(
                        domain.owner == proof.owner()
                            && domain.launcher == proof.0.launcher
                            && domain.daemon == proof.0.daemon
                            && registration_slot_available(domain.endpoint.as_ref()),
                        BusRegistrationRefusalCause {
                            kind: LaunchBusRefusalKind::AlreadyRegistered,
                            reason: "this launch already registered a private bus",
                        }
                    );
                    Ok(())
                });
                match ready {
                    Ok(()) => {
                        let answered =
                            desktop_service::answer_call(&proof.0.control, REGISTERED_ANSWER)
                                .context("answer the registrar");
                        match answered {
                            Ok(()) => {
                                if let Some(domain) = runtime
                                    .service_principal_relays
                                    .domains
                                    .get_mut(&proof.0.launcher.key)
                                {
                                    domain.endpoint = Some(proof);
                                }
                            }
                            Err(error) => {
                                Self::log_registration_refused(&application_id, "bus", &error);
                            }
                        }
                    }
                    Err(error) => {
                        Self::log_registration_refused(&application_id, "bus", &error);
                        let refusal = classify_bus_registration_refusal(&error);
                        send_bus_registration_refusal(&proof.0.control, &refusal);
                    }
                }
            },
        );
        if let Err(error) = started {
            Self::log_registration_refused(&identity.application_id, "bus", &error);
            let refusal = classify_bus_registration_refusal(&error);
            send_bus_registration_refusal(&control_guard.0.control, &refusal);
        }
        drop(control_guard);
    }

    fn prepare_application_bus(
        &mut self,
        call: &mut IncomingServiceCall,
        identity: &ApplicationConnectionIdentity,
        origin: &DesktopServiceOrigin,
    ) -> Result<(RegisteredBusIdentity, EndOnDrop<UnixStream>, Registration)> {
        let connected = EndOnDrop::new(UnixStream::from(call.descriptor.take().context(
            BusRegistrationRefusalCause {
                kind: LaunchBusRefusalKind::InvalidRegistration,
                reason: "the private bus registration omitted its bus connection",
            },
        )?));
        ensure!(
            call.register_launch_bus
                && !call.active_desktop
                && call.delegated_pid.is_none()
                && call.delegated_process.is_none(),
            BusRegistrationRefusalCause {
                kind: LaunchBusRefusalKind::InvalidRegistration,
                reason: "the private bus registration request had invalid flags",
            }
        );
        // Its parser's error can quote what the caller sent; the journal says only this.
        let registration = Registration::decode(&call.body).map_err(|_| {
            anyhow!("the bus registration is malformed").context(BusRegistrationRefusalCause {
                kind: LaunchBusRefusalKind::InvalidRegistration,
                reason: "the private bus registration request was malformed",
            })
        })?;
        ensure!(
            call.peer_pid == identity.launch_pid && call.peer_pid == origin.peer.pid,
            BusRegistrationRefusalCause {
                kind: LaunchBusRefusalKind::InvalidRegistration,
                reason: "the private bus registrar is not the launch's holder",
            }
        );
        // Empty registrations and endpoint registrations share exactly the
        // same original accepted launcher/daemon verifier and retained store.
        if !self
            .service_principal_relays
            .domains
            .values()
            .any(|domain| domain.owner == identity.instance)
        {
            self.register_desktop_service_relay(call, identity, origin)
                .context("register the launch's original domain")?;
        }
        let key = ProcessKey {
            pid: identity.launch_pid,
            start_ticks: origin.peer.start_ticks,
        };
        let domain = self
            .service_principal_relays
            .domains
            .get(&key)
            .context("missing original bus domain")?;
        ensure!(
            domain.owner == identity.instance
                && registration_slot_available(domain.endpoint.as_ref()),
            BusRegistrationRefusalCause {
                kind: LaunchBusRefusalKind::AlreadyRegistered,
                reason: "this launch already registered a private bus",
            }
        );
        let control_peer = UnixStream::from(
            call.connection
                .try_clone()
                .context("copy the registrar's connection")?,
        );
        let peer_handle = seeddesk_core::unix_socket::peer_pidfd(&control_peer)
            .context("open a handle on the registrar")?;
        ensure!(
            process_handle_alive(&peer_handle),
            BusRegistrationRefusalCause {
                kind: LaunchBusRefusalKind::LaunchEnded,
                reason: "the launch ended before its private bus was registered",
            }
        );
        let root = File::open(format!("/proc/{}/root", domain.daemon.key.pid))
            .context("open the daemon's root")?;
        let (socket, mut pins) =
            open_socket(&root, &registration.socket).context("open the bus socket")?;
        let metadata = socket.metadata().context("read the bus socket")?;
        pins.push(File::from(
            domain
                ._launcher_image
                .try_clone()
                .context("copy the launcher's image")?,
        ));
        pins.push(File::from(
            domain
                ._daemon_image
                .try_clone()
                .context("copy the daemon's image")?,
        ));
        pins.extend(pin_domain(domain.launcher).context("pin the launcher's domain")?);
        pins.extend(pin_domain(domain.daemon).context("pin the daemon's domain")?);
        let executable = fs::read_link(format!("/proc/{}/exe", domain.daemon.key.pid))
            .context("read the daemon's executable")?;
        let binding = TransferBusBinding {
            socket: registration.socket.clone(),
            socket_device: metadata.dev(),
            socket_inode: metadata.ino(),
            daemon: ProcessReference {
                pid: domain.daemon.key.pid,
                start_ticks: domain.daemon.key.start_ticks,
            },
            executable: ExecutableIdentity {
                device: domain.daemon.executable.device,
                inode: domain.daemon.executable.inode,
                path: executable
                    .to_str()
                    .context(BusRegistrationRefusalCause {
                        kind: LaunchBusRefusalKind::InvalidRegistration,
                        reason: "the private bus binding was invalid",
                    })?
                    .to_owned(),
            },
            uid: domain.daemon.uid,
            guid: registration.guid.clone(),
        };
        binding
            .validate()
            .context("validate the bus binding")
            .context(BusRegistrationRefusalCause {
                kind: LaunchBusRefusalKind::InvalidRegistration,
                reason: "the private bus binding was invalid",
            })?;
        let proof = RegisteredBusIdentity(
            Arc::new(RegisteredBus {
                owner: domain.owner,
                binding,
                launcher: domain.launcher,
                daemon: domain.daemon,
                launcher_process: domain
                    .launcher_process
                    .try_clone()
                    .context("copy the handle on the launcher")?,
                daemon_process: domain
                    .daemon_process
                    .try_clone()
                    .context("copy the handle on the daemon")?,
                control: EndOnDrop::new(
                    call.connection
                        .try_clone()
                        .context("copy the registrar's lease")?,
                ),
                root,
                socket,
                _pins: pins,
            }),
            None,
        );
        if !(proof.connected(&connected)
            && proof.revalidate()
            && process_handle_alive(&peer_handle))
        {
            // Disarm EndOnDrop before returning so `register_application_bus` can
            // send the refusal answer on `call.connection` before shutting it down.
            if let Ok(inner) = Arc::try_unwrap(proof.0) {
                let _ = inner.control.into_inner();
            }
            return Err(anyhow!("bus registration identity changed").context(
                BusRegistrationRefusalCause {
                    kind: LaunchBusRefusalKind::VerificationFailed,
                    reason: "the private bus or launcher identity changed during preparation",
                },
            ));
        }
        Ok((proof, connected, registration))
    }
}

fn verify_endpoint(
    proof: &RegisteredBusIdentity,
    connected: EndOnDrop<UnixStream>,
    registration: &Registration,
) -> Result<()> {
    // Connect through the pinned socket inode, rather than racing a second
    // lookup of the published name. Kernel credentials must name that same
    // retained daemon before trusting the filesystem binding.
    // descriptor-path: in-process the broker connects through its own pinned socket inode
    let pinned_path = PathBuf::from(format!("/proc/self/fd/{}", proof.0.socket.as_raw_fd()));
    let pinned = EndOnDrop::new(
        seeddesk_core::unix_socket::connect_with_timeout(&pinned_path, Duration::from_secs(2))
            .context("connect through the pinned bus socket")
            .context(BusRegistrationRefusalCause {
                kind: LaunchBusRefusalKind::VerificationFailed,
                reason: "SeedDesk could not connect to the private bus socket",
            })?,
    );
    ensure!(
        proof.connected(&pinned) && proof.connected(&connected) && proof.revalidate(),
        BusRegistrationRefusalCause {
            kind: LaunchBusRefusalKind::VerificationFailed,
            reason: "the private bus socket does not belong to this launch's bus daemon",
        }
    );
    drop(pinned);
    let watch = connected
        .try_clone()
        .context("copy the verification connection")?;
    let mut bus = EndOnDrop::new(
        Connection::from_authenticated_stream(connected.into_inner())
            .context("adopt the verification connection")?,
    );
    let serial = bus
        .send(Message::call(
            "org.freedesktop.DBus",
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "GetId",
        ))
        .context("ask the bus its identity")?;
    let bound = seeddesk_core::clock::Watchdog::named("desktop_service.bus_registration")
        .within(Duration::from_secs(3));
    let reply = loop {
        if !proof.revalidate() {
            return Err(anyhow!("the bus ended during verification").context(
                BusRegistrationRefusalCause {
                    kind: LaunchBusRefusalKind::LaunchEnded,
                    reason: "the launch or its private bus ended during verification",
                },
            ));
        }
        ensure!(
            !bus.is_closed(),
            BusRegistrationRefusalCause {
                kind: LaunchBusRefusalKind::VerificationFailed,
                reason: "the private bus closed the verification connection",
            }
        );
        bus.flush().context("send the identity request")?;
        if let Some(reply) = bus
            .receive()
            .context("read the identity reply")?
            .into_iter()
            .find(|message| message.reply_serial == Some(serial))
        {
            break reply;
        }
        ensure!(
            !bus.is_closed(),
            BusRegistrationRefusalCause {
                kind: LaunchBusRefusalKind::VerificationFailed,
                reason: "the private bus closed the verification connection",
            }
        );
        let mut descriptors = proof
            .handles()
            .into_iter()
            .map(|handle| (handle, seeddesk_wait::Interest::Readable))
            .collect::<Vec<_>>();
        let bus_index = descriptors.len();
        descriptors.push((watch.as_fd(), seeddesk_wait::Interest::Readable));
        if bus.wants_write() {
            descriptors.push((watch.as_fd(), seeddesk_wait::Interest::Writable));
        }
        if !seeddesk_wait::first_ready(&descriptors, &bound)
            .context("wait for the identity reply")?
            .is_some_and(|index| index >= bus_index)
        {
            let cause = if !proof.revalidate() {
                BusRegistrationRefusalCause {
                    kind: LaunchBusRefusalKind::LaunchEnded,
                    reason: "the launch or its private bus ended during verification",
                }
            } else {
                BusRegistrationRefusalCause {
                    kind: LaunchBusRefusalKind::VerificationFailed,
                    reason: "the private bus did not confirm its identity in time",
                }
            };
            return Err(
                anyhow!("no identity reply arrived before the registrar or its bus ended")
                    .context(cause),
            );
        }
    };
    ensure!(
        guid_matches(&reply, &registration.guid),
        BusRegistrationRefusalCause {
            kind: LaunchBusRefusalKind::VerificationFailed,
            reason: "the private bus identity did not match the registration",
        }
    );
    ensure!(
        proof.revalidate(),
        BusRegistrationRefusalCause {
            kind: LaunchBusRefusalKind::VerificationFailed,
            reason: "the private bus changed during verification",
        }
    );
    Ok(())
}

fn guid_matches(reply: &Message, guid: &str) -> bool {
    reply.kind == MessageKind::MethodReturn
        && reply.sender.as_deref() == Some("org.freedesktop.DBus")
        && reply.unix_fd_count() == 0
        && reply.body.len() == 1
        && reply.body.first().and_then(Value::as_str) == Some(guid)
}

#[cfg(test)]
#[path = "registered_bus_tests.rs"]
pub(super) mod tests;
