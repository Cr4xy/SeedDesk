//! Persistent application facts, independent from launch-family attribution.
//!
//! No application-provided string is an input here. A registered caller must
//! run its launch's retained exact executable in the same execution domain.
//! A delegated caller additionally needs an authenticated trusted relay and
//! an exact process identity captured by that relay's authenticated transport.
//! Unsupported sandboxes have no persistent identity: a self-authored metadata
//! file, even read-only in a nested namespace, proves no protected provenance.

use super::*;
#[path = "service_principals/registered_bus.rs"]
mod registered_bus;
#[cfg(test)]
pub(crate) use registered_bus::tests::LiveFixture;
pub(crate) use registered_bus::RegisteredBusIdentity;
use rustix::fs::{AtFlags, FileType, Mode, OFlags, Statx, StatxFlags, CWD};
use seeddesk_core::{launch_image::AuthenticatedImage, service_principal::DesktopServicePrincipal};
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::net::UnixStream;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct FileIdentity {
    device: u64,
    inode: u64,
}

impl FileIdentity {
    fn of(metadata: &fs::Metadata) -> Self {
        Self {
            device: metadata.dev(),
            inode: metadata.ino(),
        }
    }

    fn valid(self) -> bool {
        self.device != 0 && self.inode != 0
    }
}

/// The exact fields needed to identify a file on the broker's loop: file type
/// and inode number (device is always filled from memory). Asking for size or
/// times is avoided here because SMB mounts can wait for a running write.
const IDENTITY_STATX_MASK: StatxFlags = StatxFlags::TYPE.union(StatxFlags::INO);

pub(super) fn kernel_statx(
    descriptor: BorrowedFd<'_>,
    path: &Path,
    flags: AtFlags,
    mask: StatxFlags,
) -> io::Result<Statx> {
    rustix::fs::statx(descriptor, path, flags, mask).map_err(io::Error::from)
}

