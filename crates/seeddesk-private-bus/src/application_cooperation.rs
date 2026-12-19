//! Native application cooperation declarations, transport and adapters.
//! The immutable generation supplies every application identity and method;
//! the retained account host owns live sources and relay lifetime. A launch
//! holder reads its declaration before spawning the application.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::OpenOptions,
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};
#[cfg(test)]
use std::{
    io,
    os::{fd::AsRawFd, unix::net::UnixStream},
    path::PathBuf,
    thread::{self, JoinHandle},
};

use anyhow::{bail, Context, Result};
use seeddesk_core::{
    application_cooperation::{CooperationRegistry, NativeRoute, MAX_REGISTRY_BYTES},
    dbus::Message,
};
#[cfg(test)]
use seeddesk_core::{
    dbus::{MessageKind, Value},
    socket_end::EndOnDrop,
};

#[path = "application_cooperation_discovery.rs"]
pub mod discovery;
#[path = "application_cooperation_native.rs"]
pub mod native;
#[path = "application_cooperation_registry.rs"]
pub mod registry;
#[path = "application_cooperation_relay.rs"]
mod relay;
#[path = "application_cooperation_setup.rs"]
pub mod setup;
#[cfg(test)]
#[path = "application_cooperation_tests.rs"]
mod tests;

#[cfg(test)]
use discovery::{Bus, DirectoryWatch, Peer, ProcessBirth, Recipient, SocketEvent, SocketIdentity};

pub fn load_for_launch(
    explicit: Option<&Path>,
    inherited: Option<&Path>,
    disabled: bool,
) -> Result<Option<CooperationRegistry>> {
    if disabled {
        return Ok(None);
    }
    load_registry(explicit.or(inherited))
}

