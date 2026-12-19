//! Event-driven private-bus discovery, independent of any application domain.
//!
//! A socket path is a rendezvous, never an identity. Consumers retain the
//! device/inode, daemon GUID, unique owner and host process birth together.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    os::unix::fs::{FileTypeExt, MetadataExt},
    path::{Path, PathBuf},
};
#[cfg(test)]
use std::{
    ffi::{CString, OsString},
    fs::OpenOptions,
    io,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
        unix::{
            ffi::{OsStrExt, OsStringExt},
            fs::OpenOptionsExt,
        },
    },
};

use anyhow::{bail, Context, Result};
use seeddesk_core::{
    dbus::{Connection, Message, MessageKind, Value, BUS_INTERFACE, BUS_PATH, BUS_SERVICE},
    socket_end::EndOnDrop,
};

/// Owned on the very connection which advertises proxy names. It distinguishes
/// a relay from an application; it grants no authority over either process.
#[cfg(test)]
pub const RELAY_SERVICE: &str = "org.seeddesk.ApplicationCooperation";
pub type Bus = EndOnDrop<Connection>;

#[cfg(test)]
pub fn open(socket: &Path, uid: u32) -> Result<Bus> {
    Ok(EndOnDrop::new(Connection::open(socket, uid)?))
}

pub fn call(bus: &mut Connection, member: &str, body: Vec<Value>) -> Result<Message> {
    crate::bus_call(bus, member, body)
}

pub fn subscribe(bus: &mut Connection) -> Result<()> {
    call(bus, "AddMatch", vec![Value::Str(format!(
        "type='signal',sender='{BUS_SERVICE}',path='{BUS_PATH}',interface='{BUS_INTERFACE}',member='NameOwnerChanged'"
    ))])?;
    Ok(())
}

