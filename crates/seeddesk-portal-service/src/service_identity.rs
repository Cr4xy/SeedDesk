//! Native authentication of a private bus before trusting its caller facts.
//!
//! A successful D-Bus handshake authenticates this client to a server, not
//! that server to this client. A same-user server can otherwise invent sender
//! PIDs. Only a pinned, protected system daemon in this helper's execution
//! domain is allowed to attest a process behind an authority-bearing call.

use crate::dbus::Connection;
use anyhow::{ensure, Context, Result};
use std::{
    fs::{self, File, OpenOptions},
    os::{
        fd::OwnedFd,
        unix::fs::{MetadataExt, OpenOptionsExt},
    },
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Object {
    device: u64,
    inode: u64,
}

impl Object {
    fn of(metadata: &fs::Metadata) -> Self {
        Self {
            device: metadata.dev(),
            inode: metadata.ino(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Domain {
    root: Object,
    mount: Object,
    user: Object,
    pid: Object,
    session: i32,
    group: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Snapshot {
    pid: u32,
    start_ticks: u64,
    uid: u32,
    executable: Object,
    domain: Domain,
}

impl Snapshot {
    fn read(pid: u32) -> Result<Self> {
        let numeric = i32::try_from(pid).context("invalid bus process identifier")?;
        ensure!(numeric > 0, "invalid bus process identifier");
        let read_birth = || -> Result<u64> {
            let stat = fs::read_to_string(format!("/proc/{pid}/stat"))?;
            let state = stat
                .rsplit_once(')')
                .and_then(|(_, tail)| tail.split_whitespace().next());
            ensure!(
                state.is_some_and(|state| !matches!(state, "Z" | "X" | "x")),
                "bus process ended"
            );
            let birth = seeddesk_core::session_control::process_start_ticks(&stat)?;
            ensure!(birth != 0, "bus process has no birth identity");
            Ok(birth)
        };
        let start_ticks = read_birth()?;
        let object = |suffix: &str| -> Result<Object> {
            Ok(Object::of(&fs::metadata(format!("/proc/{pid}/{suffix}"))?))
        };
        // SAFETY: these queries read kernel metadata for a positive PID and
        // cannot change its session or process group.
        let session = unsafe { libc::getsid(numeric) };
        let group = unsafe { libc::getpgid(numeric) };
        ensure!(
            session > 0 && group > 0,
            "bus process has no execution domain"
        );
        let snapshot = Self {
            pid,
            start_ticks,
            uid: fs::metadata(format!("/proc/{pid}"))?.uid(),
            executable: object("exe")?,
            domain: Domain {
                root: object("root")?,
                mount: object("ns/mnt")?,
                user: object("ns/user")?,
                pid: object("ns/pid")?,
                session,
                group,
            },
        };
        ensure!(
            read_birth()? == start_ticks,
            "bus process changed while being authenticated"
        );
        Ok(snapshot)
    }
}

fn authenticate_facts(
    peer: Snapshot,
    helper: Snapshot,
    protected_image: Object,
    alive: bool,
) -> Result<()> {
    ensure!(alive, "bus process ended");
    ensure!(
        peer.executable == protected_image,
        "bus peer is not the protected system daemon"
    );
    ensure!(
        peer.uid == helper.uid && peer.domain == helper.domain,
        "bus peer is outside this helper's execution domain"
    );
    Ok(())
}

fn revalidate_facts(
    expected_peer: Snapshot,
    expected_helper: Snapshot,
    peer: Snapshot,
    helper: Snapshot,
    image: Object,
    alive: bool,
) -> Result<()> {
    ensure!(
        peer == expected_peer && helper == expected_helper,
        "message bus execution identity changed"
    );
    authenticate_facts(peer, helper, image, alive)
}

fn alive(handle: &OwnedFd) -> Result<bool> {
    Ok(!seeddesk_wait::ready(
        handle,
        seeddesk_wait::Interest::Readable,
        &seeddesk_wait::Now,
    )?)
}

/// Authenticated daemon proof; keep for the connection's lifetime and revalidate before and after
/// each authority-bearing identity lookup.
/// Never use a daemon-reported PID to identify the daemon itself.
pub struct AuthenticatedBusPeer {
    peer: Snapshot,
    helper: Snapshot,
    process: OwnedFd,
    executable: File,
}

impl AuthenticatedBusPeer {
    pub fn authenticate(connection: &Connection) -> Result<Self> {
        let (pid, process) = connection
            .peer_process()
            .context("pin the message bus's actual kernel peer")?;
        let proof = Self::authenticate_peer(pid, process)?;
        proof.revalidate(connection)?;
        Ok(proof)
    }

    fn authenticate_peer(pid: u32, process: OwnedFd) -> Result<Self> {
        ensure!(alive(&process)?, "message bus process ended");
        let peer = Snapshot::read(pid)?;
        let helper = Snapshot::read(std::process::id())?;
        let installed = seeddesk_core::system_executables::resolved_system_executable(
            "/usr/bin/dbus-daemon",
            "private message bus daemon",
        )?;
        let protected = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW)
            .open(installed)?;
        let protected_metadata = protected.metadata()?;
        ensure!(
            protected_metadata.is_file(),
            "protected message bus image is not a regular file"
        );
        authenticate_facts(
            peer,
            helper,
            Object::of(&protected_metadata),
            alive(&process)?,
        )?;
        let executable = File::open(format!("/proc/{pid}/exe"))?;
        ensure!(
            executable.metadata()?.is_file()
                && Object::of(&executable.metadata()?) == peer.executable,
            "message bus executable changed during authentication"
        );
        let proof = Self {
            peer,
            helper,
            process,
            executable,
        };
        proof.revalidate_kernel()?;
        Ok(proof)
    }

    /// Both service and identity-query connections must be authenticated and
    /// reach this same exact daemon; unique sender names repeat on other buses.
    pub fn same_process(&self, other: &Self) -> bool {
        self.peer == other.peer
    }

    pub fn revalidate(&self, connection: &Connection) -> Result<()> {
        let (pid, current_handle) = connection
            .peer_process()
            .context("revalidate the message bus's kernel peer")?;
        ensure!(
            pid == self.peer.pid && alive(&self.process)? && alive(&current_handle)?,
            "message bus peer ended or changed"
        );
        let peer = Snapshot::read(pid)?;
        let helper = Snapshot::read(std::process::id())?;
        revalidate_facts(
            self.peer,
            self.helper,
            peer,
            helper,
            Object::of(&self.executable.metadata()?),
            alive(&self.process)? && alive(&current_handle)?,
        )
    }

    fn revalidate_kernel(&self) -> Result<()> {
        revalidate_facts(
            self.peer,
            self.helper,
            Snapshot::read(self.peer.pid)?,
            Snapshot::read(std::process::id())?,
            Object::of(&self.executable.metadata()?),
            alive(&self.process)?,
        )
    }
}

/// A dispatch-time receipt from the original socket. Capturing it reads only
/// kernel socket credentials; it grants no authority before worker validation.
pub struct PendingCaller {
    sender: String,
    bus_pid: u32,
    bus_handle: OwnedFd,
}

impl PendingCaller {
    pub fn capture(service: &Connection, call: &crate::dbus::Message) -> Result<Self> {
        let sender = call
            .sender
            .as_deref()
            .filter(|sender| sender.starts_with(':'))
            .context("the portal call has no original unique sender")?;
        let (bus_pid, bus_handle) = service.peer_process()?;
        Ok(Self {
            sender: sender.to_owned(),
            bus_pid,
            bus_handle,
        })
    }

    pub fn unique_sender(&self) -> &str {
        &self.sender
    }

    pub fn authenticate(&self, query: &mut Connection) -> Result<AuthenticatedCaller> {
        let service_peer =
            AuthenticatedBusPeer::authenticate_peer(self.bus_pid, self.bus_handle.try_clone()?)?;
        AuthenticatedCaller::authenticate(service_peer, query, &self.sender)
    }
}

/// The original unique sender on an authenticated private daemon, validated
/// off the dispatch thread. No public constructor accepts a caller PID.
pub struct AuthenticatedCaller {
    sender: String,
    process: seeddesk_core::service_principal::DelegatedProcessIdentity,
    handle: seeddesk_wait::Process,
    bus: AuthenticatedBusPeer,
}

impl AuthenticatedCaller {
    fn authenticate(
        service_peer: AuthenticatedBusPeer,
        query: &mut Connection,
        sender: &str,
    ) -> Result<Self> {
        let query_peer = AuthenticatedBusPeer::authenticate(query)?;
        ensure!(
            service_peer.same_process(&query_peer),
            "the portal connections address different buses"
        );
        let pid = crate::dbus_endpoint::query_sender_pid(query, sender)?;
        let handle = seeddesk_wait::Process::pin(pid)?.context("the portal caller ended")?;
        let process = seeddesk_core::process_facts::reference(
            &std::path::PathBuf::from(format!("/proc/{pid}")),
            pid,
        )?
        .context("the portal caller ended")?;
        ensure!(
            crate::dbus_endpoint::query_sender_pid(query, sender)? == pid,
            "the original portal sender changed"
        );
        query_peer.revalidate(query)?;
        service_peer.revalidate_kernel()?;
        let caller = Self {
            sender: sender.to_owned(),
            process: seeddesk_core::service_principal::DelegatedProcessIdentity {
                pid,
                start_ticks: process.start_ticks,
            },
            handle,
            bus: service_peer,
        };
        caller.revalidate()?;
        Ok(caller)
    }

    pub fn unique_sender(&self) -> &str {
        &self.sender
    }
    pub fn process(&self) -> seeddesk_core::service_principal::DelegatedProcessIdentity {
        self.process
    }

    /// Describes the exact already authenticated private daemon. This fact is
    /// useful for binding a retained operation; it is not a bearer credential.
    pub fn bus_process(&self) -> seeddesk_core::service_principal::DelegatedProcessIdentity {
        seeddesk_core::service_principal::DelegatedProcessIdentity {
            pid: self.bus.peer.pid,
            start_ticks: self.bus.peer.start_ticks,
        }
    }

    pub fn revalidate(&self) -> Result<()> {
        self.bus.revalidate_kernel()?;
        ensure!(!self.handle.ended()?, "the portal caller ended");
        let actual = seeddesk_core::process_facts::reference(
            &std::path::PathBuf::from(format!("/proc/{}", self.process.pid)),
            self.process.pid,
        )?;
        ensure!(
            actual.is_some_and(|process| process.start_ticks == self.process.start_ticks),
            "the portal caller changed"
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn object(inode: u64) -> Object {
        Object { device: 1, inode }
    }
    fn snapshot(pid: u32, executable: u64) -> Snapshot {
        Snapshot {
            pid,
            start_ticks: 100,
            uid: 1000,
            executable: object(executable),
            domain: Domain {
                root: object(1),
                mount: object(2),
                user: object(3),
                pid: object(4),
                session: 5,
                group: 6,
            },
        }
    }

    #[test]
    fn only_protected_daemon_in_helpers_exact_domain_may_attest_callers() {
        let helper = snapshot(10, 10);
        let peer = snapshot(11, 20);
        assert!(authenticate_facts(peer, helper, object(20), true).is_ok());
        assert!(
            authenticate_facts(peer, helper, object(99), true).is_err(),
            "same-UID fake server cannot attest callers"
        );
        assert!(authenticate_facts(peer, helper, object(20), false).is_err());
        let mut foreign = peer;
        foreign.uid += 1;
        assert!(authenticate_facts(foreign, helper, object(20), true).is_err());
        for field in 0..6 {
            let mut foreign = peer;
            match field {
                0 => foreign.domain.root = object(99),
                1 => foreign.domain.mount = object(99),
                2 => foreign.domain.user = object(99),
                3 => foreign.domain.pid = object(99),
                4 => foreign.domain.session += 1,
                _ => foreign.domain.group += 1,
            }
            assert!(authenticate_facts(foreign, helper, object(20), true).is_err());
        }
    }

    #[test]
    fn peer_revalidation_distinguishes_pid_reuse_and_a_second_genuine_bus() {
        let original = snapshot(11, 20);
        let helper = snapshot(10, 10);
        assert!(revalidate_facts(original, helper, original, helper, object(20), true).is_ok());
        let mut replacement = original;
        replacement.start_ticks += 1;
        assert!(revalidate_facts(original, helper, replacement, helper, object(20), true).is_err());
        replacement = original;
        replacement.pid += 1;
        assert!(revalidate_facts(original, helper, replacement, helper, object(20), true).is_err());
        replacement = original;
        replacement.executable = object(99);
        assert!(revalidate_facts(original, helper, replacement, helper, object(20), true).is_err());
        let mut moved_helper = helper;
        moved_helper.domain.mount = object(99);
        assert!(
            revalidate_facts(original, helper, original, moved_helper, object(20), true).is_err()
        );
        assert!(revalidate_facts(original, helper, original, helper, object(20), false).is_err());
    }

    #[test]
    fn a_same_uid_socket_server_cannot_claim_to_be_the_bus_daemon() {
        let (client, _fake_bus) = std::os::unix::net::UnixStream::pair().unwrap();
        let connection = Connection::from_peer(client).unwrap();
        assert!(AuthenticatedBusPeer::authenticate(&connection).is_err());
    }
}