/// Read exactly once before any program is spawned. This is configuration,
/// not user content; the core owns its explicit input bound and validation.
pub fn load_registry(path: Option<&Path>) -> Result<Option<CooperationRegistry>> {
    let Some(path) = path else {
        return Ok(None);
    };
    if !path.is_absolute() {
        bail!("the native cooperation declaration path is not absolute");
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)
        .context("open the native cooperation declaration")?;
    let metadata = file.metadata()?;
    // SAFETY: getuid only reads the holder's account identity.
    let uid = unsafe { libc::getuid() };
    if !metadata.is_file()
        || metadata.uid() != uid
        || metadata.mode() & 0o222 != 0
        || metadata.len() > MAX_REGISTRY_BYTES
    {
        bail!("the native cooperation declaration is not an immutable account-owned regular file");
    }
    let mut bytes = Vec::new();
    file.take(MAX_REGISTRY_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_REGISTRY_BYTES {
        bail!("the native cooperation declaration exceeds its input bound");
    }
    let registry: CooperationRegistry = serde_json::from_slice(&bytes)?;
    registry.validate()?;
    Ok(Some(registry))
}

#[cfg(test)]
pub struct Worker {
    stop: EndOnDrop<UnixStream>,
    thread: Option<JoinHandle<()>>,
}

#[cfg(test)]
impl Drop for Worker {
    fn drop(&mut self) {
        // shutdown wakes the worker even if another thread's fork retained a
        // copy of our descriptor. Joining owns every bus until cleanup ends.
        seeddesk_core::socket_end::end_socket(&*self.stop);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[cfg(test)]
struct LinkKey {
    sender: String,
    service: String,
    profile: String,
    bus: discovery::PeerIdentity,
    owner: String,
}

#[cfg(test)]
struct Link {
    recipient: Recipient,
    sender_birth: ProcessBirth,
    remote: Bus,
    conversation: relay::Conversation,
}

#[cfg(test)]
struct Engine {
    uid: u32,
    local: Bus,
    local_socket: SocketIdentity,
    watch: DirectoryWatch,
    routes: BTreeMap<String, NativeRoute>,
    peers: BTreeMap<PathBuf, Peer>,
    advertised: BTreeSet<String>,
    local_owners: BTreeMap<String, String>,
    links: BTreeMap<LinkKey, Link>,
}

#[cfg(test)]
impl Engine {
    fn add_peer(&mut self, socket: SocketIdentity) {
        if self
            .peers
            .get(&socket.path)
            .is_some_and(|peer| peer.identity.socket == socket)
        {
            return;
        }
        self.peers.remove(&socket.path);
        let services = self.routes.keys().cloned().collect();
        match Peer::open(
            socket.clone(),
            services,
            self.uid,
            Some(discovery::RELAY_SERVICE.into()),
        ) {
            Ok(peer) if !peer.recipients.is_empty() => {
                self.peers.insert(socket.path, peer);
            }
            Ok(_) => {}
            // Stale sockets and an exited launch are ordinary discovery.
            Err(error) => eprintln!("native_cooperation_peer_unavailable: {error:#}"),
        }
    }

    fn recipient(&self, service: &str) -> Option<Recipient> {
        self.peers
            .values()
            .filter_map(|peer| peer.recipients.get(service))
            .find(|recipient| recipient.is_current())
            .cloned()
    }

    fn advertise(&mut self) -> Result<()> {
        for service in self.routes.keys().cloned().collect::<Vec<_>>() {
            let available = self.recipient(&service).is_some();
            if available
                && !self.advertised.contains(&service)
                && !self.local_owners.contains_key(&service)
            {
                // DO_NOT_QUEUE neither replaces a local application nor sits
                // behind it and unexpectedly becomes primary after its exit.
                if request_name(&mut self.local, &service)? {
                    self.local_owners
                        .insert(service.clone(), self.local.unique_name.clone());
                    self.advertised.insert(service);
                } else if let Some(owner) = discovery::owner(&mut self.local, &service)? {
                    self.local_owners.insert(service, owner);
                }
            } else if !available && self.advertised.remove(&service) {
                self.local_owners.remove(&service);
                discovery::call(&mut self.local, "ReleaseName", vec![Value::Str(service)])?;
            }
        }
        Ok(())
    }

    fn run(mut self, wake: &UnixStream) -> Result<()> {
        loop {
            let mut stop = libc::pollfd {
                fd: wake.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: stop names one initialized pollfd; zero never waits.
            if unsafe { libc::poll(&mut stop, 1, 0) } > 0 {
                return Ok(());
            }
            self.turn()?;
            let mut polls = vec![
                poll_entry(wake.as_raw_fd(), false),
                poll_entry(self.watch.fd(), false),
                poll_entry(self.local.fd(), self.local.wants_write()),
            ];
            let mut buffered = self.local.has_buffered_message();
            for peer in self.peers.values() {
                polls.push(poll_entry(
                    peer.connection.fd(),
                    peer.connection.wants_write(),
                ));
                buffered |= peer.connection.has_buffered_message();
            }
            for link in self.links.values() {
                polls.push(poll_entry(link.remote.fd(), link.remote.wants_write()));
                buffered |= link.remote.has_buffered_message();
            }
            if buffered {
                continue;
            }
            // SAFETY: polls is initialized and remains live until poll returns.
            let result = unsafe { libc::poll(polls.as_mut_ptr(), polls.len() as libc::nfds_t, -1) };
            if result < 0 && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                return Err(io::Error::last_os_error().into());
            }
        }
    }

    fn turn(&mut self) -> Result<()> {
        for event in self.watch.changes()? {
            match event {
                SocketEvent::Present(socket) => self.add_peer(socket),
                SocketEvent::Removed(path) => {
                    self.peers.remove(&path);
                }
                SocketEvent::Resnapshot => {
                    let sockets = self.watch.snapshot()?;
                    self.peers.retain(|path, peer| {
                        sockets
                            .iter()
                            .any(|socket| socket.path == *path && socket == &peer.identity.socket)
                    });
                    for socket in sockets {
                        self.add_peer(socket);
                    }
                }
            }
        }
        let messages = self.local.receive()?;
        // Owner loss invalidates authority before any request or answer from
        // that same batch is considered, irrespective of message ordering.
        let mut publish_hint = false;
        for event in messages.iter().filter_map(discovery::owner_event) {
            if self.routes.contains_key(&event.name) {
                publish_hint |= (!event.previous.is_empty()
                    && event.previous != self.local.unique_name)
                    || (!event.current.is_empty() && event.current != self.local.unique_name);
                if event.current.is_empty() {
                    self.local_owners.remove(&event.name);
                } else {
                    self.local_owners
                        .insert(event.name.clone(), event.current.clone());
                }
            }
            if event.name.starts_with(':') && event.current.is_empty() {
                self.links.retain(|key, _| key.sender != event.name);
            }
            if self.advertised.contains(&event.name)
                && event.previous == self.local.unique_name
                && event.current != self.local.unique_name
            {
                self.advertised.remove(&event.name);
            }
        }
        if publish_hint {
            self.local_socket.publish_hint()?;
        }
        self.peers
            .retain(|_, peer| peer.events().is_ok() && !peer.recipients.is_empty());
        let keys = self.links.keys().cloned().collect::<Vec<_>>();
        for key in keys {
            let live = self.links.get(&key).is_some_and(|link| {
                link.sender_birth.is_current()
                    && link.recipient.is_current()
                    && self
                        .peers
                        .get(&key.bus.socket.path)
                        .and_then(|peer| peer.recipients.get(&key.service))
                        == Some(&link.recipient)
            });
            if !live {
                self.retire(&key)?;
            }
        }
        self.advertise()?;
        for message in messages {
            match message.kind {
                MessageKind::MethodCall => self.local_call(message)?,
                MessageKind::MethodReturn | MessageKind::Error => {
                    if let Some(key) = self
                        .links
                        .iter()
                        .find(|(_, link)| link.conversation.owns_reverse_reply(&message))
                        .map(|(key, _)| key.clone())
                    {
                        let link = self.links.get_mut(&key).expect("the callback link exists");
                        if link
                            .conversation
                            .reverse_reply(&mut link.remote, message)
                            .is_err()
                        {
                            self.retire(&key)?;
                        }
                    }
                }
                MessageKind::Signal => {}
            }
        }
        for key in self.links.keys().cloned().collect::<Vec<_>>() {
            if self.remote_turn(&key).is_err() {
                self.retire(&key)?;
            }
        }
        self.local.flush()?;
        Ok(())
    }

    fn local_call(&mut self, message: Message) -> Result<()> {
        let Some(route) = select_route(
            &self.routes,
            &self.advertised,
            &self.local.unique_name,
            &message,
        )
        .cloned() else {
            return relay::refuse(
                &mut self.local,
                &message,
                "org.freedesktop.DBus.Error.UnknownMethod",
                "This native cooperation destination or method is not declared unambiguously.",
            );
        };
        let service = route.service.clone();
        let Some(sender) = message
            .sender
            .as_ref()
            .filter(|sender| sender.starts_with(':'))
            .cloned()
        else {
            return Ok(());
        };
        let Some(recipient) = self.recipient(&service) else {
            return relay::refuse(
                &mut self.local,
                &message,
                "org.freedesktop.DBus.Error.ServiceUnknown",
                "The native application is no longer available.",
            );
        };
        let key = LinkKey {
            sender: sender.clone(),
            service: service.clone(),
            profile: route.profile_key.clone(),
            bus: recipient.bus.clone(),
            owner: recipient.owner.clone(),
        };
        if !self.links.contains_key(&key) {
            let link = (|| -> Result<Link> {
                let sender_birth = discovery::process(&mut self.local, &sender)?;
                let remote = recipient.connect(self.uid)?;
                if !sender_birth.is_current()
                    || discovery::owner(&mut self.local, &sender)?.as_deref() != Some(&sender)
                {
                    bail!("the native caller ended while connecting");
                }
                Ok(Link {
                    conversation: relay::Conversation::new(sender, recipient.owner.clone(), route),
                    sender_birth,
                    recipient,
                    remote,
                })
            })();
            match link {
                Ok(link) => {
                    self.links.insert(key.clone(), link);
                }
                Err(_) => {
                    return relay::refuse(
                        &mut self.local,
                        &message,
                        "org.freedesktop.DBus.Error.Disconnected",
                        "The native application connection ended before delivery.",
                    )
                }
            }
        }
        let link = self
            .links
            .get_mut(&key)
            .expect("the native link was inserted");
        if let Err(error) = link
            .conversation
            .forward(&mut self.local, &mut link.remote, message)
        {
            self.retire(&key)?;
            eprintln!("native_cooperation_delivery_failed: {error:#}");
        }
        Ok(())
    }

    fn remote_turn(&mut self, key: &LinkKey) -> Result<()> {
        let Some(link) = self.links.get_mut(key) else {
            return Ok(());
        };
        let messages = link.remote.receive()?;
        if messages
            .iter()
            .filter_map(discovery::owner_event)
            .any(|event| link.recipient.lost_by(&event))
        {
            bail!("the native recipient lost its captured name");
        }
        if !link.recipient.is_current() || !link.sender_birth.is_current() {
            bail!("a native participant ended");
        }
        for message in messages {
            link.conversation
                .receive_remote(&mut self.local, &mut link.remote, message)?;
        }
        link.remote.flush()?;
        Ok(())
    }

    fn retire(&mut self, key: &LinkKey) -> Result<()> {
        if let Some(mut link) = self.links.remove(key) {
            link.conversation.retire(&mut self.local)?;
        }
        Ok(())
    }
}

/// A toolkit may address its captured proxy unique owner. That spelling
/// selects one advertised declaration by exact object/interface/member;
/// overlapping declarations are refused instead of guessing a destination.
/// GLib 2.84.4's GDBusActionGroup retains its supplied bus name, while
/// GDBusProxy's get_destination_for_call uses its captured name owner:
/// https://github.com/GNOME/glib/blob/2.84.4/gio/gdbusproxy.c
fn select_route<'a>(
    routes: &'a BTreeMap<String, NativeRoute>,
    advertised: &BTreeSet<String>,
    local_unique: &str,
    message: &Message,
) -> Option<&'a NativeRoute> {
    let destination = message.destination.as_deref()?;
    if destination != local_unique {
        let route = routes
            .get(destination)
            .filter(|_| advertised.contains(destination))?;
        return relay::declared_method(route, message).map(|_| route);
    }
    let mut candidates = advertised
        .iter()
        .filter_map(|name| routes.get(name))
        .filter(|route| relay::declared_method(route, message).is_some());
    let route = candidates.next()?;
    candidates.next().is_none().then_some(route)
}

#[cfg(test)]
fn request_name(bus: &mut seeddesk_core::dbus::Connection, service: &str) -> Result<bool> {
    let reply = discovery::call(
        bus,
        "RequestName",
        vec![Value::Str(service.to_owned()), Value::Uint32(4)],
    )?;
    match reply.body.as_slice() {
        [Value::Uint32(1 | 4)] => Ok(true),
        [Value::Uint32(2 | 3)] => Ok(false),
        _ => bail!("the cooperation bus returned an invalid name registration"),
    }
}

fn poll_entry(fd: i32, write: bool) -> libc::pollfd {
    libc::pollfd {
        fd,
        events: libc::POLLIN | if write { libc::POLLOUT } else { 0 },
        revents: 0,
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::discovery::{Bus, PeerIdentity, SocketIdentity};
    use seeddesk_core::{
        dbus::{Connection, Message, Value, BUS_INTERFACE, BUS_PATH, BUS_SERVICE},
        socket_end::EndOnDrop,
    };
    use std::{
        fs,
        io::{Read, Seek, SeekFrom, Write},
        os::{
            fd::OwnedFd,
            unix::net::{UnixListener, UnixStream},
        },
        path::Path,
    };

    #[track_caller]
    pub fn pair() -> (Bus, Bus) {
        let (a, b) = UnixStream::pair().unwrap();
        (
            EndOnDrop::new(Connection::from_peer(a).unwrap()),
            EndOnDrop::new(Connection::from_peer(b).unwrap()),
        )
    }

    #[track_caller]
    pub fn peer_bus(directory: &Path, name: &str, guid_char: &str) -> (PeerIdentity, UnixListener) {
        let path = directory.join(name);
        let listener = UnixListener::bind(&path).unwrap();
        let identity = PeerIdentity {
            socket: SocketIdentity::read(&path).unwrap(),
            guid: guid_char.repeat(32),
        };
        (identity, listener)
    }

    pub fn name_change(name: &str, previous: &str, current: &str) -> Message {
        let mut message =
            Message::signal(BUS_PATH, BUS_INTERFACE, "NameOwnerChanged").with_body(vec![
                Value::Str(name.into()),
                Value::Str(previous.into()),
                Value::Str(current.into()),
            ]);
        message.sender = Some(BUS_SERVICE.into());
        message
    }

    pub fn daemon_reply(request: &Message, body: Vec<Value>) -> Message {
        let mut message = Message::reply_to(request, body);
        message.sender = Some(BUS_SERVICE.into());
        message
    }

    pub fn daemon_error(request: &Message, name: &str, detail: &str) -> Message {
        let mut message = Message::error_to(request, name, detail);
        message.sender = Some(BUS_SERVICE.into());
        message
    }

    #[track_caller]
    pub fn drain(writer: &mut Connection, reader: &mut Connection) -> Vec<Message> {
        writer.flush().unwrap();
        reader.receive().unwrap()
    }

    #[track_caller]
    pub fn send_peer(peer: &mut Connection, message: Message) {
        peer.send_from_peer(message).unwrap();
        peer.flush().unwrap();
    }

    #[track_caller]
    pub fn temp_fd(bytes: &[u8]) -> OwnedFd {
        let mut file = tempfile::tempfile().unwrap();
        if !bytes.is_empty() {
            file.write_all(bytes).unwrap();
            file.seek(SeekFrom::Start(0)).unwrap();
        }
        OwnedFd::from(file)
    }

    #[track_caller]
    pub fn read_fd_string(fd: OwnedFd) -> String {
        let mut text = String::new();
        fs::File::from(fd).read_to_string(&mut text).unwrap();
        text
    }
}