/// Reads only cached kernel metadata (AT_STATX_DONT_SYNC) so the broker loop never blocks on
/// network/FUSE mounts; never falls back to plain stat and fails unless every requested stx_mask
/// bit is returned.
fn cached_statx_with(
    descriptor: BorrowedFd<'_>,
    path: &Path,
    flags: AtFlags,
    mask: StatxFlags,
    ask: &impl Fn(BorrowedFd<'_>, &Path, AtFlags, StatxFlags) -> io::Result<Statx>,
) -> io::Result<Statx> {
    let answer = ask(descriptor, path, flags, mask)?;
    if answer.stx_mask & mask.bits() != mask.bits() {
        return Err(io::Error::other("kernel metadata lacked requested fields"));
    }
    Ok(answer)
}

fn cached_statx_path_with(
    path: &Path,
    mask: StatxFlags,
    ask: &impl Fn(BorrowedFd<'_>, &Path, AtFlags, StatxFlags) -> io::Result<Statx>,
) -> io::Result<Statx> {
    cached_statx_with(
        CWD,
        path,
        AtFlags::STATX_DONT_SYNC | AtFlags::NO_AUTOMOUNT,
        mask,
        ask,
    )
}

pub(super) fn cached_statx_fd_with(
    fd: &impl AsFd,
    mask: StatxFlags,
    ask: &impl Fn(BorrowedFd<'_>, &Path, AtFlags, StatxFlags) -> io::Result<Statx>,
) -> io::Result<Statx> {
    cached_statx_with(
        fd.as_fd(),
        Path::new(""),
        AtFlags::EMPTY_PATH | AtFlags::STATX_DONT_SYNC,
        mask,
        ask,
    )
}

pub(super) fn cached_statx_fd(fd: &impl AsFd, mask: StatxFlags) -> io::Result<Statx> {
    cached_statx_fd_with(fd, mask, &kernel_statx)
}

fn identity_from_statx(stat: &Statx) -> io::Result<(FileIdentity, bool)> {
    let identity = FileIdentity {
        device: rustix::fs::makedev(stat.stx_dev_major, stat.stx_dev_minor),
        inode: stat.stx_ino,
    };
    if !identity.valid() {
        return Err(io::Error::other(
            "kernel metadata gave a zero file identity",
        ));
    }
    let regular = FileType::from_raw_mode(u32::from(stat.stx_mode)) == FileType::RegularFile;
    Ok((identity, regular))
}

fn cached_identity_path_with(
    path: &Path,
    ask: &impl Fn(BorrowedFd<'_>, &Path, AtFlags, StatxFlags) -> io::Result<Statx>,
) -> io::Result<(FileIdentity, bool)> {
    let stat = cached_statx_path_with(path, IDENTITY_STATX_MASK, ask)?;
    identity_from_statx(&stat)
}

fn cached_identity_fd_with(
    fd: &impl AsFd,
    ask: &impl Fn(BorrowedFd<'_>, &Path, AtFlags, StatxFlags) -> io::Result<Statx>,
) -> io::Result<(FileIdentity, bool)> {
    let stat = cached_statx_fd_with(fd, IDENTITY_STATX_MASK, ask)?;
    identity_from_statx(&stat)
}

fn cached_identity_fd(fd: &impl AsFd) -> io::Result<(FileIdentity, bool)> {
    cached_identity_fd_with(fd, &kernel_statx)
}

/// Pins a caller's program file with `O_PATH | O_CLOEXEC` so neither opening
/// nor closing it asks a network or FUSE server, while still preventing inode
/// reuse after deletion.
fn open_path_descriptor(path: &Path) -> io::Result<OwnedFd> {
    rustix::fs::open(path, OFlags::PATH | OFlags::CLOEXEC, Mode::empty()).map_err(io::Error::from)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct ProcessKey {
    pid: u32,
    start_ticks: u64,
}

/// Unified cgroup path digest from /proc/<pid>/cgroup (all-zero if unreadable). Uses path rather
/// than directory inode because inode lookup takes the kernel's global cgroup-tree lock, stalling
/// the pointer thread during frequent group churn.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct GroupIdentity([u8; 32]);

impl GroupIdentity {
    fn named(path: &str) -> Self {
        use sha2::Digest;
        Self(sha2::Sha256::digest(path.as_bytes()).into())
    }

    fn of_directory(directory: &Path) -> Option<Self> {
        let below_mount = directory.strip_prefix(CONTROL_GROUP_ROOT).ok()?;
        Some(Self::named(&format!("/{}", below_mount.display())))
    }

    /// Returns the sibling frontend leaf for a launch's workers group, where the Mutator window
    /// moves (via seeddesk_core::resource_control::join_frontend_memory_group) to keep its memory
    /// protected.
    fn frontend_beside(directory: &Path) -> Option<Self> {
        if directory.file_name()? != crate::resource_control::LAUNCH_WORKERS {
            return None;
        }
        Self::of_directory(&directory.with_file_name(crate::resource_control::LAUNCH_FRONTEND))
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct ExecutionDomain {
    root: FileIdentity,
    mount: FileIdentity,
    /// The unified control group. Every launch shares the session view's
    /// mount namespace, so the launch's own group is what tells two launches
    /// apart; a program that left its group is proven by lineage alone.
    group: GroupIdentity,
    user: FileIdentity,
    pid: FileIdentity,
}

impl ExecutionDomain {
    fn registered(workspace: &LaunchWorkspace) -> Option<Self> {
        let mount = workspace.mount_namespace();
        // Uses the launch's cgroup or, for headless-started processes, the broker's own cgroup;
        // without a mounted cgroup tree (e.g. test sandboxes), both sides read as unknown to match
        // ProcFacts.
        let group = match workspace.control_group_directory() {
            Some(group) => GroupIdentity::of_directory(group)?,
            None => group_identity(std::process::id()),
        };
        Some(Self {
            root: FileIdentity::of(&fs::metadata("/").ok()?),
            mount: FileIdentity::of(
                // descriptor-path: in-process metadata of the broker's own held mount namespace
                &fs::metadata(format!("/proc/self/fd/{}", mount.as_raw_fd())).ok()?,
            ),
            group,
            user: FileIdentity::of(&fs::metadata("/proc/self/ns/user").ok()?),
            pid: FileIdentity::of(&fs::metadata("/proc/self/ns/pid").ok()?),
        })
    }
}

/// The unified control group a process stands in, unknown where it cannot be
/// read. Reading `/proc/<pid>/cgroup` takes no lock of the cgroup tree.
fn group_identity(pid: u32) -> GroupIdentity {
    fs::read_to_string(format!("/proc/{pid}/cgroup"))
        .ok()
        .and_then(|document| {
            document
                .lines()
                .find_map(|line| line.strip_prefix("0::"))
                .map(|group| GroupIdentity::named(group.trim()))
        })
        .unwrap_or_default()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ProcessFacts {
    key: ProcessKey,
    uid: u32,
    parent: u32,
    group: u32,
    session: u32,
    executable: FileIdentity,
    domain: ExecutionDomain,
}

impl ProcessFacts {
    fn same_relay_identity(self, other: Self) -> bool {
        // D-Bus's activation babysitter can exit after RequestName, reparenting
        // the approved helper without changing its process or execution domain.
        // Direct parenthood remains part of the original daemon launch proof.
        self.key == other.key
            && self.uid == other.uid
            && self.group == other.group
            && self.session == other.session
            && self.executable == other.executable
            && self.domain == other.domain
    }
}

struct RegisteredLaunch<'a> {
    application_id: &'a str,
    process: ProcessKey,
    executable: FileIdentity,
    application_executable: FileIdentity,
    image_declaration: Option<&'a launch_images::RetainedLaunchImage>,
    domain: ExecutionDomain,
    /// The launch's own frontend leaf beside `domain`'s workers group, where
    /// it has one. It is still this launch's group, never another launch's.
    frontend_group: Option<GroupIdentity>,
    uid: u32,
}

impl RegisteredLaunch<'_> {
    /// Whether `process` stands in the execution domain of `root`, this
    /// launch's own process: exactly, or in every namespace and root alike
    /// but moved into the launch's own frontend leaf.
    fn shares_domain(&self, process: ProcessFacts, root: ProcessFacts) -> bool {
        process.domain == root.domain
            || self.frontend_group.is_some_and(|frontend| {
                process.domain.group == frontend
                    && ExecutionDomain {
                        group: root.domain.group,
                        ..process.domain
                    } == root.domain
            })
    }
}

/// The native adapter holds exact process handles throughout both observations.
/// Tests supply snapshots and handle liveness directly, without a clock, thread,
/// or a real namespace. Missing evidence fails closed in the same verifier.
trait PrincipalFacts {
    fn observe(&mut self, process: ProcessKey) -> Option<ProcessFacts>;
    fn all_alive(&self) -> bool;
}

struct ProcFacts {
    handles: Vec<OwnedFd>,
    protected_domains: Vec<ProcessFacts>,
}

/// Evidence from the same authenticated service admission, retained for one
/// generic caller/thread lease. No serialized value can recreate this proof.
pub(super) struct ServiceCallerProof {
    facts: ProcFacts,
    launch: ProcessFacts,
    peer: ProcessFacts,
    caller: ProcessFacts,
}

impl ServiceCallerProof {
    pub(super) fn caller(&self) -> seeddesk_core::process_facts::ProcessReference {
        seeddesk_core::process_facts::ProcessReference {
            pid: self.caller.key.pid,
            start_ticks: self.caller.key.start_ticks,
        }
    }

    pub(super) fn uid(&self) -> u32 {
        self.caller.uid
    }

    pub(super) fn revalidate(&mut self) -> bool {
        retained_caller_matches(&mut self.facts, self.launch, self.peer, self.caller)
            && self.facts.revalidate_domains()
            && proven_launch_member(
                &ProcessLaunchLineage::read(self.caller.key.pid),
                self.caller,
                self.launch,
            )
    }

    pub(super) fn same_launch(&mut self, pid: u32) -> bool {
        let Some(start_ticks) = process_start_ticks(pid).ok() else {
            return false;
        };
        let Some(process) = self.facts.observe(ProcessKey { pid, start_ticks }) else {
            return false;
        };
        self.facts.all_alive()
            && proven_launch_member(&ProcessLaunchLineage::read(pid), process, self.launch)
    }

    pub(super) fn handles(&self) -> Vec<std::os::fd::BorrowedFd<'_>> {
        self.facts
            .handles
            .iter()
            .map(|handle| handle.as_fd())
            .collect()
    }
}

fn proven_launch_member(
    lineage: &ProcessLaunchLineage,
    process: ProcessFacts,
    launch: ProcessFacts,
) -> bool {
    process.uid == launch.uid && lineage.belongs_to(launch.key.pid)
        // Reuse the broker's canonical lineage, with retained execution-domain
        // evidence for detached members. A numeric process group alone does
        // not give an unrelated launch authority over a target thread.
        && (lineage.ancestry.contains(&launch.key.pid) || process.domain == launch.domain)
}

fn retained_caller_matches(
    facts: &mut impl PrincipalFacts,
    launch: ProcessFacts,
    peer: ProcessFacts,
    caller: ProcessFacts,
) -> bool {
    facts.observe(launch.key) == Some(launch)
        && facts
            .observe(peer.key)
            .is_some_and(|current| peer.same_relay_identity(current))
        && facts.observe(caller.key) == Some(caller)
        && facts.all_alive()
}

/// Cap on live private buses and approved relays; at ~30 fds per launch, 1024 keeps the broker's
/// descriptor limit as the real bound so exhaustion reports itself in the journal.
const MAX_PRINCIPAL_RELAYS: usize = 1024;

struct ApprovedRelay {
    owner: DesktopApplicationInstance,
    facts: ProcessFacts,
    /// Retaining an `O_PATH` descriptor prevents inode reuse after an accepted
    /// image retires without asking a filesystem server on open or close.
    executable: OwnedFd,
    process: OwnedFd,
}

enum RelayEvidenceUse {
    RetainedOnly,
    Observe(OwnedFd),
}

struct ApprovedServiceDomain {
    owner: DesktopApplicationInstance,
    launcher: ProcessFacts,
    daemon: ProcessFacts,
    _launcher_image: OwnedFd,
    _daemon_image: OwnedFd,
    launcher_process: OwnedFd,
    daemon_process: OwnedFd,
    endpoint: Option<RegisteredBusIdentity>,
}

/// Process-scoped provenance stays in the stable broker through successful
/// reloads, rejected candidates and generation recovery. No generation state
/// or application-supplied description can add an entry.
#[derive(Default)]
pub(super) struct ServicePrincipalRelays {
    approved: BTreeMap<ProcessKey, ApprovedRelay>,
    domains: BTreeMap<ProcessKey, ApprovedServiceDomain>,
    #[cfg(test)]
    pub(super) observations: Vec<ServiceAuthenticationObservation>,
    #[cfg(test)]
    pub(super) test_endpoints: BTreeMap<DesktopApplicationInstance, RegisteredBusIdentity>,
}

/// Test-local receipts from the real admission classifier; never metrics or
/// generation input, and never used to supply identity to an incoming call.
#[cfg(test)]
#[derive(Clone, Debug)]
pub(super) struct ServiceAuthenticationObservation {
    pub(super) application_id: String,
    pub(super) instance: DesktopApplicationInstance,
    pub(super) principal: Option<DesktopServicePrincipal>,
    pub(super) authenticated_relay: bool,
    pub(super) authenticated_image: Option<AuthenticatedImage>,
    pub(super) origin: DesktopServiceOrigin,
    pub(super) body: Vec<u8>,
}

#[cfg(test)]
impl ServicePrincipalRelays {
    /// How many launches this holds custody of, and how many of those have a
    /// registered bus: for a scenario to see custody taken and given back.
    pub(super) fn custody(&self) -> (usize, usize) {
        (
            self.domains.len(),
            self.domains
                .values()
                .filter(|domain| domain.endpoint.is_some())
                .count(),
        )
    }

    pub(crate) fn install_test_bus_endpoint(
        &mut self,
        owner: DesktopApplicationInstance,
        proof: RegisteredBusIdentity,
    ) {
        self.test_endpoints.insert(owner, proof);
    }
}

impl ServicePrincipalRelays {
    /// Release the custody of everything that has ended. Called when an
    /// application ends as well as before each use, so that closing a window
    /// frees its descriptors at once rather than at the next launch.
    pub(super) fn prune(&mut self) {
        self.domains.retain(|_, domain| {
            // Keep a dead original daemon as a refusal until its launcher
            // exits. Re-registering must never substitute another bus.
            process_handle_alive(&domain.launcher_process)
        });
        for domain in self.domains.values_mut() {
            if domain
                .endpoint
                .as_ref()
                .is_some_and(RegisteredBusIdentity::withdrawn)
            {
                domain.endpoint = None;
            }
        }
        self.approved.retain(|_, relay| {
            seeddesk_wait::ready(
                &relay.process,
                seeddesk_wait::Interest::Readable,
                &seeddesk_wait::Now,
            )
            .is_ok_and(|ended| !ended)
        });
    }

    fn service_domain(
        &self,
        owner: DesktopApplicationInstance,
        launcher: ProcessFacts,
        relay: ProcessFacts,
    ) -> Option<(ProcessFacts, OwnedFd)> {
        let domain = self.domains.get(&launcher.key)?;
        if domain.owner != owner
            || domain.launcher != launcher
            || !process_handle_alive(&domain.launcher_process)
            || !process_handle_alive(&domain.daemon_process)
            || (relay != launcher
                && (relay.group != domain.daemon.key.pid || relay.session != domain.daemon.key.pid))
        {
            return None;
        }
        Some((domain.daemon, domain.daemon_process.try_clone().ok()?))
    }

    fn verified(
        &self,
        owner: DesktopApplicationInstance,
        facts: ProcessFacts,
    ) -> Option<FileIdentity> {
        let relay = self.approved.get(&facts.key)?;
        (relay.owner == owner
            && relay.facts.same_relay_identity(facts)
            && cached_identity_fd(&relay.executable)
                .ok()
                .is_some_and(|(identity, _)| identity == facts.executable))
        .then_some(facts.executable)
    }

    fn remember(
        &mut self,
        owner: DesktopApplicationInstance,
        facts: ProcessFacts,
        executable: OwnedFd,
        process: OwnedFd,
    ) -> bool {
        self.prune();
        if self.approved.len() >= MAX_PRINCIPAL_RELAYS && !self.approved.contains_key(&facts.key) {
            return false;
        }
        if cached_identity_fd(&executable)
            .ok()
            .is_none_or(|(identity, regular)| !regular || identity != facts.executable)
        {
            return false;
        }
        self.approved.insert(
            facts.key,
            ApprovedRelay {
                owner,
                facts,
                executable,
                process,
            },
        );
        true
    }
}

fn process_handle_alive(handle: &OwnedFd) -> bool {
    seeddesk_wait::ready(
        handle,
        seeddesk_wait::Interest::Readable,
        &seeddesk_wait::Now,
    )
    .is_ok_and(|ended| !ended)
}

fn original_service_domain(
    launcher: ProcessFacts,
    daemon: ProcessFacts,
    expected_launcher: FileIdentity,
    expected_daemon: FileIdentity,
) -> bool {
    launcher.executable == expected_launcher
        && expected_launcher.valid()
        && daemon.executable == expected_daemon
        && expected_daemon.valid()
        && daemon.parent == launcher.key.pid
        && daemon.group == daemon.key.pid
        && daemon.session == daemon.key.pid
        && daemon.session != launcher.session
        && daemon.uid == launcher.uid
        && daemon.domain == launcher.domain
}

impl ProcFacts {
    fn observe_with(
        &mut self,
        process: ProcessKey,
        ask: &impl Fn(BorrowedFd<'_>, &Path, AtFlags, StatxFlags) -> io::Result<Statx>,
    ) -> Option<ProcessFacts> {
        if process.pid == 0 || process.start_ticks == 0 || !self.all_alive() {
            return None;
        }
        let path = PathBuf::from(format!("/proc/{}", process.pid));
        let (state, start_ticks) = process_state_and_start_ticks(process.pid).ok()?;
        if matches!(state, 'Z' | 'X' | 'x') || start_ticks != process.start_ticks {
            return None;
        }
        // Sandboxes may hide executable or namespace info while keeping birth/UID readable; fall
        // back to default so sandboxed callers lose principal/relay trust but can still request
        // per-instance consent.
        let executable = cached_identity_path_with(&path.join("exe"), ask)
            .ok()
            .and_then(|(identity, regular)| regular.then_some(identity))
            .unwrap_or_default();
        let root = cached_identity_path_with(&path.join("root"), ask)
            .ok()
            .map(|(identity, _)| identity)
            .unwrap_or_default();
        let object = |suffix: &str| {
            fs::metadata(path.join(suffix))
                .ok()
                .map(|metadata| FileIdentity::of(&metadata))
                .unwrap_or_default()
        };
        let facts = ProcessFacts {
            key: process,
            uid: fs::metadata(&path).ok()?.uid(),
            parent: 0,
            group: 0,
            session: 0,
            executable,
            domain: ExecutionDomain {
                root,
                mount: object("ns/mnt"),
                group: group_identity(process.pid),
                user: object("ns/user"),
                pid: object("ns/pid"),
            },
        };
        let stat = fs::read_to_string(path.join("stat")).ok()?;
        let mut fields = stat.rsplit_once(')')?.1.split_whitespace().skip(1);
        let facts = ProcessFacts {
            parent: fields.next()?.parse().ok()?,
            group: fields.next()?.parse().ok()?,
            session: fields.next()?.parse().ok()?,
            ..facts
        };
        let (state, after) = process_state_and_start_ticks(process.pid).ok()?;
        (after == process.start_ticks && !matches!(state, 'Z' | 'X' | 'x') && self.all_alive())
            .then_some(facts)
    }
}

impl PrincipalFacts for ProcFacts {
    fn observe(&mut self, process: ProcessKey) -> Option<ProcessFacts> {
        self.observe_with(process, &kernel_statx)
    }

    fn all_alive(&self) -> bool {
        self.handles.iter().all(|handle| {
            seeddesk_wait::ready(
                handle,
                seeddesk_wait::Interest::Readable,
                &seeddesk_wait::Now,
            )
            .is_ok_and(|ended| !ended)
        })
    }
}

impl ProcFacts {
    fn revalidate_domains(&mut self) -> bool {
        self.protected_domains
            .clone()
            .into_iter()
            .all(|expected| self.observe(expected.key) == Some(expected))
            && self.all_alive()
    }
}

struct PrincipalCaller {
    peer: ProcessKey,
    caller: ProcessKey,
    /// A trusted transport supplied an exact delegated birth, revalidated by
    /// the native adapter. A legacy PID alone never sets this.
    delegated: bool,
    /// Set only for a delegated call by a trusted, executable-verified relay.
    relay_executable: Option<FileIdentity>,
    /// An exact active generation is a trusted endpoint outside the launch's
    /// mount domain. Ordinary per-launch helpers must remain in that domain.
    active_desktop: bool,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct DesktopServiceAuthentication {
    pub(super) principal: Option<DesktopServicePrincipal>,
    pub(super) authenticated_relay: bool,
    pub(super) authenticated_image: Option<AuthenticatedImage>,
}

fn authenticate_service_request(
    facts: &mut impl PrincipalFacts,
    launch: &RegisteredLaunch<'_>,
    source: &PrincipalCaller,
) -> Option<DesktopServiceAuthentication> {
    if !launch.executable.valid() || !launch.application_executable.valid() || !facts.all_alive() {
        return None;
    }
    let root = facts.observe(launch.process)?;
    let peer = facts.observe(source.peer)?;
    let caller = if source.caller == source.peer {
        peer
    } else {
        facts.observe(source.caller)?
    };
    if (!source.delegated && source.caller != source.peer)
        || root.executable != launch.executable
        || root.domain != launch.domain
        || root.uid != launch.uid
        || peer.uid != launch.uid
        || caller.uid != launch.uid
    {
        return None;
    }
    let verified_relay = source.delegated
        && source
            .relay_executable
            .is_some_and(|relay| relay.valid() && peer.executable == relay)
        && (source.active_desktop || peer.domain == root.domain);
    let caller_authenticated =
        launch.shares_domain(caller, root) && (!source.delegated || verified_relay);
    let principal = (caller.executable == launch.application_executable && caller_authenticated)
        .then(|| DesktopServicePrincipal::Registered {
            application_id: launch.application_id.to_owned(),
        })
        .filter(|principal| principal.validate().is_ok());
    let authenticated_image = caller_authenticated
        .then_some(launch.image_declaration)
        .flatten()
        .and_then(|image| {
            image.authenticated(
                seeddesk_core::process_facts::ProcessReference {
                    pid: caller.key.pid,
                    start_ticks: caller.key.start_ticks,
                },
                caller.executable.device,
                caller.executable.inode,
            )
        });
    // Recheck pinned processes after the image's metadata read as well. Neither
    // the retained file nor a matching source key supplies caller authority.
    if facts.observe(launch.process)? != root
        || facts.observe(source.peer)? != peer
        || facts.observe(source.caller)? != caller
        || !facts.all_alive()
    {
        return None;
    }
    Some(DesktopServiceAuthentication {
        principal,
        authenticated_relay: verified_relay && !source.active_desktop,
        authenticated_image,
    })
}

#[cfg(test)]
fn registered_principal(
    facts: &mut impl PrincipalFacts,
    launch: &RegisteredLaunch<'_>,
    source: &PrincipalCaller,
) -> Option<DesktopServicePrincipal> {
    authenticate_service_request(facts, launch, source)?.principal
}

fn relay_image_matches(
    facts: &mut impl PrincipalFacts,
    launch: ProcessFacts,
    peer: ProcessFacts,
    accepted: FileIdentity,
) -> bool {
    accepted.valid()
        && peer.executable == accepted
        && facts.observe(peer.key) == Some(peer)
        && facts.observe(launch.key) == Some(launch)
        && facts.all_alive()
}

impl Runtime {
    /// Authentication failure removes only the optional persistent fact; it
    /// never changes the request's existing exact owner or consent eligibility.
    pub(super) fn desktop_service_authentication(
        &mut self,
        call: &IncomingServiceCall,
        identity: &ApplicationConnectionIdentity,
        origin: &DesktopServiceOrigin,
    ) -> DesktopServiceAuthentication {
        let authenticated = self
            .desktop_service_authentication_inner(call, identity, origin)
            .map(|(authentication, _proof)| authentication)
            .unwrap_or_default();
        #[cfg(test)]
        if self.application_session.harness.is_some() {
            if self.service_principal_relays.observations.len() == 64 {
                self.service_principal_relays.observations.remove(0);
            }
            self.service_principal_relays
                .observations
                .push(ServiceAuthenticationObservation {
                    application_id: identity.application_id.clone(),
                    instance: identity.instance,
                    principal: authenticated.principal.clone(),
                    authenticated_relay: authenticated.authenticated_relay,
                    authenticated_image: authenticated.authenticated_image.clone(),
                    origin: origin.clone(),
                    body: call.body.clone(),
                });
        }
        authenticated
    }

    fn desktop_service_authentication_inner(
        &mut self,
        call: &IncomingServiceCall,
        identity: &ApplicationConnectionIdentity,
        origin: &DesktopServiceOrigin,
    ) -> Option<(DesktopServiceAuthentication, ServiceCallerProof)> {
        let application = self.application_children.iter().find(|application| {
            application.instance == identity.instance
                && application.child.id() == identity.launch_pid
        })?;
        let application_id = application.application_id.clone();
        let image_declaration = application.image_declaration.clone();
        let launch = RegisteredLaunch {
            application_id: &application_id,
            process: ProcessKey {
                pid: application.child.id(),
                start_ticks: application.process_start_ticks?,
            },
            executable: cached_identity_fd(&application.launcher_image).ok()?.0,
            application_executable: cached_identity_fd(&application.application_image).ok()?.0,
            image_declaration: image_declaration.as_deref(),
            domain: ExecutionDomain::registered(&application.workspace)?,
            frontend_group: application
                .workspace
                .control_group_directory()
                .and_then(GroupIdentity::frontend_beside),
            uid: self.application_session.uid,
        };
        // A socket's peer PID may outlive that process and be reused. Obtain
        // its exact kernel process handle from the connection itself; reopening
        // the numeric PID is insufficient. Older kernels simply yield None.
        let socket = UnixStream::from(call.connection.try_clone().ok()?);
        let peer_handle = seeddesk_core::unix_socket::peer_pidfd(&socket).ok()?;
        let launch_handle = crate::spawner::ManagedChild::pidfd(&application.child).ok()?;
        let retained_peer = peer_handle.try_clone().ok()?;
        let mut facts = ProcFacts {
            handles: vec![peer_handle, launch_handle],
            protected_domains: Vec::new(),
        };
        let peer = ProcessKey {
            pid: call.peer_pid,
            start_ticks: origin.peer.start_ticks,
        };
        let mut caller = peer;
        if let Some(pid) = call.delegated_pid {
            let subject = call.delegated_process?;
            if subject.pid != pid
                || !origin.delegated.as_ref().is_some_and(|described| {
                    described.pid == subject.pid && described.start_ticks == subject.start_ticks
                })
            {
                return None;
            }
            if self
                .application_identity_for_process(pid)
                .is_some_and(|caller| caller.instance != identity.instance)
            {
                return None;
            }
            subject.validate().ok()?;
            caller = ProcessKey {
                pid,
                start_ticks: subject.start_ticks,
            };
            let pinned = seeddesk_wait::Process::pin(pid).ok()??;
            facts
                .handles
                .push(pinned.as_fd().try_clone_to_owned().ok()?);
        } else if call.active_desktop {
            // The generation itself is never the requesting application.
            return None;
        }
        let relay_executable = if call.delegated_pid.is_some() {
            self.authenticate_service_relay(
                &mut facts,
                &launch,
                peer,
                identity.instance,
                call.active_desktop,
                if call.active_desktop {
                    RelayEvidenceUse::Observe(retained_peer)
                } else {
                    RelayEvidenceUse::RetainedOnly
                },
            )
        } else {
            None
        };
        let retained_launch = facts.observe(launch.process)?;
        let retained_peer = facts.observe(peer)?;
        let retained_caller = facts.observe(caller)?;
        let mut authenticated = authenticate_service_request(
            &mut facts,
            &launch,
            &PrincipalCaller {
                peer,
                caller,
                delegated: call.delegated_process.is_some(),
                relay_executable,
                active_desktop: call.active_desktop,
            },
        )?;
        if call.delegated_process.is_some_and(|subject| {
            self.application_identity_for_process(subject.pid)
                .is_some_and(|caller| caller.instance != identity.instance)
        }) {
            return None;
        }
        if identity.application_id != application_id {
            authenticated.principal = None;
            authenticated.authenticated_image = None;
        }
        if !facts.revalidate_domains() {
            return None;
        }
        if facts.observe(launch.process)? != retained_launch
            || facts.observe(peer)? != retained_peer
            || facts.observe(caller)? != retained_caller
            || !facts.all_alive()
        {
            return None;
        }
        let retained = ServiceCallerProof {
            launch: retained_launch,
            peer: retained_peer,
            caller: retained_caller,
            facts,
        };
        Some((authenticated, retained))
    }

    pub(super) fn desktop_service_caller_proof(
        &mut self,
        call: &IncomingServiceCall,
        identity: &ApplicationConnectionIdentity,
        origin: &DesktopServiceOrigin,
    ) -> Option<ServiceCallerProof> {
        let (authentication, mut retained) =
            self.desktop_service_authentication_inner(call, identity, origin)?;
        // Thread ownership never borrows persistent permission from a label.
        drop(authentication.principal);
        (authentication.authenticated_relay && retained.revalidate()).then_some(retained)
    }

    fn authenticate_service_relay(
        &mut self,
        facts: &mut ProcFacts,
        launch: &RegisteredLaunch<'_>,
        peer: ProcessKey,
        owner: DesktopApplicationInstance,
        active: bool,
        evidence: RelayEvidenceUse,
    ) -> Option<FileIdentity> {
        let before = facts.observe(peer)?;
        let root = facts.observe(launch.process)?;
        if root.domain != launch.domain
            || before.uid != launch.uid
            || root.uid != launch.uid
            || (!active && before.domain != root.domain)
        {
            return None;
        }
        self.service_principal_relays.prune();
        if !active {
            let (daemon, handle) = self
                .service_principal_relays
                .service_domain(owner, root, before)?;
            facts.handles.push(handle);
            if facts.observe(daemon.key)? != daemon || !facts.all_alive() {
                return None;
            }
            facts.protected_domains.push(daemon);
            // Only the broker-started declared launcher can bind this domain.
            // Its own trusted pre-client work may delegate outside the bus
            // daemon's separate session. A same-image descendant is not it.
            if before == root {
                return (root.executable == launch.executable
                    && facts.observe(peer)? == before
                    && facts.observe(launch.process)? == root
                    && facts.all_alive())
                .then_some(root.executable);
            }
        }
        if let Some(verified) = self.service_principal_relays.verified(owner, before) {
            return Some(verified);
        }
        // Publishing or sending a registration grants no authority. Only its
        // completed broker observation may create an Application relay record.
        let RelayEvidenceUse::Observe(peer_handle) = evidence else {
            return None;
        };
        let (image, generation_handle) = if active {
            // The active-generation origin remains tied to the exact worker
            // currently owned by the broker, including its process lifetime.
            let image = self.accepted_service_relay_image().ok()?;
            let generation = self.wayland.desktop.worker_identity()?;
            let handle = seeddesk_wait::Process::pin(generation).ok()??;
            if handle.ended().ok()? {
                return None;
            }
            (image.try_clone().ok()?, Some(handle))
        } else {
            // A dormant original bus may activate its accepted helper after a
            // reload. Its launch retained this exact image before preparation;
            // neither the current worker nor a later registry supplies it.
            let application = self.application_children.iter().find(|application| {
                application.instance == owner
                    && application.child.id() == launch.process.pid
                    && application.process_start_ticks == Some(launch.process.start_ticks)
            })?;
            (application.service_relay_image.try_clone().ok()?, None)
        };
        let approved = cached_identity_fd(&image).ok()?.0;
        let executable =
            open_path_descriptor(Path::new(&format!("/proc/{}/exe", peer.pid))).ok()?;
        if !relay_image_matches(facts, root, before, approved)
            || generation_handle
                .as_ref()
                .is_some_and(|handle| !handle.ended().is_ok_and(|ended| !ended))
        {
            return None;
        }
        self.service_principal_relays
            .remember(owner, before, executable, peer_handle)
            .then_some(approved)
    }

    /// Say why a launch's registration was refused, in the developer journal.
    /// The refusal the launch itself receives is deliberately only a word.
    /// Everything named here is a fixed step or an operating system error.
    pub(super) fn log_registration_refused(
        application_id: &str,
        registration: &'static str,
        error: &anyhow::Error,
    ) {
        use seeddesk_core::descriptor_limit::{exhausted_now, is_exhaustion, usage};
        let exhausted = exhausted_now()
            || error
                .chain()
                .filter_map(|cause| cause.downcast_ref::<io::Error>())
                .any(is_exhaustion);
        let (descriptor_limit, open_descriptors) = usage();
        if exhausted {
            error!(
                event = "application_bus_registration_refused",
                application_id,
                registration,
                reason = "descriptors_exhausted",
                descriptor_limit,
                open_descriptors,
                error = %format_args!("{error:#}"),
                "the broker has no free file descriptors, so this application cannot start until others close"
            );
        } else {
            warn!(
                event = "application_bus_registration_refused",
                application_id,
                registration,
                reason = "step_failed",
                descriptor_limit,
                open_descriptors,
                error = %format_args!("{error:#}")
            );
        }
    }

    pub(super) fn register_desktop_service_relay(
        &mut self,
        call: &IncomingServiceCall,
        identity: &ApplicationConnectionIdentity,
        origin: &DesktopServiceOrigin,
    ) -> Result<()> {
        let application = self
            .application_children
            .iter()
            .find(|application| {
                application.instance == identity.instance
                    && application.child.id() == identity.launch_pid
            })
            .context("the launch is no longer tracked")?;
        let id = application.application_id.clone();
        let launcher_role = application.relay_launcher;
        let launch = RegisteredLaunch {
            application_id: &id,
            process: ProcessKey {
                pid: application.child.id(),
                start_ticks: application
                    .process_start_ticks
                    .context("the launch's process birth is unknown")?,
            },
            executable: cached_identity_fd(&application.launcher_image)
                .context("read the launcher's retained image")?
                .0,
            application_executable: cached_identity_fd(&application.application_image)
                .context("read the application's retained image")?
                .0,
            image_declaration: None,
            domain: ExecutionDomain::registered(&application.workspace)
                .context("read the launch's execution domain")?,
            frontend_group: application
                .workspace
                .control_group_directory()
                .and_then(GroupIdentity::frontend_beside),
            uid: self.application_session.uid,
        };
        let socket = UnixStream::from(
            call.connection
                .try_clone()
                .context("copy the caller's connection")?,
        );
        let peer_handle = seeddesk_core::unix_socket::peer_pidfd(&socket)
            .context("open a handle on the caller")?;
        let retained_peer = peer_handle
            .try_clone()
            .context("copy the handle on the caller")?;
        let launch_handle = crate::spawner::ManagedChild::pidfd(&application.child)
            .context("open a handle on the launch")?;
        let mut facts = ProcFacts {
            handles: vec![peer_handle, launch_handle],
            protected_domains: Vec::new(),
        };
        let peer = ProcessKey {
            pid: call.peer_pid,
            start_ticks: origin.peer.start_ticks,
        };
        if peer == launch.process {
            ensure!(
                launcher_role,
                "the launch's process has no accepted launcher role"
            );
            return self.register_service_domain(
                &mut facts,
                &launch,
                identity.instance,
                retained_peer,
            );
        }
        self.authenticate_service_relay(
            &mut facts,
            &launch,
            peer,
            identity.instance,
            false,
            RelayEvidenceUse::Observe(retained_peer),
        )
        .context("the caller is no accepted relay of this launch")?;
        ensure!(
            facts.revalidate_domains(),
            "the relay's execution domain changed"
        );
        Ok(())
    }

    fn register_service_domain(
        &mut self,
        facts: &mut ProcFacts,
        launch: &RegisteredLaunch<'_>,
        owner: DesktopApplicationInstance,
        launcher_process: OwnedFd,
    ) -> Result<()> {
        use std::io::Read as _;
        // Only the exact broker-spawned launcher may register here (before starting the client,
        // after clearing daemon env and sealing activation policy); same-executable descendants are
        // rejected.
        let launcher = facts
            .observe(launch.process)
            .context("observe the launcher process")?;
        ensure!(
            launcher.executable == launch.executable
                && launcher.domain == launch.domain
                && launcher.uid == launch.uid,
            "the launcher is not the launch's accepted image in its execution domain"
        );
        self.service_principal_relays.prune();
        if self
            .service_principal_relays
            .domains
            .contains_key(&launch.process)
        {
            // A repeated registration acknowledges only the same retained live
            // original daemon, independently of later installed helper paths.
            let (daemon, handle) = self
                .service_principal_relays
                .service_domain(owner, launcher, launcher)
                .context("the retained original daemon is gone")?;
            facts.handles.push(handle);
            ensure!(
                facts.observe(daemon.key) == Some(daemon)
                    && facts.observe(launch.process) == Some(launcher)
                    && facts.all_alive(),
                "the retained original daemon or its launcher changed"
            );
            return Ok(());
        }
        ensure!(
            self.service_principal_relays.domains.len() < MAX_PRINCIPAL_RELAYS,
            "{MAX_PRINCIPAL_RELAYS} launches already hold a private bus"
        );
        let protected_path = seeddesk_core::system_executables::resolved_system_executable(
            "/usr/bin/dbus-daemon",
            "private message bus daemon",
        )
        .context("locate the system's message bus daemon")?;
        let protected =
            File::open(protected_path).context("open the system's message bus daemon")?;
        let expected = cached_identity_fd(&protected)
            .context("read the system's message bus daemon")?
            .0;
        let mut children = String::new();
        File::open(format!("/proc/{0}/task/{0}/children", launch.process.pid))
            .context("open the launcher's list of children")?
            .take(8193)
            .read_to_string(&mut children)
            .context("read the launcher's list of children")?;
        ensure!(
            children.len() <= 8192,
            "the launcher's list of children is too long"
        );
        let children = children
            .split_whitespace()
            .map(str::parse::<u32>)
            .collect::<std::result::Result<Vec<_>, _>>()
            .context("parse the launcher's list of children")?;
        ensure!(children.len() <= 64, "the launcher has too many children");
        let mut original = None;
        for pid in children {
            let Some(process) = seeddesk_wait::Process::pin(pid)
                .context("open a handle on one of the launcher's children")?
            else {
                continue;
            };
            let key = ProcessKey {
                pid,
                start_ticks: process_start_ticks(pid)
                    .context("read the birth of one of the launcher's children")?,
            };
            facts.handles.push(
                process
                    .as_fd()
                    .try_clone_to_owned()
                    .context("copy the handle on one of the launcher's children")?,
            );
            let candidate = facts
                .observe(key)
                .context("observe one of the launcher's children")?;
            if original_service_domain(launcher, candidate, launch.executable, expected) {
                ensure!(
                    original.is_none(),
                    "the launcher has two children that could be its original daemon"
                );
                original = Some((
                    candidate,
                    process
                        .as_fd()
                        .try_clone_to_owned()
                        .context("copy the handle on the original daemon")?,
                ));
            }
        }
        let (daemon, daemon_process) =
            original.context("the launcher has no child that is its original daemon")?;
        let launcher_image =
            open_path_descriptor(Path::new(&format!("/proc/{}/exe", launcher.key.pid)))
                .context("pin the launcher's image")?;
        let daemon_image =
            open_path_descriptor(Path::new(&format!("/proc/{}/exe", daemon.key.pid)))
                .context("pin the daemon's image")?;
        ensure!(
            cached_identity_fd(&launcher_image)
                .context("read the launcher's image")?
                .0
                == launcher.executable
                && cached_identity_fd(&daemon_image)
                    .context("read the daemon's image")?
                    .0
                    == daemon.executable
                && facts.observe(launch.process) == Some(launcher)
                && facts.observe(daemon.key) == Some(daemon)
                && facts.all_alive(),
            "the launcher or its original daemon changed while being pinned"
        );
        self.service_principal_relays.domains.insert(
            launch.process,
            ApprovedServiceDomain {
                owner,
                launcher,
                daemon,
                _launcher_image: launcher_image,
                _daemon_image: daemon_image,
                launcher_process,
                daemon_process,
                endpoint: None,
            },
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    struct Fixture {
        snapshots: BTreeMap<u32, VecDeque<Option<ProcessFacts>>>,
        alive: bool,
    }

    impl PrincipalFacts for Fixture {
        fn observe(&mut self, process: ProcessKey) -> Option<ProcessFacts> {
            let entries = self.snapshots.get_mut(&process.pid)?;
            let value = if entries.len() > 1 {
                entries.pop_front()?
            } else {
                *entries.front()?
            };
            value.filter(|value| value.key == process)
        }
        fn all_alive(&self) -> bool {
            self.alive
        }
    }

    fn file(inode: u64) -> FileIdentity {
        FileIdentity { device: 1, inode }
    }

    fn process(pid: u32, executable: u64) -> ProcessFacts {
        ProcessFacts {
            key: ProcessKey {
                pid,
                start_ticks: u64::from(pid) * 100,
            },
            uid: 1000,
            parent: 1,
            group: 1,
            session: 1,
            executable: file(executable),
            domain: ExecutionDomain {
                root: file(10),
                mount: file(11),
                group: GroupIdentity::named("/launch-14"),
                user: file(12),
                pid: file(13),
            },
        }
    }

    fn fixture(processes: &[ProcessFacts]) -> Fixture {
        Fixture {
            snapshots: processes
                .iter()
                .map(|p| (p.key.pid, VecDeque::from([Some(*p)])))
                .collect(),
            alive: true,
        }
    }

    #[test]
    fn retained_caller_proof_rejects_helper_caller_launch_and_domain_replacement() {
        let launch = process(10, 100);
        let helper = process(11, 110);
        let caller = process(12, 120);
        assert!(retained_caller_matches(
            &mut fixture(&[launch, helper, caller]),
            launch,
            helper,
            caller
        ));
        for victim in [launch, helper, caller] {
            for change in 0..4 {
                let mut changed = victim;
                match change {
                    0 => changed.key.start_ticks += 1,
                    1 => changed.executable = file(999),
                    2 => changed.uid += 1,
                    _ => changed.domain.mount = file(999),
                }
                let mut input = [launch, helper, caller];
                *input
                    .iter_mut()
                    .find(|value| value.key.pid == victim.key.pid)
                    .unwrap() = changed;
                assert!(!retained_caller_matches(
                    &mut fixture(&input),
                    launch,
                    helper,
                    caller
                ));
            }
            let remaining = [launch, helper, caller]
                .into_iter()
                .filter(|value| value.key.pid != victim.key.pid)
                .collect::<Vec<_>>();
            assert!(!retained_caller_matches(
                &mut fixture(&remaining),
                launch,
                helper,
                caller
            ));
        }
        let mut dead = fixture(&[launch, helper, caller]);
        dead.alive = false;
        assert!(!retained_caller_matches(&mut dead, launch, helper, caller));
        let mut reparented = helper;
        reparented.parent += 1;
        assert!(retained_caller_matches(
            &mut fixture(&[launch, reparented, caller]),
            launch,
            helper,
            caller
        ));
    }

    #[test]
    fn thread_authority_requires_ancestry_or_retained_domain_beyond_a_numeric_group() {
        let launch = process(10, 100);
        let mut foreign = process(11, 110);
        foreign.domain.mount = file(999);
        let mut lineage = ProcessLaunchLineage {
            ancestry: vec![11, 1],
            process_group: Some(10),
            process_group_ancestry: vec![],
        };
        assert!(!proven_launch_member(&lineage, foreign, launch));
        foreign.domain = launch.domain;
        assert!(proven_launch_member(&lineage, foreign, launch));
        foreign.domain.mount = file(999);
        lineage.ancestry = vec![11, 10, 1];
        assert!(proven_launch_member(&lineage, foreign, launch));
        foreign.uid += 1;
        assert!(!proven_launch_member(&lineage, foreign, launch));
    }

    fn launch(root: ProcessFacts) -> RegisteredLaunch<'static> {
        RegisteredLaunch {
            application_id: "terminal",
            process: root.key,
            executable: root.executable,
            application_executable: root.executable,
            image_declaration: None,
            domain: root.domain,
            frontend_group: None,
            uid: 1000,
        }
    }

    fn direct(peer: ProcessFacts) -> PrincipalCaller {
        PrincipalCaller {
            peer: peer.key,
            caller: peer.key,
            delegated: false,
            relay_executable: None,
            active_desktop: false,
        }
    }

    #[test]
    fn declared_image_requires_exact_live_caller_and_verified_relay() {
        let directory = tempfile::tempdir().unwrap();
        let retained = launch_images::tests::prepared_image_fixture(directory.path());
        let actual = FileIdentity::of(&fs::metadata(directory.path().join("native")).unwrap());
        let root = process(10, 100);
        let relay = process(11, 300);
        let mut caller = process(12, 200);
        caller.executable = actual;
        let mut declared = launch(root);
        declared.image_declaration = Some(&retained);
        let receipt =
            authenticate_service_request(&mut fixture(&[root, caller]), &declared, &direct(caller))
                .unwrap();
        // A declared installed native payload can differ from the registered
        // launcher recipe. The optional facts remain independent.
        assert!(receipt.principal.is_none());
        let image = receipt.authenticated_image.unwrap();
        assert_eq!(image.source_key, "OPAQUE:../source_key");
        assert_eq!(image.subject.pid, caller.key.pid);
        assert_eq!(image.subject.start_ticks, caller.key.start_ticks);
        assert_eq!((image.device, image.inode), (actual.device, actual.inode));
        let mut source = direct(relay);
        source.caller = caller.key;
        source.delegated = true;
        let receipt =
            authenticate_service_request(&mut fixture(&[root, relay, caller]), &declared, &source)
                .unwrap();
        assert!(receipt.authenticated_image.is_none());
        source.relay_executable = Some(relay.executable);
        assert!(authenticate_service_request(
            &mut fixture(&[root, relay, caller]),
            &declared,
            &source,
        )
        .unwrap()
        .authenticated_image
        .is_some());
        let mut foreign = caller;
        foreign.domain.mount = file(99);
        assert!(authenticate_service_request(
            &mut fixture(&[root, relay, foreign]),
            &declared,
            &source,
        )
        .unwrap()
        .authenticated_image
        .is_none());
        let different = process(12, 999);
        assert!(authenticate_service_request(
            &mut fixture(&[root, relay, different]),
            &declared,
            &source,
        )
        .unwrap()
        .authenticated_image
        .is_none());
        let mut stale = fixture(&[root, relay, caller]);
        stale.snapshots.get_mut(&caller.key.pid).unwrap()[0]
            .as_mut()
            .unwrap()
            .key
            .start_ticks += 1;
        assert!(authenticate_service_request(&mut stale, &declared, &source).is_none());
        let mut exiting = fixture(&[root, relay, caller]);
        exiting.alive = false;
        assert!(authenticate_service_request(&mut exiting, &declared, &source).is_none());
        let mut exec_race = fixture(&[root, relay, caller]);
        exec_race.snapshots.insert(
            caller.key.pid,
            VecDeque::from([Some(caller), Some(different)]),
        );
        assert!(authenticate_service_request(&mut exec_race, &declared, &source).is_none());
        declared.image_declaration = None;
        assert!(authenticate_service_request(
            &mut fixture(&[root, relay, caller]),
            &declared,
            &source,
        )
        .unwrap()
        .authenticated_image
        .is_none());
    }

    #[test]
    fn declared_image_refuses_metadata_drift_until_same_file_worker_reconciliation() {
        let directory = tempfile::tempdir().unwrap();
        let retained = launch_images::tests::prepared_image_fixture(directory.path());
        let native = directory.path().join("native");
        let root = process(10, 100);
        let mut caller = process(12, 200);
        caller.executable = FileIdentity::of(&fs::metadata(&native).unwrap());
        let mut declared = launch(root);
        declared.image_declaration = Some(&retained);
        let before =
            authenticate_service_request(&mut fixture(&[root, caller]), &declared, &direct(caller))
                .unwrap()
                .authenticated_image
                .unwrap();
        let candidate = directory.path().join("candidate");
        fs::hard_link(&native, &candidate).unwrap();
        assert!(authenticate_service_request(
            &mut fixture(&[root, caller]),
            &declared,
            &direct(caller),
        )
        .unwrap()
        .authenticated_image
        .is_none());
        fs::remove_file(candidate).unwrap();
        retained.reconcile_registered_metadata_on_worker().unwrap();
        let after =
            authenticate_service_request(&mut fixture(&[root, caller]), &declared, &direct(caller))
                .unwrap()
                .authenticated_image
                .unwrap();
        assert_eq!(before, after);
    }

    #[test]
    fn the_window_in_its_launchs_frontend_leaf_is_the_registered_program() {
        let workers = "/user.slice/session-1.scope/seeddesk/seeddesk-applications/launch-5/workers";
        let leaf = |path: &str| GroupIdentity::named(path);
        let frontend = workers.replace("/workers", "/frontend");
        assert_eq!(
            GroupIdentity::frontend_beside(&Path::new(CONTROL_GROUP_ROOT).join(&workers[1..])),
            Some(leaf(&frontend))
        );
        for other in ["", "/frontend", "/workers/chat-1"] {
            let directory = workers.replace("/workers", other);
            assert_eq!(
                GroupIdentity::frontend_beside(
                    &Path::new(CONTROL_GROUP_ROOT).join(&directory[1..])
                ),
                None,
                "{directory}"
            );
        }

        let mut guardian = process(10, 101);
        guardian.domain.group = leaf(workers);
        let mut window = process(11, 101);
        window.domain.group = leaf(&frontend);
        let mut declared = launch(guardian);
        let principal = |declared: &RegisteredLaunch<'_>, caller: ProcessFacts| {
            registered_principal(&mut fixture(&[guardian, caller]), declared, &direct(caller))
        };
        // A launch without its own frontend leaf knows no other group.
        assert_eq!(principal(&declared, window), None);
        declared.frontend_group = Some(leaf(&frontend));
        assert_eq!(
            principal(&declared, window),
            Some(DesktopServicePrincipal::Registered {
                application_id: "terminal".into()
            })
        );
        assert!(principal(&declared, guardian).is_some());
        // Another launch's leaf, a sandbox's own namespaces in this leaf, or
        // another program there are still not the registered program.
        let mut foreign = window;
        foreign.domain.group = leaf(&frontend.replace("launch-5", "launch-6"));
        assert_eq!(principal(&declared, foreign), None);
        let mut sandbox = window;
        sandbox.domain.pid = file(888);
        assert_eq!(principal(&declared, sandbox), None);
        let mut other = process(12, 202);
        other.domain.group = leaf(&frontend);
        assert_eq!(principal(&declared, other), None);
    }

    #[test]
    fn registered_exec_is_distinct_from_different_exec_in_own_launch() {
        let root = process(10, 101);
        let own = process(11, 101);
        let browser = process(12, 202);
        let mut facts = fixture(&[root, own, browser]);
        assert_eq!(
            registered_principal(&mut facts, &launch(root), &direct(own)),
            Some(DesktopServicePrincipal::Registered {
                application_id: "terminal".into()
            })
        );
        assert_eq!(
            registered_principal(&mut facts, &launch(root), &direct(browser)),
            None
        );
    }

    #[test]
    fn service_principal_wrapper_separates_custody_from_registered_image() {
        let holder = process(10, 100);
        let native = process(11, 200);
        let descendant = process(12, 300);
        let mut declared = launch(holder);
        declared.application_executable = native.executable;
        assert!(
            registered_principal(&mut fixture(&[holder, native]), &declared, &direct(native))
                .is_some()
        );
        assert!(
            registered_principal(&mut fixture(&[holder]), &declared, &direct(holder)).is_none()
        );
        assert!(registered_principal(
            &mut fixture(&[holder, descendant]),
            &declared,
            &direct(descendant)
        )
        .is_none());
        // The unsupported SDK fallback execs an app root into a holder after
        // application code has run. It cannot preserve even direct identity.
        let original = process(10, 200);
        let original_launch = launch(original);
        assert!(registered_principal(
            &mut fixture(&[holder, native]),
            &original_launch,
            &direct(native)
        )
        .is_none());
    }

    #[test]
    fn same_registered_id_spans_two_launch_and_bus_scopes() {
        let first = process(10, 101);
        let mut second = process(20, 101);
        second.domain.mount = file(99);
        let a = registered_principal(&mut fixture(&[first]), &launch(first), &direct(first));
        let b = registered_principal(&mut fixture(&[second]), &launch(second), &direct(second));
        assert_eq!(a, b);
        assert!(a.is_some());
        assert_ne!(first.key, second.key);
    }

    #[test]
    fn delegated_claim_requires_exact_trusted_relay_and_execution_domain() {
        let root = process(10, 101);
        let relay = process(11, 303);
        let caller = process(12, 101);
        let mut source = direct(relay);
        source.caller = caller.key;
        source.delegated = true;
        assert_eq!(
            registered_principal(&mut fixture(&[root, relay, caller]), &launch(root), &source),
            None
        );
        source.relay_executable = Some(relay.executable);
        assert!(
            registered_principal(&mut fixture(&[root, relay, caller]), &launch(root), &source)
                .is_some()
        );
        source.relay_executable = Some(file(404));
        assert_eq!(
            registered_principal(&mut fixture(&[root, relay, caller]), &launch(root), &source),
            None
        );
        source.relay_executable = Some(relay.executable);
        let mut foreign = relay;
        foreign.domain.mount = file(999);
        assert_eq!(
            registered_principal(
                &mut fixture(&[root, foreign, caller]),
                &launch(root),
                &source
            ),
            None
        );
        // Every launch shares the session view's mount namespace: a relay in
        // another launch's control group is foreign all the same.
        let mut other_launch = relay;
        other_launch.domain.group = GroupIdentity::named("/launch-998");
        assert_eq!(
            registered_principal(
                &mut fixture(&[root, other_launch, caller]),
                &launch(root),
                &source
            ),
            None
        );
    }

    #[test]
    fn native_relay_can_authenticate_an_ephemeral_or_nested_caller_without_a_principal() {
        let root = process(10, 101);
        let relay = process(11, 303);
        let browser = process(12, 202);
        let source = PrincipalCaller {
            peer: relay.key,
            caller: browser.key,
            delegated: true,
            relay_executable: Some(relay.executable),
            active_desktop: false,
        };
        for caller in [
            browser,
            ProcessFacts {
                domain: ExecutionDomain {
                    mount: file(999),
                    ..browser.domain
                },
                ..browser
            },
            ProcessFacts {
                executable: FileIdentity::default(),
                domain: ExecutionDomain::default(),
                ..browser
            },
        ] {
            let authenticated = authenticate_service_request(
                &mut fixture(&[root, relay, caller]),
                &launch(root),
                &source,
            )
            .unwrap();
            assert!(authenticated.authenticated_relay);
            assert_eq!(authenticated.principal, None);
        }
        let registered_caller = ProcessFacts {
            executable: root.executable,
            ..browser
        };
        let authenticated = authenticate_service_request(
            &mut fixture(&[root, relay, registered_caller]),
            &launch(root),
            &source,
        )
        .unwrap();
        assert!(authenticated.authenticated_relay);
        assert!(authenticated.principal.is_some());
    }

    #[test]
    fn direct_registered_caller_is_not_a_relay_and_legacy_or_fake_actors_are_unverified() {
        let root = process(10, 101);
        let relay = process(11, 303);
        let browser = process(12, 202);
        let authenticated =
            authenticate_service_request(&mut fixture(&[root]), &launch(root), &direct(root))
                .unwrap();
        assert!(authenticated.principal.is_some());
        assert!(!authenticated.authenticated_relay);
        let mut source = PrincipalCaller {
            peer: relay.key,
            caller: browser.key,
            delegated: true,
            relay_executable: None,
            active_desktop: false,
        };
        let authenticated = authenticate_service_request(
            &mut fixture(&[root, relay, browser]),
            &launch(root),
            &source,
        )
        .unwrap();
        assert!(!authenticated.authenticated_relay);
        assert_eq!(authenticated.principal, None);
        source.relay_executable = Some(file(999));
        assert!(
            !authenticate_service_request(
                &mut fixture(&[root, relay, browser]),
                &launch(root),
                &source
            )
            .unwrap()
            .authenticated_relay
        );
        source.relay_executable = Some(relay.executable);
        source.delegated = false;
        assert!(authenticate_service_request(
            &mut fixture(&[root, relay, browser]),
            &launch(root),
            &source
        )
        .is_none());
        source.delegated = true;
        let mut facts = fixture(&[root, relay, browser]);
        let mut reused = browser;
        reused.key.start_ticks += 1;
        facts.snapshots.insert(
            browser.key.pid,
            VecDeque::from([Some(browser), Some(reused)]),
        );
        assert!(authenticate_service_request(&mut facts, &launch(root), &source).is_none());
    }

    #[test]
    fn process_exit_pid_reuse_and_exec_domain_races_remove_the_principal() {
        let root = process(10, 101);
        let caller = process(11, 101);
        let mut changes = vec![None];
        let mut reused = caller;
        reused.key.start_ticks += 1;
        changes.push(Some(reused));
        let mut exec = caller;
        exec.executable = file(999);
        changes.push(Some(exec));
        let mut namespace = caller;
        namespace.domain.mount = file(999);
        changes.push(Some(namespace));
        for changed in changes {
            let mut facts = fixture(&[root, caller]);
            facts
                .snapshots
                .insert(caller.key.pid, VecDeque::from([Some(caller), changed]));
            assert_eq!(
                registered_principal(&mut facts, &launch(root), &direct(caller)),
                None
            );
        }
        let mut facts = fixture(&[root, caller]);
        facts.alive = false;
        assert_eq!(
            registered_principal(&mut facts, &launch(root), &direct(caller)),
            None
        );
    }

    #[test]
    fn unsupported_sandbox_never_inherits_registered_launch_permission() {
        let root = process(10, 101);
        let mut sandbox = process(11, 101);
        sandbox.domain.root = file(888);
        assert_eq!(
            registered_principal(
                &mut fixture(&[root, sandbox]),
                &launch(root),
                &direct(sandbox)
            ),
            None
        );
        sandbox = process(11, 101);
        sandbox.domain.user = file(888);
        assert_eq!(
            registered_principal(
                &mut fixture(&[root, sandbox]),
                &launch(root),
                &direct(sandbox)
            ),
            None
        );
        let mut moved_root = root;
        moved_root.domain = sandbox.domain;
        assert_eq!(
            registered_principal(
                &mut fixture(&[moved_root, sandbox]),
                &launch(root),
                &direct(sandbox)
            ),
            None,
            "moving the launch root as well cannot replace its retained domain"
        );
    }

    #[test]
    fn foreign_launch_delegation_is_still_rejected_by_existing_relay() {
        let identity = |serial| ApplicationConnectionIdentity {
            application_id: "terminal".into(),
            launch_pid: 10,
            instance: DesktopApplicationInstance::Launch { serial },
            launch_context: 0,
            clipboard_without_focus: false,
            desktop_tools: false,
        };
        assert_eq!(
            desktop_service_identity(11, Some(12), Some(identity(1)), Some(identity(2)))
                .unwrap_err(),
            "delegated_origin_mismatch"
        );
    }

    #[test]
    fn only_the_original_daemon_child_can_define_a_relay_execution_domain() {
        let launcher = process(10, 101);
        let mut daemon = process(20, 202);
        daemon.parent = launcher.key.pid;
        daemon.group = daemon.key.pid;
        daemon.session = daemon.key.pid;
        assert!(original_service_domain(
            launcher,
            daemon,
            file(101),
            file(202)
        ));
        for field in 0..7 {
            let mut impostor = daemon;
            match field {
                0 => impostor.parent = 999,
                1 => impostor.group = launcher.group,
                2 => impostor.session = launcher.session,
                3 => impostor.executable = file(303),
                4 => impostor.uid += 1,
                5 => impostor.domain.mount = file(404),
                _ => impostor.domain.user = file(405),
            }
            assert!(!original_service_domain(
                launcher,
                impostor,
                file(101),
                file(202)
            ));
        }
        let mut different_launcher = launcher;
        different_launcher.executable = file(909);
        assert!(!original_service_domain(
            different_launcher,
            daemon,
            file(101),
            file(202)
        ));
    }

    #[test]
    fn app_started_same_image_helper_cannot_join_the_retained_daemon_session() {
        let launcher = process(10, 101);
        let mut daemon = process(20, 202);
        daemon.parent = launcher.key.pid;
        daemon.group = daemon.key.pid;
        daemon.session = daemon.key.pid;
        let owner = DesktopApplicationInstance::Launch { serial: 7 };
        let image = File::open("/proc/self/exe").unwrap();
        let process = seeddesk_wait::Process::pin(std::process::id())
            .unwrap()
            .unwrap();
        let mut cache = ServicePrincipalRelays::default();
        assert!(cache.service_domain(owner, launcher, launcher).is_none());
        cache.domains.insert(
            launcher.key,
            ApprovedServiceDomain {
                owner,
                launcher,
                daemon,
                _launcher_image: image.try_clone().unwrap().into(),
                _daemon_image: image.into(),
                launcher_process: process.as_fd().try_clone_to_owned().unwrap(),
                daemon_process: process.as_fd().try_clone_to_owned().unwrap(),
                endpoint: None,
            },
        );
        // The exact declared launcher remains outside its daemon's separate
        // session. No process resembling it may inherit this exception.
        assert!(cache.service_domain(owner, launcher, launcher).is_some());
        for field in 0..8 {
            let mut impostor = launcher;
            match field {
                0 => impostor.key.pid += 1,
                1 => impostor.key.start_ticks += 1,
                2 => impostor.executable = file(999),
                3 => impostor.domain.mount = file(999),
                4 => impostor.uid += 1,
                5 => impostor.parent += 1,
                6 => impostor.group += 1,
                _ => impostor.session += 1,
            }
            assert!(cache.service_domain(owner, launcher, impostor).is_none());
            assert!(cache.service_domain(owner, impostor, impostor).is_none());
        }
        let mut genuine = process_facts_for_relay(30, 303, daemon);
        assert!(cache.service_domain(owner, launcher, genuine).is_some());
        // An application may execute the exact accepted helper with a custom
        // loader environment. It remains outside the original daemon session.
        let mut app_started = genuine;
        app_started.group = launcher.group;
        app_started.session = launcher.session;
        assert!(cache.service_domain(owner, launcher, app_started).is_none());
        app_started.session = daemon.session;
        assert!(cache.service_domain(owner, launcher, app_started).is_none());
        genuine.session += 1;
        assert!(cache.service_domain(owner, launcher, genuine).is_none());
        let mut reused_launcher = launcher;
        reused_launcher.key.start_ticks += 1;
        assert!(cache
            .service_domain(owner, reused_launcher, app_started)
            .is_none());
        let foreign = DesktopApplicationInstance::Launch { serial: 8 };
        assert!(cache
            .service_domain(foreign, launcher, app_started)
            .is_none());
        cache.prune();
        let genuine = process_facts_for_relay(30, 303, daemon);
        assert!(
            cache.service_domain(owner, launcher, genuine).is_some(),
            "accepted replacement and refusal change no retained native provenance"
        );
    }

    #[test]
    fn dead_original_bus_is_a_retained_refusal_until_its_launcher_exits() {
        let launcher = process(10, 101);
        let mut daemon = process(20, 202);
        daemon.parent = launcher.key.pid;
        daemon.group = daemon.key.pid;
        daemon.session = daemon.key.pid;
        let owner = DesktopApplicationInstance::Launch { serial: 7 };
        let image = File::open("/proc/self/exe").unwrap();
        let live = seeddesk_wait::Process::pin(std::process::id())
            .unwrap()
            .unwrap();
        let mut cache = ServicePrincipalRelays::default();
        cache.domains.insert(
            launcher.key,
            ApprovedServiceDomain {
                owner,
                launcher,
                daemon,
                _launcher_image: image.try_clone().unwrap().into(),
                _daemon_image: image.into(),
                launcher_process: live.as_fd().try_clone_to_owned().unwrap(),
                daemon_process: live.as_fd().try_clone_to_owned().unwrap(),
                endpoint: None,
            },
        );
        assert!(cache.service_domain(owner, launcher, launcher).is_some());
        // Supply a deterministically ready descriptor at the pidfd-readiness
        // boundary. Production entries contain only kernel-pinned processes.
        let (ended, peer) = UnixStream::pair().unwrap();
        crate::socket_end::end_socket(&peer);
        let ended: OwnedFd = ended.into();
        assert!(!process_handle_alive(&ended));
        cache.domains.get_mut(&launcher.key).unwrap().daemon_process = ended.try_clone().unwrap();
        cache.prune();
        assert!(cache.domains.contains_key(&launcher.key));
        assert!(cache.service_domain(owner, launcher, launcher).is_none());
        let helper = process_facts_for_relay(30, 303, daemon);
        assert!(cache.service_domain(owner, launcher, helper).is_none());
        // The closed original bus never frees a slot for another daemon of
        // this launch. Once the launcher ends, its whole proof may retire.
        cache
            .domains
            .get_mut(&launcher.key)
            .unwrap()
            .launcher_process = ended;
        cache.prune();
        assert!(cache.domains.is_empty());
    }

    fn process_facts_for_relay(pid: u32, executable: u64, daemon: ProcessFacts) -> ProcessFacts {
        ProcessFacts {
            group: daemon.group,
            session: daemon.session,
            ..process(pid, executable)
        }
    }

    #[test]
    fn absent_principal_preserves_the_exact_existing_runtime_owner() {
        let root = process(10, 101);
        let descendant = process(11, 202);
        let runtime = ApplicationConnectionIdentity {
            application_id: "terminal".into(),
            launch_pid: 10,
            instance: DesktopApplicationInstance::Launch { serial: 42 },
            launch_context: 73,
            clipboard_without_focus: false,
            desktop_tools: false,
        };
        let admitted = desktop_service_identity(11, None, Some(runtime.clone()), None).unwrap();
        assert_eq!(
            registered_principal(
                &mut fixture(&[root, descendant]),
                &launch(root),
                &direct(descendant)
            ),
            None
        );
        assert_eq!(admitted, runtime);
    }

    #[test]
    fn dormant_helper_observation_uses_retained_image_after_registry_replacement() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("accepted-helper");
        seeddesk_atomic_file::write(&path, b"accepted launch image").unwrap();
        let retained = File::open(&path).unwrap();
        let accepted = FileIdentity::of(&retained.metadata().unwrap());
        let root = process(10, 101);
        let mut old_helper = process(11, 202);
        old_helper.executable = accepted;
        // No helper was registered before the old image retired. A new helper
        // process can still be observed against the original retained image.
        fs::remove_file(&path).unwrap();
        seeddesk_atomic_file::write(&path, b"replacement worker image").unwrap();
        let replacement = FileIdentity::of(&fs::metadata(&path).unwrap());
        assert_ne!(accepted, replacement);
        assert!(relay_image_matches(
            &mut fixture(&[root, old_helper]),
            root,
            old_helper,
            accepted
        ));
        assert!(!relay_image_matches(
            &mut fixture(&[root, old_helper]),
            root,
            old_helper,
            replacement
        ));
        let substituted = ProcessFacts {
            executable: replacement,
            ..old_helper
        };
        assert!(!relay_image_matches(
            &mut fixture(&[root, substituted]),
            root,
            substituted,
            accepted
        ));
        let mut changed = fixture(&[root, old_helper]);
        changed
            .snapshots
            .get_mut(&old_helper.key.pid)
            .unwrap()
            .push_front(Some(substituted));
        assert!(!relay_image_matches(
            &mut changed,
            root,
            old_helper,
            accepted
        ));
        let mut ended = fixture(&[root, old_helper]);
        ended.alive = false;
        assert!(!relay_image_matches(&mut ended, root, old_helper, accepted));
    }

    #[test]
    fn retained_helper_identity_survives_reparenting_image_replacement_and_refusal() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("approved-image");
        seeddesk_atomic_file::write(&path, b"old approved image").unwrap();
        let image = File::open(&path).unwrap();
        let mut helper = process(std::process::id(), 1);
        helper.parent = 43;
        helper.key.start_ticks = process_start_ticks(helper.key.pid).unwrap();
        helper.executable = FileIdentity::of(&image.metadata().unwrap());
        let owner = DesktopApplicationInstance::Launch { serial: 1 };
        let process = seeddesk_wait::Process::pin(helper.key.pid)
            .unwrap()
            .unwrap();
        let mut cache = ServicePrincipalRelays::default();
        assert_eq!(cache.verified(owner, helper), None);
        assert!(cache.remember(
            owner,
            helper,
            image.into(),
            process.as_fd().try_clone_to_owned().unwrap()
        ));
        // Registration precedes RequestName, so an activation babysitter may
        // still parent the helper. Its exit must not revoke this exact process.
        helper.parent = 1;
        assert_eq!(cache.verified(owner, helper), Some(helper.executable));
        for changed in [
            ProcessFacts {
                uid: helper.uid + 1,
                ..helper
            },
            ProcessFacts {
                group: helper.group + 1,
                ..helper
            },
            ProcessFacts {
                session: helper.session + 1,
                ..helper
            },
        ] {
            assert_eq!(cache.verified(owner, changed), None);
        }
        // An accepted replacement can retire the old file. The exact live
        // helper's lease remains valid independently from the current image.
        fs::remove_file(&path).unwrap();
        seeddesk_atomic_file::write(&path, b"new approved image").unwrap();
        cache.prune();
        assert_eq!(cache.verified(owner, helper), Some(helper.executable));
        // A rejected candidate changes no provenance, either.
        let rejected = FileIdentity::of(&fs::metadata(&path).unwrap());
        let mut unknown = helper;
        unknown.executable = rejected;
        assert_eq!(cache.verified(owner, unknown), None);
        assert_eq!(cache.verified(owner, helper), Some(helper.executable));
        let mut reused = helper;
        reused.key.start_ticks += 1;
        assert_eq!(cache.verified(owner, reused), None);
        assert_eq!(
            cache.verified(DesktopApplicationInstance::Launch { serial: 2 }, helper),
            None
        );
        let mut other_domain = helper;
        other_domain.domain.mount = file(999);
        assert_eq!(cache.verified(owner, other_domain), None);
    }

    #[test]
    fn observe_reads_exe_and_root_through_non_sync_statx() {
        use std::cell::RefCell;

        let pid = std::process::id();
        let start_ticks = process_start_ticks(pid).unwrap();
        let real_exe = FileIdentity::of(&fs::metadata("/proc/self/exe").unwrap());
        let real_root = FileIdentity::of(&fs::metadata("/proc/self/root").unwrap());
        let handle = seeddesk_wait::Process::pin(pid)
            .unwrap()
            .unwrap()
            .as_fd()
            .try_clone_to_owned()
            .unwrap();
        let mut proc_facts = ProcFacts {
            handles: vec![handle],
            protected_domains: Vec::new(),
        };
        let asked = RefCell::new(Vec::new());
        let observed = proc_facts
            .observe_with(ProcessKey { pid, start_ticks }, &|fd, path, flags, mask| {
                asked.borrow_mut().push((path.to_path_buf(), flags, mask));
                let mut answer = kernel_statx(fd, path, flags, mask)?;
                answer.stx_ino = answer.stx_ino.wrapping_add(1);
                Ok(answer)
            })
            .expect("current process is observed");
        let asked = asked.into_inner();
        assert_eq!(
            asked,
            vec![
                (
                    PathBuf::from(format!("/proc/{pid}/exe")),
                    AtFlags::STATX_DONT_SYNC | AtFlags::NO_AUTOMOUNT,
                    IDENTITY_STATX_MASK,
                ),
                (
                    PathBuf::from(format!("/proc/{pid}/root")),
                    AtFlags::STATX_DONT_SYNC | AtFlags::NO_AUTOMOUNT,
                    IDENTITY_STATX_MASK,
                ),
            ]
        );
        assert_eq!(observed.executable.device, real_exe.device);
        assert_eq!(observed.executable.inode, real_exe.inode.wrapping_add(1));
        assert_eq!(observed.domain.root.device, real_root.device);
        assert_eq!(observed.domain.root.inode, real_root.inode.wrapping_add(1));
    }

    #[test]
    fn cached_statx_sets_dont_sync_and_rejects_incomplete_or_zero_answers() {
        use std::cell::RefCell;

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("sample");
        seeddesk_atomic_file::write(&path, b"content").unwrap();
        let file = File::open(&path).unwrap();

        let calls = RefCell::new(Vec::new());
        let record = |fd: BorrowedFd<'_>, path: &Path, flags: AtFlags, mask: StatxFlags| {
            calls.borrow_mut().push((path.to_path_buf(), flags, mask));
            kernel_statx(fd, path, flags, mask)
        };
        cached_identity_path_with(&path, &record).unwrap();
        cached_identity_fd_with(&file, &record).unwrap();
        let calls = calls.into_inner();
        assert_eq!(calls.len(), 2);
        assert!(calls[0].1.contains(AtFlags::STATX_DONT_SYNC));
        assert!(calls[0].1.contains(AtFlags::NO_AUTOMOUNT));
        assert_eq!(calls[0].2, StatxFlags::TYPE | StatxFlags::INO);
        assert!(calls[1].1.contains(AtFlags::STATX_DONT_SYNC));
        assert!(calls[1].1.contains(AtFlags::EMPTY_PATH));
        assert_eq!(calls[1].2, StatxFlags::TYPE | StatxFlags::INO);

        for bit in [StatxFlags::TYPE, StatxFlags::INO] {
            let stripped = |fd: BorrowedFd<'_>, path: &Path, flags: AtFlags, mask: StatxFlags| {
                let mut answer = kernel_statx(fd, path, flags, mask)?;
                answer.stx_mask &= !bit.bits();
                Ok(answer)
            };
            assert!(cached_identity_path_with(&path, &stripped).is_err());
            assert!(cached_identity_fd_with(&file, &stripped).is_err());
        }

        // Zero device or zero inode is rejected instead of returning a default identity.
        assert!(cached_identity_fd_with(&file, &|fd, path, flags, mask| {
            let mut answer = kernel_statx(fd, path, flags, mask)?;
            answer.stx_ino = 0;
            Ok(answer)
        })
        .is_err());
        assert!(cached_identity_fd_with(&file, &|fd, path, flags, mask| {
            let mut answer = kernel_statx(fd, path, flags, mask)?;
            answer.stx_dev_major = 0;
            answer.stx_dev_minor = 0;
            Ok(answer)
        })
        .is_err());
    }

    #[test]
    fn cached_statx_matches_plain_stat_and_distinguishes_type_and_absence() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("sample");
        seeddesk_atomic_file::write(&path, b"content").unwrap();
        let file = File::open(&path).unwrap();

        let exe_plain = FileIdentity::of(&fs::metadata("/proc/self/exe").unwrap());
        let root_plain = FileIdentity::of(&fs::metadata("/proc/self/root").unwrap());
        let file_plain = FileIdentity::of(&fs::metadata(&path).unwrap());

        assert_eq!(
            cached_identity_path_with(Path::new("/proc/self/exe"), &kernel_statx).unwrap(),
            (exe_plain, true)
        );
        assert_eq!(
            cached_identity_path_with(Path::new("/proc/self/root"), &kernel_statx).unwrap(),
            (root_plain, false)
        );
        assert_eq!(cached_identity_fd(&file).unwrap(), (file_plain, true));
        assert!(
            cached_identity_path_with(&directory.path().join("missing"), &kernel_statx).is_err()
        );
    }

    #[test]
    fn pinned_caller_program_uses_o_path_and_survives_unlink() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("caller-bin");
        seeddesk_atomic_file::write(&path, b"binary").unwrap();
        let pinned = open_path_descriptor(&path).unwrap();
        let flags = rustix::fs::fcntl_getfl(&pinned).unwrap();
        assert!(flags.contains(OFlags::PATH));

        let before = cached_identity_fd(&pinned).unwrap();
        assert!(before.1);

        fs::remove_file(&path).unwrap();
        let cloned = pinned.try_clone().unwrap();
        assert_eq!(cached_identity_fd(&pinned).unwrap(), before);
        assert_eq!(cached_identity_fd(&cloned).unwrap(), before);
    }
}