pub fn owner(bus: &mut Connection, service: &str) -> Result<Option<String>> {
    let has_owner = call(bus, "NameHasOwner", vec![Value::Str(service.to_owned())])?;
    match has_owner.body.as_slice() {
        [Value::Bool(false)] => return Ok(None),
        [Value::Bool(true)] => {}
        _ => bail!("the cooperation bus returned an invalid ownership answer"),
    }
    // A disappearing owner is a normal event; its subscribed change remains
    // deferred in the connection for the next discovery turn.
    let reply = match call(bus, "GetNameOwner", vec![Value::Str(service.to_owned())]) {
        Ok(reply) => reply,
        Err(_) if !bus.is_closed() => return Ok(None),
        Err(error) => return Err(error),
    };
    match reply.body.as_slice() {
        [Value::Str(name)] if name.starts_with(':') => Ok(Some(name.clone())),
        _ => bail!("the cooperation bus returned an invalid unique owner"),
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct SocketIdentity {
    pub path: PathBuf,
    pub device: u64,
    pub inode: u64,
}

impl SocketIdentity {
    pub fn read(path: &Path) -> Result<Self> {
        let metadata = fs::symlink_metadata(path)?;
        if !metadata.file_type().is_socket() {
            bail!("a cooperation rendezvous is not a Unix socket");
        }
        Ok(Self {
            path: path.to_owned(),
            device: metadata.dev(),
            inode: metadata.ino(),
        })
    }

    pub fn is_current(&self) -> bool {
        Self::read(&self.path).is_ok_and(|now| now == *self)
    }

    /// A native owner transition is a discovery hint, not an ownership
    /// record. Touch the pinned socket inode through O_PATH: replacing its
    /// name can neither redirect the touch nor make us follow a symlink.
    #[cfg(test)]
    pub fn publish_hint(&self) -> Result<()> {
        if !self.is_current() {
            bail!("the cooperation publication socket changed");
        }
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_PATH | libc::O_CLOEXEC | libc::O_NOFOLLOW)
            .open(&self.path)?;
        let metadata = file.metadata()?;
        if !metadata.file_type().is_socket()
            || metadata.dev() != self.device
            || metadata.ino() != self.inode
        {
            bail!("the cooperation publication no longer names its pinned socket");
        }
        // SAFETY: file owns the pinned O_PATH descriptor, the empty name is
        // terminated, and null times asks the kernel to announce an attribute
        // change. AT_EMPTY_PATH operates on that descriptor, never its path.
        // Supported since Linux 5.8 (fs/utimes.c); both declared guest
        // recipes' packaged kernels exceed that minimum. Failure is explicit.
        let result = unsafe {
            libc::utimensat(
                file.as_raw_fd(),
                c"".as_ptr(),
                std::ptr::null(),
                libc::AT_EMPTY_PATH | libc::AT_SYMLINK_NOFOLLOW,
            )
        };
        if result < 0 {
            return Err(io::Error::last_os_error().into());
        }
        if !self.is_current() {
            bail!("the cooperation publication socket was replaced");
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct PeerIdentity {
    pub socket: SocketIdentity,
    pub guid: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProcessBirth {
    pub pid: u32,
    pub start_ticks: u64,
}

impl ProcessBirth {
    pub fn read(pid: u32) -> Result<Self> {
        Self::parse(pid, &fs::read(format!("/proc/{pid}/stat"))?)
    }

    pub fn parse(pid: u32, stat: &[u8]) -> Result<Self> {
        let text = std::str::from_utf8(stat)?;
        let (head, tail) = text
            .rsplit_once(')')
            .context("the cooperation process has no stat fields")?;
        if head
            .split_whitespace()
            .next()
            .and_then(|value| value.parse::<u32>().ok())
            != Some(pid)
        {
            bail!("the cooperation process and proc use different PID namespaces");
        }
        let start_ticks = tail
            .split_whitespace()
            .nth(19)
            .context("the cooperation process has no birth")?
            .parse()?;
        Ok(Self { pid, start_ticks })
    }

    pub fn is_current(self) -> bool {
        Self::read(self.pid).is_ok_and(|now| now == self)
    }
}

pub fn process(bus: &mut Connection, unique_name: &str) -> Result<ProcessBirth> {
    // Check the observer itself once per authenticated identity query: a bus
    // PID from a different namespace must never be interpreted as a host PID.
    let own_name = bus.unique_name.clone();
    let own_pid = connection_pid(bus, &own_name)?;
    if own_pid != std::process::id() {
        bail!("the cooperation bus and holder use different PID namespaces");
    }
    ProcessBirth::read(connection_pid(bus, unique_name)?)
}

fn connection_pid(bus: &mut Connection, name: &str) -> Result<u32> {
    call(
        bus,
        "GetConnectionUnixProcessID",
        vec![Value::Str(name.to_owned())],
    )?
    .body
    .first()
    .and_then(Value::as_i64)
    .and_then(|value| u32::try_from(value).ok())
    .context("the cooperation bus did not identify its connection")
}

pub fn guid(bus: &mut Connection) -> Result<String> {
    match call(bus, "GetId", vec![])?.body.as_slice() {
        [Value::Str(value)]
            if value.len() == 32 && value.bytes().all(|c| c.is_ascii_hexdigit()) =>
        {
            Ok(value.clone())
        }
        _ => bail!("the cooperation bus did not identify its daemon"),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Recipient {
    pub bus: PeerIdentity,
    pub service: String,
    pub owner: String,
    pub process: ProcessBirth,
}

impl Recipient {
    pub fn is_current(&self) -> bool {
        self.bus.socket.is_current() && self.process.is_current()
    }

    pub fn lost_by(&self, event: &OwnerEvent) -> bool {
        (event.name == self.owner && event.current.is_empty())
            || (event.name == self.service && event.current != self.owner)
    }

    #[cfg(test)]
    pub fn connect(&self, uid: u32) -> Result<Bus> {
        if !self.is_current() {
            bail!("the cooperation recipient ended");
        }
        let mut connection = open(&self.bus.socket.path, uid)?;
        subscribe(&mut connection)?;
        if guid(&mut connection)? != self.bus.guid
            || owner(&mut connection, &self.service)?.as_deref() != Some(&self.owner)
            || process(&mut connection, &self.owner)? != self.process
            || !self.is_current()
        {
            bail!("the cooperation recipient changed while connecting");
        }
        Ok(connection)
    }
}

/// These events intentionally carry no domain policy. A later controller may
/// consume them with its own declaration instead of sharing native routes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OwnerEvent {
    pub name: String,
    pub previous: String,
    pub current: String,
}

pub fn owner_event(message: &Message) -> Option<OwnerEvent> {
    if message.kind != MessageKind::Signal
        || message.sender.as_deref() != Some(BUS_SERVICE)
        || message.path.as_deref() != Some(BUS_PATH)
        || !message.is(BUS_INTERFACE, "NameOwnerChanged")
        || message.unix_fd_count() != 0
    {
        return None;
    }
    let [Value::Str(name), Value::Str(previous), Value::Str(current)] = message.body.as_slice()
    else {
        return None;
    };
    Some(OwnerEvent {
        name: name.clone(),
        previous: previous.clone(),
        current: current.clone(),
    })
}

/// A publication requirement is the consumer's policy. Without one this is
/// plain owner discovery; a native relay passes its enabled-holder marker.
#[cfg(test)]
pub fn eligible_owner(publication_required: bool, publisher: Option<&str>, owner: &str) -> bool {
    (!publication_required || publisher.is_some()) && publisher != Some(owner)
}

pub struct Peer {
    pub identity: PeerIdentity,
    pub connection: Bus,
    pub recipients: BTreeMap<String, Recipient>,
    pub services: BTreeSet<String>,
    #[cfg(test)]
    pub publication: Option<String>,
}

#[cfg(test)]
impl Peer {
    pub fn open(
        socket: SocketIdentity,
        services: BTreeSet<String>,
        uid: u32,
        publication: Option<String>,
    ) -> Result<Self> {
        // inotify CREATE observes bind, which precedes listen. This bounded
        // readiness wait retries this one socket, never rescans the directory.
        if !Connection::wait_until_listening(&socket.path) {
            bail!("a cooperation bus did not start listening");
        }
        let mut connection = open(&socket.path, uid)?;
        subscribe(&mut connection)?;
        let identity = PeerIdentity {
            guid: guid(&mut connection)?,
            socket,
        };
        let mut peer = Self {
            identity,
            connection,
            recipients: BTreeMap::new(),
            services,
            publication,
        };
        peer.refresh()?;
        Ok(peer)
    }

    pub fn refresh(&mut self) -> Result<()> {
        if !self.identity.socket.is_current() {
            bail!("the cooperation bus socket changed");
        }
        let relay = match &self.publication {
            Some(service) => match owner(&mut self.connection, service)? {
                Some(owner) => Some(owner),
                None => {
                    // Native cooperation is opt-in at both ends. A Separate
                    // launch publishes no marker, even if its application
                    // owns a declared name on its own private bus.
                    self.recipients.clear();
                    return Ok(());
                }
            },
            None => None,
        };
        let mut recipients = BTreeMap::new();
        for service in &self.services {
            let Some(owner_name) = owner(&mut self.connection, service)? else {
                continue;
            };
            if !eligible_owner(self.publication.is_some(), relay.as_deref(), &owner_name) {
                continue;
            }
            let Ok(birth) = process(&mut self.connection, &owner_name) else {
                continue;
            };
            if owner(&mut self.connection, service)?.as_deref() == Some(&owner_name)
                && birth.is_current()
            {
                recipients.insert(
                    service.clone(),
                    Recipient {
                        bus: self.identity.clone(),
                        service: service.clone(),
                        owner: owner_name,
                        process: birth,
                    },
                );
            }
        }
        self.recipients = recipients;
        Ok(())
    }

    /// The sole receive path shared by domain adapters. Preserve the original
    /// messages and descriptor tables while applying ownership fences first.
    pub fn messages(&mut self) -> Result<Vec<Message>> {
        let messages = self.connection.receive()?;
        let events = messages.iter().filter_map(owner_event).collect::<Vec<_>>();
        // Fence losses before querying any replacement. Unique names never
        // reappear within this GUID, even when a well-known name is replaced.
        for event in &events {
            self.recipients
                .retain(|_, recipient| !recipient.lost_by(event));
        }
        if events.iter().any(|event| {
            self.services.contains(&event.name) || self.publication.as_deref() == Some(&event.name)
        }) {
            self.refresh()?;
        }
        self.connection.flush()?;
        Ok(messages)
    }

    pub fn events(&mut self) -> Result<Vec<OwnerEvent>> {
        Ok(self.messages()?.iter().filter_map(owner_event).collect())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg(test)]
pub enum SocketEvent {
    Present(SocketIdentity),
    Removed(PathBuf),
    Resnapshot,
}

/// Watch before taking the snapshot. Ordinary changes name only the changed
/// entry; a fresh snapshot is needed only after a kernel queue overflow.
#[cfg(test)]
pub struct DirectoryWatch {
    descriptor: OwnedFd,
    directory: PathBuf,
    own_socket: PathBuf,
}

#[cfg(test)]
impl DirectoryWatch {
    pub fn new(directory: &Path, own_socket: &Path) -> Result<Self> {
        // SAFETY: returns an owned descriptor or -1 and reads no pointers.
        let raw = unsafe { libc::inotify_init1(libc::IN_CLOEXEC | libc::IN_NONBLOCK) };
        if raw < 0 {
            return Err(io::Error::last_os_error().into());
        }
        // SAFETY: raw is newly owned and checked above.
        let descriptor = unsafe { OwnedFd::from_raw_fd(raw) };
        let path = CString::new(directory.as_os_str().as_bytes())?;
        // SAFETY: path is terminated and descriptor remains owned.
        let watch = unsafe {
            libc::inotify_add_watch(
                raw,
                path.as_ptr(),
                libc::IN_CREATE
                    | libc::IN_DELETE
                    | libc::IN_MOVED_FROM
                    | libc::IN_MOVED_TO
                    | libc::IN_ATTRIB
                    | libc::IN_DELETE_SELF
                    | libc::IN_MOVE_SELF,
            )
        };
        if watch < 0 {
            return Err(io::Error::last_os_error().into());
        }
        Ok(Self {
            descriptor,
            directory: directory.to_owned(),
            own_socket: own_socket.to_owned(),
        })
    }

    pub fn fd(&self) -> RawFd {
        self.descriptor.as_raw_fd()
    }

    pub fn snapshot(&self) -> Result<Vec<SocketIdentity>> {
        let mut sockets = BTreeMap::new();
        for entry in fs::read_dir(&self.directory)? {
            let path = entry?.path();
            if path == self.own_socket {
                continue;
            }
            if let Ok(identity) = SocketIdentity::read(&path) {
                sockets.insert(path, identity);
            }
        }
        Ok(sockets.into_values().collect())
    }

    pub fn changes(&self) -> Result<Vec<SocketEvent>> {
        let mut events = Vec::new();
        let mut bytes = [0u8; 8192];
        loop {
            // SAFETY: bytes is writable for its full length.
            let count = unsafe { libc::read(self.fd(), bytes.as_mut_ptr().cast(), bytes.len()) };
            if count < 0 {
                let error = io::Error::last_os_error();
                match error.kind() {
                    io::ErrorKind::Interrupted => continue,
                    io::ErrorKind::WouldBlock => break,
                    _ => return Err(error.into()),
                }
            }
            if count == 0 {
                break;
            }
            let mut offset = 0;
            while offset + std::mem::size_of::<libc::inotify_event>() <= count as usize {
                // SAFETY: the complete fixed header is present; byte buffer
                // alignment need not match the kernel event's alignment.
                let event = unsafe {
                    bytes
                        .as_ptr()
                        .add(offset)
                        .cast::<libc::inotify_event>()
                        .read_unaligned()
                };
                let start = offset + std::mem::size_of::<libc::inotify_event>();
                let end = start
                    .checked_add(event.len as usize)
                    .context("a cooperation watch event overflowed")?;
                if end > count as usize {
                    bail!("a cooperation watch event was truncated");
                }
                if event.mask & libc::IN_Q_OVERFLOW != 0 {
                    events.push(SocketEvent::Resnapshot);
                } else if event.mask
                    & (libc::IN_DELETE_SELF | libc::IN_MOVE_SELF | libc::IN_IGNORED)
                    != 0
                {
                    bail!("the cooperation socket directory ended");
                } else if event.len != 0 && event.mask & libc::IN_ISDIR == 0 {
                    let name = &bytes[start..end];
                    let name = &name[..name
                        .iter()
                        .position(|byte| *byte == 0)
                        .unwrap_or(name.len())];
                    let path = self.directory.join(OsString::from_vec(name.to_vec()));
                    if path != self.own_socket {
                        events.push(match SocketIdentity::read(&path) {
                            Ok(identity) => SocketEvent::Present(identity),
                            Err(_) => SocketEvent::Removed(path),
                        });
                    }
                }
                offset = end;
            }
        }
        Ok(events)
    }
}
