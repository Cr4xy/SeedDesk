//! The sound server as a sandboxed app is allowed to reach it.
//!
//! The machine's sound server admits any program of the account and lets it
//! do anything a mixer can: load modules, change the default output, move or
//! silence another program's sound, and record from any input or from what
//! other programs play. A sandboxed app shares the account, so it is never
//! given the server's own socket. It is given a [`SoundFilter`] instead, a
//! socket of its launch's own that speaks the same protocol and passes on only
//! what an app needs to play sound:
//!
//! - every app may open, feed and close streams that play, set the volume of
//!   its own streams, list the outputs and play the server's stored sounds;
//! - an app that declared recording may also open streams that record, from an
//!   input or from what is being played, and list the inputs;
//! - nothing else reaches the server. Loading or unloading modules, defaults,
//!   moving or ending other programs' streams, cards, ports, extensions and the
//!   lists of other programs are answered as refused, without the server ever
//!   seeing them.
//!
//! The filter connects to the server as itself, one connection for each of the
//! app's, and never lets the two ends share memory or descriptors: shared
//! memory is switched off in the handshake both ways, and anything a packet
//! would need memory or a descriptor for ends the connection.
//!
//! A command's tag is what the server's answer names it by, and the protocol
//! lets a client choose it freely, even the same one twice. So every command
//! passed on travels under a tag of the filter's own, and its answer is given
//! back under the app's: which answer belongs to which command, and so which
//! streams are the app's own, never depends on what the app chose.
//!
//! Inside a command it passes on, the filter forwards only what describes the
//! app's sound, and names that sound after the launch:
//!
//! - every property list an app sends — its connection's, a stream's, a stored
//!   sound's — is written again with only `DESCRIPTIVE_PROPERTIES`, keys no
//!   sound server or session manager acts on beyond showing them, and a
//!   format description keeps only the four keys that describe its samples.
//!   Anything else is dropped without an error, and the command still passes;
//! - every text the server keeps about the app's sound is short. A kept
//!   property value, a stream's new name and a format value hold at most
//!   `MAX_VALUE_BYTES`: a value is cut between characters, and a format value
//!   that is too long is dropped. A stream's `application.name` and the input
//!   a record stream names hold at most `MAX_NAME_BYTES`, and a longer input
//!   name is refused;
//! - the connection's `application.name` and `application.id`, and every
//!   stream's `node.name` and `application.id`, are the launch's sandbox
//!   application id ([`SoundPolicy::launch`]), whatever the app sent. The app
//!   can neither set nor remove them: a command removing keys from a list
//!   passes without these, and with every other key it names, in order;
//! - the name the app gave its connection is the label of its streams: a
//!   stream that names no application of its own is given it, so mixers and
//!   SeedDesk's Settings show the app's own name;
//! - a playback stream keeps an output it names only if the server described
//!   that output to this launch, in answer to a list, a description or a
//!   lookup on any of its connections, or if it names the default output by
//!   `@DEFAULT_SINK@`; otherwise it plays on the default output;
//! - an app that states a protocol version older than property lists is
//!   refused, because such clients name themselves with plain strings.
//!
//! Every later change keeps these rules:
//!
//! - a key enters `DESCRIPTIVE_PROPERTIES` only when no sound server or
//!   session manager acts on it beyond showing it. Keys the servers invent
//!   later need nothing, because the list allows instead of blocks;
//! - every command passed on that carries a property list or a format
//!   description goes through `reencode`, and every command removing keys
//!   from one through `removal`; commands the filter does not know stay
//!   refused;
//! - a command passed on that carries text the server keeps about the app's
//!   sound goes through one of these bounds: `reencode` for lists and format
//!   descriptions, `renamed` for a stream's name, the input-name check for a
//!   record stream. Commands passed unchanged carry no such text;
//! - outputs are learned from an answer before the answer is written to the
//!   app, so a stream made after reading it always finds them;
//! - the launch id stays derived from the repository and app names alone. It
//!   names the app's document folder and keys the servers' memory of each
//!   app's volume and output, so changing how it is derived resets those once.

use super::protocol::{
    read_list, read_sink, COMMAND_AUTH, COMMAND_CREATE_PLAYBACK_STREAM, COMMAND_ERROR,
    COMMAND_REPLY, COMMAND_SUBSCRIBE, DEFAULT_SINK, PROPERTY_LIST_VERSION,
};
use super::wire::{
    Payload, Reader, CONTROL_CHANNEL, HEADER_BYTES, INVALID_INDEX, TAG_FORMAT_INFO, TAG_PROPLIST,
    TAG_U32,
};
use rustix::net::{sendmsg, SendAncillaryBuffer, SendAncillaryMessage, SendFlags, UCred};
use rustix::process::{getgid, getpid, getuid};
use std::collections::{BTreeMap, VecDeque};
use std::io::{self, IoSlice, Read, Write};
use std::mem::MaybeUninit;
use std::net::Shutdown;
use std::os::fd::AsFd;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SoundPolicy {
    /// The app declared recording: it may record from an input or from what
    /// other programs play.
    pub recording: bool,
    /// Sandbox application id naming the connection and all streams for the server and session
    /// manager. Derived solely from repository and app names so volume and output choices persist
    /// across builds.
    pub launch: Arc<str>,
}

const COMMAND_DELETE_PLAYBACK_STREAM: u32 = 4;
const COMMAND_CREATE_RECORD_STREAM: u32 = 5;
const COMMAND_DELETE_RECORD_STREAM: u32 = 6;
const COMMAND_SET_CLIENT_NAME: u32 = 9;
const COMMAND_LOOKUP_SINK: u32 = 10;
const COMMAND_LOOKUP_SOURCE: u32 = 11;
const COMMAND_DRAIN_PLAYBACK_STREAM: u32 = 12;
const COMMAND_STAT: u32 = 13;
const COMMAND_GET_PLAYBACK_LATENCY: u32 = 14;
const COMMAND_PLAY_SAMPLE: u32 = 18;
const COMMAND_GET_SERVER_INFO: u32 = 20;
const COMMAND_GET_SINK_INFO: u32 = 21;
const COMMAND_GET_SINK_INFO_LIST: u32 = 22;
const COMMAND_GET_SOURCE_INFO: u32 = 23;
const COMMAND_GET_SOURCE_INFO_LIST: u32 = 24;
const COMMAND_GET_SINK_INPUT_INFO: u32 = 29;
const COMMAND_GET_SOURCE_OUTPUT_INFO: u32 = 31;
const COMMAND_SET_SINK_INPUT_VOLUME: u32 = 37;
const COMMAND_CORK_PLAYBACK_STREAM: u32 = 41;
const COMMAND_FLUSH_PLAYBACK_STREAM: u32 = 42;
const COMMAND_TRIGGER_PLAYBACK_STREAM: u32 = 43;
const COMMAND_SET_PLAYBACK_STREAM_NAME: u32 = 46;
const COMMAND_SET_RECORD_STREAM_NAME: u32 = 47;
const COMMAND_GET_RECORD_LATENCY: u32 = 57;
const COMMAND_CORK_RECORD_STREAM: u32 = 58;
const COMMAND_FLUSH_RECORD_STREAM: u32 = 59;
const COMMAND_PREBUF_PLAYBACK_STREAM: u32 = 60;
const COMMAND_PLAYBACK_STREAM_KILLED: u32 = 64;
const COMMAND_RECORD_STREAM_KILLED: u32 = 65;
const COMMAND_SET_SINK_INPUT_MUTE: u32 = 69;
const COMMAND_SET_PLAYBACK_STREAM_BUFFER_ATTR: u32 = 72;
const COMMAND_SET_RECORD_STREAM_BUFFER_ATTR: u32 = 73;
const COMMAND_UPDATE_PLAYBACK_STREAM_SAMPLE_RATE: u32 = 74;
const COMMAND_UPDATE_RECORD_STREAM_SAMPLE_RATE: u32 = 75;
const COMMAND_UPDATE_RECORD_STREAM_PROPLIST: u32 = 80;
const COMMAND_UPDATE_PLAYBACK_STREAM_PROPLIST: u32 = 81;
const COMMAND_UPDATE_CLIENT_PROPLIST: u32 = 82;
const COMMAND_REMOVE_RECORD_STREAM_PROPLIST: u32 = 83;
const COMMAND_REMOVE_PLAYBACK_STREAM_PROPLIST: u32 = 84;
const COMMAND_REMOVE_CLIENT_PROPLIST: u32 = 85;
const COMMAND_SET_SOURCE_OUTPUT_VOLUME: u32 = 98;
const COMMAND_SET_SOURCE_OUTPUT_MUTE: u32 = 99;
const COMMAND_ENABLE_SRBCHANNEL: u32 = 101;
const COMMAND_REGISTER_MEMFD_SHMID: u32 = 103;

/// The error the server itself answers a refused command with.
const ERROR_ACCESS: u32 = 1;
const PROTOCOL_FLAG_SHM: u32 = 0x8000_0000;
const PROTOCOL_FLAG_MEMFD: u32 = 0x4000_0000;
const FRAME_FLAG_SHM_MASK: u32 = u32::MAX << 24;
/// The events an app may subscribe to: outputs, inputs and the server's own.
const SUBSCRIPTION_SINK: u32 = 0x0001;
const SUBSCRIPTION_SOURCE: u32 = 0x0002;
const SUBSCRIPTION_SERVER: u32 = 0x0080;

/// The largest packet the server's protocol allows.
const MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;
/// The largest command an app may send: commands carry names and property
/// lists, never sound.
const MAX_COMMAND_BYTES: usize = 1024 * 1024;
const COPY_CHUNK_BYTES: usize = 64 * 1024;
/// The most streams and outstanding stream requests one connection keeps.
const MAX_STREAMS: usize = 256;
/// The most commands one connection leaves unanswered. The server answers
/// nearly every command as it reads it; a few it never answers, such as a
/// drain another drain of the same stream replaced.
const MAX_OUTSTANDING: usize = 1024;
/// The tag the server answers under when it reports a failed stream it has
/// already answered the creation of. No command of the filter's carries it.
const NO_TAG: u32 = u32::MAX;
/// Where a command's tag is: behind its number, whose type byte and value take
/// five bytes, and the tag's own type byte.
const TAG_BYTES: std::ops::Range<usize> = 6..10;
const MAX_CONNECTIONS: usize = 32;
const MAX_OUTPUTS: usize = 64;
/// The longest output name the filter remembers, the longest label it keeps
/// of an app's own name, and the longest input name a record stream may name.
const MAX_NAME_BYTES: usize = 256;
/// The longest text the filter passes on in any value the server keeps about
/// the app's sound (a property value, a stream's new name, a format value).
/// Track titles and file names stay readable, and every list describing the
/// app's streams stays small for whoever reads it.
const MAX_VALUE_BYTES: usize = 1024;
/// The update mode in which the server replaces a stream's whole property
/// list, rather than merging into it or replacing only the keys given.
const PROPERTY_UPDATE_SET: u32 = 0;
/// The low half of a handshake's version word is the version itself; the high
/// half holds flags.
const VERSION_MASK: u32 = 0xFFFF;

/// Allowlist of display-only properties; never add keys that sound servers or session managers act
/// on for routing, filters, or policy.
const DESCRIPTIVE_PROPERTIES: [&str; 15] = [
    "media.name",
    "media.title",
    "media.artist",
    "media.copyright",
    "media.software",
    "media.language",
    "media.filename",
    "media.icon_name",
    "application.version",
    "application.icon_name",
    "application.language",
    "event.id",
    "event.description",
    "media.role",
    "application.name",
];

/// The roles a stream may state. The servers file volume and routing by role
/// and add echo cancellation to calls (`phone`); these are the roles they
/// define for ordinary programs.
const MEDIA_ROLES: [&str; 9] = [
    "video",
    "music",
    "game",
    "event",
    "phone",
    "animation",
    "production",
    "a11y",
    "test",
];

/// One launch's sound socket. Dropping it ends every connection and removes
/// the socket.
pub struct SoundFilter {
    socket_path: PathBuf,
    stop: Option<UnixStream>,
    accept_thread: Option<JoinHandle<()>>,
    refused: Arc<AtomicU64>,
}

impl SoundFilter {
    /// Listens at `socket_path` (in a directory owned by this account) and serves each client over
    /// its own connection to `upstream`.
    pub fn start(socket_path: &Path, upstream: &Path, policy: SoundPolicy) -> io::Result<Self> {
        let parent = socket_path
            .parent()
            .ok_or_else(|| io::Error::other("the sound socket has no folder"))?;
        let folder = std::fs::symlink_metadata(parent)?;
        if !folder.is_dir() || folder.uid() != getuid().as_raw() {
            return Err(io::Error::other(
                "the sound socket's folder is not this account's own",
            ));
        }
        let listener = UnixListener::bind(socket_path)?;
        std::fs::set_permissions(socket_path, std::fs::Permissions::from_mode(0o600))?;
        let (stop, stopped) = UnixStream::pair()?;
        let refused = Arc::new(AtomicU64::new(0));
        let shared = Arc::new(Shared {
            upstream: upstream.to_owned(),
            policy,
            refused: Arc::clone(&refused),
            outputs: Mutex::new(Outputs::default()),
        });
        let accept_thread = thread::Builder::new()
            .name("seeddesk-sound-filter".to_owned())
            .spawn(move || accept_loop(&listener, &stopped, &shared))?;
        Ok(Self {
            socket_path: socket_path.to_owned(),
            stop: Some(stop),
            accept_thread: Some(accept_thread),
            refused,
        })
    }

    #[must_use]
    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    #[must_use]
    pub fn refused(&self) -> u64 {
        self.refused.load(Ordering::Relaxed)
    }
}

impl Drop for SoundFilter {
    fn drop(&mut self) {
        drop(self.stop.take());
        if let Some(thread) = self.accept_thread.take() {
            let _ = thread.join();
        }
        if std::fs::symlink_metadata(&self.socket_path)
            .is_ok_and(|metadata| std::os::unix::fs::FileTypeExt::is_socket(&metadata.file_type()))
        {
            let _ = std::fs::remove_file(&self.socket_path);
        }
    }
}

struct Shared {
    upstream: PathBuf,
    policy: SoundPolicy,
    refused: Arc<AtomicU64>,
    outputs: Mutex<Outputs>,
}

/// The outputs the server has described to one launch, oldest first: the only
/// outputs a stream of the launch may name.
#[derive(Default)]
struct Outputs {
    known: VecDeque<(u32, String)>,
}

impl Outputs {
    fn learn(&mut self, index: u32, name: String) {
        if index == INVALID_INDEX || name.len() > MAX_NAME_BYTES {
            return;
        }
        self.known
            .retain(|(known, named)| *known != index && *named != name);
        if self.known.len() >= MAX_OUTPUTS {
            self.known.pop_front();
        }
        self.known.push_back((index, name));
    }

    fn replace(&mut self, outputs: impl IntoIterator<Item = (u32, String)>) {
        self.known.clear();
        for (index, name) in outputs {
            self.learn(index, name);
        }
    }

    fn has_index(&self, index: u32) -> bool {
        self.known.iter().any(|(known, _)| *known == index)
    }

    fn has_name(&self, name: &[u8]) -> bool {
        self.known.iter().any(|(_, named)| named.as_bytes() == name)
    }
}

struct Served {
    client: UnixStream,
    server: UnixStream,
    threads: Vec<JoinHandle<()>>,
}

impl Served {
    fn end(&self) {
        let _ = self.client.shutdown(Shutdown::Both);
        let _ = self.server.shutdown(Shutdown::Both);
    }

    fn finished(&self) -> bool {
        self.threads.iter().all(JoinHandle::is_finished)
    }

    fn join(self) {
        self.end();
        for thread in self.threads {
            let _ = thread.join();
        }
    }
}

fn accept_loop(listener: &UnixListener, stopped: &UnixStream, shared: &Arc<Shared>) {
    use seeddesk_wait::descriptor_limit::{AcceptRefusals, Accepted};
    let mut served: Vec<Served> = Vec::new();
    let mut refusals = AcceptRefusals::new();
    loop {
        // Stop fd must precede listener: an unaccepted listener on fd exhaustion stays readable and
        // would starve stop.
        let ready = seeddesk_wait::first_ready(
            &[
                (stopped.as_fd(), seeddesk_wait::Interest::Readable),
                (listener.as_fd(), seeddesk_wait::Interest::Readable),
            ],
            &seeddesk_wait::Forever,
        );
        if !matches!(ready, Ok(Some(1))) {
            break;
        }
        let client = match refusals.accept(|| listener.accept(), Some(stopped.as_fd())) {
            Accepted::Connection {
                value: (client, _), ..
            } => client,
            Accepted::Paused { .. } => {
                #[cfg(test)]
                listener_pauses::paused();
                continue;
            }
            Accepted::Failed(_) => continue,
        };
        let (finished, live): (Vec<_>, Vec<_>) = served.drain(..).partition(Served::finished);
        served = live;
        finished.into_iter().for_each(Served::join);
        if served.len() >= MAX_CONNECTIONS || !same_account(&client) {
            continue;
        }
        if let Ok(connection) = serve(client, shared) {
            served.push(connection);
        }
    }
    served.into_iter().for_each(Served::join);
}

/// The pauses of a filter's listener, for a test that waits for one before it
/// frees the descriptor table.
#[cfg(test)]
pub(crate) mod listener_pauses {
    static PAUSES: seeddesk_wait::Shared<usize> = seeddesk_wait::Shared::new(0);

    pub(super) fn paused() {
        PAUSES.update(|pauses| *pauses += 1);
    }

    pub(crate) fn await_pause(bound: &impl seeddesk_wait::Bound) -> bool {
        PAUSES.wait_until(bound, |pauses| *pauses > 0).is_some()
    }
}

/// Non-blocking connect fails immediately with EAGAIN if the server accept queue is full, avoiding
/// blocking teardown.
fn connect_without_waiting(upstream: &Path) -> io::Result<UnixStream> {
    use rustix::net::{AddressFamily, SocketAddrUnix, SocketFlags, SocketType};
    let socket = rustix::net::socket_with(
        AddressFamily::UNIX,
        SocketType::STREAM,
        SocketFlags::NONBLOCK | SocketFlags::CLOEXEC,
        None,
    )?;
    rustix::net::connect(&socket, &SocketAddrUnix::new(upstream)?)?;
    let server = UnixStream::from(socket);
    server.set_nonblocking(false)?;
    Ok(server)
}

fn same_account(client: &UnixStream) -> bool {
    rustix::net::sockopt::socket_peercred(client)
        .is_ok_and(|credentials| credentials.uid == getuid())
}

struct Streams {
    /// Playback channel to the sink input the server made for it.
    playback: BTreeMap<u32, u32>,
    /// Record channel to the source output the server made for it.
    record: BTreeMap<u32, u32>,
    /// The filter's tag to the command passed on under it.
    outstanding: BTreeMap<u32, Asked>,
    next_tag: u32,
    /// The protocol version the server's answers are written in: the app's
    /// until the server answered the handshake, then the lower of both.
    version: u32,
    /// The name the app last gave its connection, which labels its streams.
    label: Option<String>,
    /// The output name each outstanding lookup asked for, by the filter's tag.
    lookups: BTreeMap<u32, String>,
}

#[derive(Clone, Copy)]
struct Asked {
    /// The tag the app gave it, which its answer is given back under.
    app_tag: u32,
    kind: Kind,
}

#[derive(Clone, Copy)]
enum Kind {
    /// It states the server's shared memory, which is stripped.
    Handshake,
    Playback,
    Record,
    /// It describes every output, which replaces those the launch knows.
    Outputs,
    Output,
    /// It gives the index of the output name [`Streams::lookups`] holds.
    OutputLookup,
    Other,
}

impl Default for Streams {
    fn default() -> Self {
        Self {
            playback: BTreeMap::new(),
            record: BTreeMap::new(),
            outstanding: BTreeMap::new(),
            next_tag: 1,
            version: 0,
            label: None,
            lookups: BTreeMap::new(),
        }
    }
}

impl Streams {
    fn owns_sink_input(&self, index: u32) -> bool {
        self.playback.values().any(|own| *own == index)
    }

    fn owns_source_output(&self, index: u32) -> bool {
        self.record.values().any(|own| *own == index)
    }

    fn full(&self) -> bool {
        let creations = self
            .outstanding
            .values()
            .filter(|asked| matches!(asked.kind, Kind::Playback | Kind::Record))
            .count();
        self.playback.len() + self.record.len() + creations >= MAX_STREAMS
    }

    /// Never choose tag 0 (pipewire-pulse treats drain tag 0 as a no-op and never replies) or
    /// NO_TAG.
    fn ask(&mut self, app_tag: u32, kind: Kind) -> io::Result<u32> {
        if self.outstanding.len() >= MAX_OUTSTANDING {
            return Err(io::Error::other(
                "an app left too many sound commands unanswered",
            ));
        }
        let tag = loop {
            let tag = self.next_tag;
            self.next_tag = if tag >= NO_TAG - 1 { 1 } else { tag + 1 };
            if !self.outstanding.contains_key(&tag) {
                break tag;
            }
        };
        self.outstanding.insert(tag, Asked { app_tag, kind });
        Ok(tag)
    }
}

fn serve(client: UnixStream, shared: &Arc<Shared>) -> io::Result<Served> {
    let server = connect_without_waiting(&shared.upstream)?;
    let streams = Arc::new(Mutex::new(Streams::default()));
    let to_client = Arc::new(Mutex::new(client.try_clone()?));
    let outward = {
        let client = client.try_clone()?;
        let server = server.try_clone()?;
        let streams = Arc::clone(&streams);
        let to_client = Arc::clone(&to_client);
        let shared = Arc::clone(shared);
        thread::Builder::new()
            .name("seeddesk-sound-filter-app".to_owned())
            .spawn(move || {
                let _ = from_app(&client, &server, &to_client, &streams, &shared);
                let _ = client.shutdown(Shutdown::Both);
                let _ = server.shutdown(Shutdown::Both);
            })?
    };
    let inward = {
        let client = client.try_clone()?;
        let server = server.try_clone()?;
        let shared = Arc::clone(shared);
        thread::Builder::new()
            .name("seeddesk-sound-filter-server".to_owned())
            .spawn(move || {
                let _ = from_server(&server, &to_client, &streams, &shared.outputs);
                let _ = client.shutdown(Shutdown::Both);
                let _ = server.shutdown(Shutdown::Both);
            })?
    };
    Ok(Served {
        client,
        server,
        threads: vec![outward, inward],
    })
}

#[derive(Clone, Copy)]
struct Header {
    bytes: [u8; HEADER_BYTES],
}

impl Header {
    fn read(stream: &mut impl Read) -> io::Result<Self> {
        let mut bytes = [0u8; HEADER_BYTES];
        stream.read_exact(&mut bytes)?;
        Ok(Self { bytes })
    }

    fn field(&self, index: usize) -> u32 {
        let start = index * 4;
        u32::from_be_bytes(
            self.bytes[start..start + 4]
                .try_into()
                .expect("a header field is four bytes"),
        )
    }

    fn length(&self) -> usize {
        self.field(0) as usize
    }

    fn channel(&self) -> u32 {
        self.field(1)
    }

    fn flags(&self) -> u32 {
        self.field(4)
    }

    fn checked(self) -> io::Result<Self> {
        let length = self.length();
        if length == 0 || length > MAX_FRAME_BYTES {
            return Err(io::Error::other("a sound packet has an impossible length"));
        }
        if self.channel() == CONTROL_CHANNEL {
            if self.flags() != 0 {
                return Err(io::Error::other("a sound command carries stream flags"));
            }
        } else if self.flags() & FRAME_FLAG_SHM_MASK != 0 {
            return Err(io::Error::other("a sound packet refers to shared memory"));
        }
        Ok(self)
    }
}

fn protocol_error(error: super::wire::WireError) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, error.to_string())
}

fn command(payload: &[u8]) -> io::Result<(u32, u32, Reader<'_>)> {
    let mut reader = Reader::over(payload);
    let command = reader.u32().map_err(protocol_error)?;
    let tag = reader.u32().map_err(protocol_error)?;
    Ok((command, tag, reader))
}

fn set_tag(payload: &mut [u8], tag: u32) {
    payload[TAG_BYTES].copy_from_slice(&tag.to_be_bytes());
}

enum Verdict {
    Pass,
    Rewrite(Vec<u8>),
    Refuse,
}

/// Judges one command, and states the tag it goes by from here: the filter's
/// own when it is passed on, the app's when it is refused.
fn judge(
    payload: &[u8],
    shared: &Shared,
    streams: &Mutex<Streams>,
    authenticated: &mut bool,
) -> io::Result<(u32, Verdict)> {
    let policy = &shared.policy;
    let (number, tag, mut reader) = command(payload)?;
    let mut streams = streams.lock().unwrap_or_else(PoisonError::into_inner);
    if !*authenticated {
        if number != COMMAND_AUTH {
            return Err(io::Error::other(
                "an app spoke to the sound server before its handshake",
            ));
        }
        *authenticated = true;
        let version = reader.u32().map_err(protocol_error)?;
        // Older clients name their connection and streams with a plain string
        // rather than a property list, which the filter would not read.
        if version & VERSION_MASK < PROPERTY_LIST_VERSION {
            return Err(io::Error::other(
                "an app spoke a sound protocol older than property lists",
            ));
        }
        streams.version = version & VERSION_MASK;
        let mut rewritten = Payload::new();
        rewritten.u32(COMMAND_AUTH);
        rewritten.u32(tag);
        rewritten.u32(version & !(PROTOCOL_FLAG_SHM | PROTOCOL_FLAG_MEMFD));
        rewritten.raw(&payload[reader.consumed()..]);
        let asked = streams.ask(tag, Kind::Handshake)?;
        return Ok((asked, Verdict::Rewrite(rewritten.bytes().to_vec())));
    }
    let mut kind = Kind::Other;
    let mut lookup = None;
    let own_index = |reader: &mut Reader<'_>| reader.u32().map_err(protocol_error);
    let launch = &*policy.launch;
    let verdict = match number {
        COMMAND_CREATE_PLAYBACK_STREAM if !streams.full() => {
            kind = Kind::Playback;
            let outputs = shared
                .outputs
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let rewritten = reencode(
                payload,
                Subject::NewStream,
                Some(&outputs),
                launch,
                &mut streams.label,
            )?;
            Verdict::Rewrite(rewritten)
        }
        COMMAND_CREATE_RECORD_STREAM if policy.recording && !streams.full() => {
            if overlong_input_name(reader) {
                Verdict::Refuse
            } else {
                kind = Kind::Record;
                let rewritten = reencode(
                    payload,
                    Subject::NewStream,
                    None,
                    launch,
                    &mut streams.label,
                )?;
                Verdict::Rewrite(rewritten)
            }
        }
        COMMAND_PLAY_SAMPLE => Verdict::Rewrite(reencode(
            payload,
            Subject::NewStream,
            None,
            launch,
            &mut streams.label,
        )?),
        COMMAND_SET_CLIENT_NAME | COMMAND_UPDATE_CLIENT_PROPLIST => Verdict::Rewrite(reencode(
            payload,
            Subject::Client,
            None,
            launch,
            &mut streams.label,
        )?),
        COMMAND_UPDATE_PLAYBACK_STREAM_PROPLIST => Verdict::Rewrite(reencode(
            payload,
            Subject::StreamUpdate,
            None,
            launch,
            &mut streams.label,
        )?),
        COMMAND_UPDATE_RECORD_STREAM_PROPLIST if policy.recording => Verdict::Rewrite(reencode(
            payload,
            Subject::StreamUpdate,
            None,
            launch,
            &mut streams.label,
        )?),
        COMMAND_REMOVE_CLIENT_PROPLIST => Verdict::Rewrite(removal(payload, Subject::Client)?),
        COMMAND_REMOVE_PLAYBACK_STREAM_PROPLIST => {
            Verdict::Rewrite(removal(payload, Subject::StreamUpdate)?)
        }
        COMMAND_REMOVE_RECORD_STREAM_PROPLIST if policy.recording => {
            Verdict::Rewrite(removal(payload, Subject::StreamUpdate)?)
        }
        COMMAND_LOOKUP_SINK => {
            kind = Kind::OutputLookup;
            // Learning is best effort: a name that cannot be remembered still
            // goes to the server, and its answer teaches nothing.
            lookup = reader
                .string_bytes()
                .ok()
                .flatten()
                .and_then(|name| std::str::from_utf8(name).ok())
                .filter(|name| name.len() <= MAX_NAME_BYTES)
                .map(str::to_owned);
            Verdict::Pass
        }
        COMMAND_GET_SINK_INFO => {
            kind = Kind::Output;
            Verdict::Pass
        }
        COMMAND_GET_SINK_INFO_LIST => {
            kind = Kind::Outputs;
            Verdict::Pass
        }
        COMMAND_DELETE_PLAYBACK_STREAM => {
            let channel = own_index(&mut reader)?;
            streams.playback.remove(&channel);
            Verdict::Pass
        }
        COMMAND_DELETE_RECORD_STREAM if policy.recording => {
            let channel = own_index(&mut reader)?;
            streams.record.remove(&channel);
            Verdict::Pass
        }
        COMMAND_SET_PLAYBACK_STREAM_NAME => match renamed(payload)? {
            Some(rewritten) => Verdict::Rewrite(rewritten),
            None => Verdict::Refuse,
        },
        COMMAND_SET_RECORD_STREAM_NAME if policy.recording => match renamed(payload)? {
            Some(rewritten) => Verdict::Rewrite(rewritten),
            None => Verdict::Refuse,
        },
        COMMAND_DRAIN_PLAYBACK_STREAM
        | COMMAND_STAT
        | COMMAND_GET_PLAYBACK_LATENCY
        | COMMAND_GET_SERVER_INFO
        | COMMAND_CORK_PLAYBACK_STREAM
        | COMMAND_FLUSH_PLAYBACK_STREAM
        | COMMAND_TRIGGER_PLAYBACK_STREAM
        | COMMAND_PREBUF_PLAYBACK_STREAM
        | COMMAND_SET_PLAYBACK_STREAM_BUFFER_ATTR
        | COMMAND_UPDATE_PLAYBACK_STREAM_SAMPLE_RATE => Verdict::Pass,
        COMMAND_LOOKUP_SOURCE
        | COMMAND_GET_SOURCE_INFO
        | COMMAND_GET_SOURCE_INFO_LIST
        | COMMAND_GET_RECORD_LATENCY
        | COMMAND_CORK_RECORD_STREAM
        | COMMAND_FLUSH_RECORD_STREAM
        | COMMAND_SET_RECORD_STREAM_BUFFER_ATTR
        | COMMAND_UPDATE_RECORD_STREAM_SAMPLE_RATE
            if policy.recording =>
        {
            Verdict::Pass
        }
        COMMAND_GET_SINK_INPUT_INFO
        | COMMAND_SET_SINK_INPUT_VOLUME
        | COMMAND_SET_SINK_INPUT_MUTE => {
            if streams.owns_sink_input(own_index(&mut reader)?) {
                Verdict::Pass
            } else {
                Verdict::Refuse
            }
        }
        COMMAND_GET_SOURCE_OUTPUT_INFO
        | COMMAND_SET_SOURCE_OUTPUT_VOLUME
        | COMMAND_SET_SOURCE_OUTPUT_MUTE
            if policy.recording =>
        {
            if streams.owns_source_output(own_index(&mut reader)?) {
                Verdict::Pass
            } else {
                Verdict::Refuse
            }
        }
        COMMAND_SUBSCRIBE => {
            let asked = reader.u32().map_err(protocol_error)?;
            let allowed = SUBSCRIPTION_SINK
                | SUBSCRIPTION_SERVER
                | if policy.recording {
                    SUBSCRIPTION_SOURCE
                } else {
                    0
                };
            let mut rewritten = Payload::new();
            rewritten.u32(COMMAND_SUBSCRIBE);
            rewritten.u32(tag);
            rewritten.u32(asked & allowed);
            Verdict::Rewrite(rewritten.bytes().to_vec())
        }
        _ => Verdict::Refuse,
    };
    let tag = match verdict {
        Verdict::Pass | Verdict::Rewrite(_) => {
            let asked = streams.ask(tag, kind)?;
            if let Some(name) = lookup {
                streams.lookups.insert(asked, name);
            }
            asked
        }
        Verdict::Refuse => tag,
    };
    Ok((tag, verdict))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Subject {
    Client,
    /// A stream being made, or a stored sound being played.
    NewStream,
    /// A stream whose list is being changed, in the mode stated just before
    /// the list.
    StreamUpdate,
}

/// The command `payload` written again value by value: every value as it was,
/// except that each property list keeps only `DESCRIPTIVE_PROPERTIES` and
/// the launch's names, each format description only the four keys that
/// describe its samples, and, with `outputs`, a playback stream's output only
/// if the server described it to this launch.
///
/// Every value states its own type, so the walk needs no layout of any
/// command or version. A command that cannot be walked to its end is an error,
/// which ends the connection.
fn reencode(
    payload: &[u8],
    subject: Subject,
    outputs: Option<&Outputs>,
    launch: &str,
    label: &mut Option<String>,
) -> io::Result<Vec<u8>> {
    let (number, tag, mut reader) = command(payload)?;
    let mut out = Payload::new();
    out.u32(number);
    out.u32(tag);
    // A playback stream names its output by its third and fourth values: an
    // index, and a name or none.
    let mut position = 0usize;
    let mut previous_u32 = None;
    while !reader.is_finished() {
        let start = reader.consumed();
        let next = reader.peek_tag().map_err(protocol_error)?;
        let mut this_u32 = None;
        match (next, outputs) {
            (TAG_PROPLIST, _) => {
                let fill = match subject {
                    Subject::Client => false,
                    Subject::NewStream => true,
                    Subject::StreamUpdate => previous_u32 == Some(PROPERTY_UPDATE_SET),
                };
                property_list(&mut reader, &mut out, subject, fill, launch, label)?;
            }
            (TAG_FORMAT_INFO, _) => format_info(&mut reader, &mut out)?,
            (_, Some(outputs)) if position == 2 => {
                let index = reader.u32().map_err(protocol_error)?;
                out.u32(if outputs.has_index(index) {
                    index
                } else {
                    INVALID_INDEX
                });
            }
            (_, Some(outputs)) if position == 3 => match reader.string_bytes() {
                Ok(Some(name)) if name == DEFAULT_SINK.as_bytes() || outputs.has_name(name) => {
                    out.string_bytes(name);
                }
                Ok(_) => out.no_string(),
                Err(error) => return Err(protocol_error(error)),
            },
            _ => {
                reader.skip_value().map_err(protocol_error)?;
                let value = &payload[start..reader.consumed()];
                if next == TAG_U32 {
                    this_u32 = value
                        .get(1..5)
                        .map(|bytes| u32::from_be_bytes(bytes.try_into().expect("four bytes")));
                }
                out.raw(value);
            }
        }
        previous_u32 = this_u32;
        position += 1;
    }
    Ok(out.bytes().to_vec())
}

const CLIENT_LAUNCH_KEYS: [&str; 2] = ["application.name", "application.id"];
const STREAM_LAUNCH_KEYS: [&str; 2] = ["node.name", "application.id"];

/// Strips launch-owned keys from a property-removal command (keeping channel if present); an empty
/// remaining list is valid and answered normally. Unwalkable commands or bytes past the list end
/// (no string) fail and end the connection.
fn removal(payload: &[u8], subject: Subject) -> io::Result<Vec<u8>> {
    let (number, tag, mut reader) = command(payload)?;
    let mut out = Payload::new();
    out.u32(number);
    out.u32(tag);
    let protected = if subject == Subject::Client {
        CLIENT_LAUNCH_KEYS
    } else {
        out.u32(reader.u32().map_err(protocol_error)?);
        STREAM_LAUNCH_KEYS
    };
    while let Some(key) = reader.string_bytes().map_err(protocol_error)? {
        if !protected.iter().any(|name| name.as_bytes() == key) {
            out.string_bytes(key);
        }
    }
    out.no_string();
    if !reader.is_finished() {
        return Err(io::Error::other(
            "an app's sound property removal goes on past its list",
        ));
    }
    Ok(out.bytes().to_vec())
}

/// Whether `reader`, positioned at the arguments of a record stream's
/// creation, names an input longer than `MAX_NAME_BYTES`. A command that
/// cannot be read that far returns `false` so `reencode` handles it as
/// malformed.
fn overlong_input_name(mut reader: Reader<'_>) -> bool {
    for _ in 0..3 {
        if reader.skip_value().is_err() {
            return false;
        }
    }
    matches!(reader.string_bytes(), Ok(Some(name)) if name.len() > MAX_NAME_BYTES)
}

/// The stream rename `payload` written again with its new name shortened to
/// `MAX_VALUE_BYTES`: its channel stays unchanged, and a rename carrying no
/// name or a name that is not UTF-8 returns `Ok(None)` so the caller answers
/// it as refused without ending the connection.
///
/// A rename that cannot be read as a channel and a string, or that goes on
/// past its name, is an error, which ends the connection.
fn renamed(payload: &[u8]) -> io::Result<Option<Vec<u8>>> {
    let (number, tag, mut reader) = command(payload)?;
    let channel = reader.u32().map_err(protocol_error)?;
    let name = reader.string_bytes().map_err(protocol_error)?;
    if !reader.is_finished() {
        return Err(io::Error::other(
            "an app's sound stream rename goes on past its name",
        ));
    }
    let Some(name) = name.and_then(|bytes| std::str::from_utf8(bytes).ok()) else {
        return Ok(None);
    };
    let mut out = Payload::new();
    out.u32(number);
    out.u32(tag);
    out.u32(channel);
    out.string(truncated(name, MAX_VALUE_BYTES));
    Ok(Some(out.bytes().to_vec()))
}

/// A property value that is text: valid UTF-8 ending in its one terminator.
fn text(value: &[u8]) -> Option<&str> {
    let (0, text) = value.split_last()? else {
        return None;
    };
    if text.contains(&0) {
        return None;
    }
    std::str::from_utf8(text).ok()
}

fn descriptive(name: &str, value: &str) -> bool {
    DESCRIPTIVE_PROPERTIES.contains(&name) && (name != "media.role" || MEDIA_ROLES.contains(&value))
}

/// Rewrites a property list keeping only `reencode`-allowed keys and launch names
/// (`node.name`/`application.id` on streams, launch name on connection). Streams keep their own
/// `application.name` or, when `fill` is set, fall back to the connection's last label.
fn property_list(
    reader: &mut Reader<'_>,
    out: &mut Payload,
    subject: Subject,
    fill: bool,
    launch: &str,
    label: &mut Option<String>,
) -> io::Result<()> {
    let mut kept: Vec<(&str, &str)> = Vec::new();
    let mut named = None;
    reader
        .each_property(|name, value| {
            let (Ok(name), Some(value)) = (std::str::from_utf8(name), text(value)) else {
                return;
            };
            if name == "application.name" {
                named = Some(value);
            } else if descriptive(name, value) {
                kept.retain(|(key, _)| *key != name);
                kept.push((name, truncated(value, MAX_VALUE_BYTES)));
            }
        })
        .map_err(protocol_error)?;
    out.open_property_list();
    for (name, value) in kept {
        out.property(name, value);
    }
    if subject == Subject::Client {
        if let Some(named) = named {
            *label = Some(truncated(named, MAX_NAME_BYTES).to_owned());
        }
        out.property("application.name", launch);
    } else {
        if let Some(name) = named.or(if fill { label.as_deref() } else { None }) {
            out.property("application.name", truncated(name, MAX_NAME_BYTES));
        }
        out.property("node.name", launch);
    }
    out.property("application.id", launch);
    out.close_property_list();
    Ok(())
}

/// The property keys a format description may carry: the four keys that
/// describe a stream's samples.
const FORMAT_KEYS: [&str; 4] = [
    "format.sample_format",
    "format.rate",
    "format.channels",
    "format.channel_map",
];

/// Writes one format description again with its encoding and only the four
/// keys that describe its samples, each kept at most once and only when its
/// value is text of at most `MAX_VALUE_BYTES`.
fn format_info(reader: &mut Reader<'_>, out: &mut Payload) -> io::Result<()> {
    let encoding = reader.format_info_encoding().map_err(protocol_error)?;
    let mut kept: Vec<(&str, &str)> = Vec::new();
    reader
        .each_property(|name, value| {
            let (Ok(name), Some(value)) = (std::str::from_utf8(name), text(value)) else {
                return;
            };
            if FORMAT_KEYS.contains(&name) && value.len() <= MAX_VALUE_BYTES {
                kept.retain(|(key, _)| *key != name);
                kept.push((name, value));
            }
        })
        .map_err(protocol_error)?;
    out.open_format_info(encoding);
    out.open_property_list();
    for (name, value) in kept {
        out.property(name, value);
    }
    out.close_property_list();
    Ok(())
}

fn truncated(text: &str, bytes: usize) -> &str {
    let mut end = text.len().min(bytes);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

fn read_payload(stream: &mut impl Read, length: usize, limit: usize) -> io::Result<Vec<u8>> {
    if length > limit {
        return Err(io::Error::other("a sound command is oversized"));
    }
    let mut payload = vec![0u8; length];
    stream.read_exact(&mut payload)?;
    Ok(payload)
}

fn write_command(stream: &mut impl Write, payload: &[u8]) -> io::Result<()> {
    let mut packet = Vec::with_capacity(HEADER_BYTES + payload.len());
    packet.extend_from_slice(&super::wire::header(payload.len(), CONTROL_CHANNEL));
    packet.extend_from_slice(payload);
    stream.write_all(&packet)
}

/// Sends the handshake with this process's credentials beside it, which is
/// how the server knows the filter is of its own account.
fn send_handshake(server: &UnixStream, payload: &[u8]) -> io::Result<()> {
    let mut packet = Vec::with_capacity(HEADER_BYTES + payload.len());
    packet.extend_from_slice(&super::wire::header(payload.len(), CONTROL_CHANNEL));
    packet.extend_from_slice(payload);
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmCredentials(1))];
    let mut ancillary = SendAncillaryBuffer::new(&mut space);
    let credentials = UCred {
        pid: getpid(),
        uid: getuid(),
        gid: getgid(),
    };
    if !ancillary.push(SendAncillaryMessage::ScmCredentials(credentials)) {
        return Err(io::Error::other("the filter's credentials do not fit"));
    }
    let sent = sendmsg(
        server,
        &[IoSlice::new(&packet)],
        &mut ancillary,
        SendFlags::empty(),
    )?;
    (&*server).write_all(&packet[sent.min(packet.len())..])
}

fn copy_payload(from: &mut impl Read, to: &mut impl Write, length: usize) -> io::Result<()> {
    let mut left = length;
    let mut chunk = vec![0u8; COPY_CHUNK_BYTES.min(length)];
    while left > 0 {
        let take = left.min(chunk.len());
        from.read_exact(&mut chunk[..take])?;
        to.write_all(&chunk[..take])?;
        left -= take;
    }
    Ok(())
}

fn from_app(
    client: &UnixStream,
    server: &UnixStream,
    to_client: &Mutex<UnixStream>,
    streams: &Mutex<Streams>,
    shared: &Shared,
) -> io::Result<()> {
    let mut client_reader = client;
    let mut server_writer = server;
    let mut authenticated = false;
    loop {
        let header = Header::read(&mut client_reader)?.checked()?;
        if header.channel() != CONTROL_CHANNEL {
            if !authenticated {
                return Err(io::Error::other("an app sent sound before its handshake"));
            }
            server_writer.write_all(&header.bytes)?;
            copy_payload(&mut client_reader, &mut server_writer, header.length())?;
            continue;
        }
        let mut payload = read_payload(&mut client_reader, header.length(), MAX_COMMAND_BYTES)?;
        let first = !authenticated;
        let (tag, verdict) = judge(&payload, shared, streams, &mut authenticated)?;
        match verdict {
            Verdict::Pass => {
                set_tag(&mut payload, tag);
                write_command(&mut server_writer, &payload)?;
            }
            Verdict::Rewrite(mut rewritten) => {
                set_tag(&mut rewritten, tag);
                if first {
                    send_handshake(server, &rewritten)?;
                } else {
                    write_command(&mut server_writer, &rewritten)?;
                }
            }
            Verdict::Refuse => {
                shared.refused.fetch_add(1, Ordering::Relaxed);
                let mut refusal = Payload::new();
                refusal.u32(COMMAND_ERROR);
                refusal.u32(tag);
                refusal.u32(ERROR_ACCESS);
                let mut client = to_client.lock().unwrap_or_else(PoisonError::into_inner);
                write_command(&mut *client, refusal.bytes())?;
            }
        }
    }
}

fn from_server(
    server: &UnixStream,
    to_client: &Mutex<UnixStream>,
    streams: &Mutex<Streams>,
    outputs: &Mutex<Outputs>,
) -> io::Result<()> {
    let mut server_reader = server;
    loop {
        let header = Header::read(&mut server_reader)?.checked()?;
        if header.channel() != CONTROL_CHANNEL {
            let mut client = to_client.lock().unwrap_or_else(PoisonError::into_inner);
            client.write_all(&header.bytes)?;
            copy_payload(&mut server_reader, &mut *client, header.length())?;
            continue;
        }
        let mut payload = read_payload(&mut server_reader, header.length(), MAX_FRAME_BYTES)?;
        // Learn outputs from server replies before forwarding to the client so immediate stream
        // creation sees them.
        if !observe_server(&mut payload, streams, outputs)? {
            continue;
        }
        let mut client = to_client.lock().unwrap_or_else(PoisonError::into_inner);
        client.write_all(&header.bytes)?;
        client.write_all(&payload)?;
    }
}

/// Translates the reply tag back to the app's tag and drops unsolicited replies (returning false);
/// learns owned streams and launch outputs. Also strips shared memory from the server's handshake
/// reply.
fn observe_server(
    payload: &mut [u8],
    streams: &Mutex<Streams>,
    outputs: &Mutex<Outputs>,
) -> io::Result<bool> {
    let (number, tag, mut reader) = command(payload)?;
    let mut streams = streams.lock().unwrap_or_else(PoisonError::into_inner);
    match number {
        COMMAND_REPLY | COMMAND_ERROR if tag != NO_TAG => {
            let Some(asked) = streams.outstanding.remove(&tag) else {
                return Ok(false);
            };
            let looked_up = streams.lookups.remove(&tag);
            let version = streams.version;
            // Learning outputs is best effort: an answer that does not read
            // teaches nothing and still reaches the app unchanged.
            let learn = || outputs.lock().unwrap_or_else(PoisonError::into_inner);
            match asked.kind {
                Kind::Outputs if number == COMMAND_REPLY => {
                    if let Ok(listed) = read_list(&payload[reader.consumed()..], version, read_sink)
                    {
                        learn()
                            .replace(listed.into_iter().map(|output| (output.index, output.name)));
                    }
                }
                Kind::Output if number == COMMAND_REPLY => {
                    if let Ok(output) = read_sink(&mut reader, version) {
                        learn().learn(output.index, output.name);
                    }
                }
                Kind::OutputLookup if number == COMMAND_REPLY => {
                    if let (Ok(index), Some(name)) = (reader.u32(), looked_up) {
                        learn().learn(index, name);
                    }
                }
                Kind::Playback if number == COMMAND_REPLY => {
                    let channel = reader.u32().map_err(protocol_error)?;
                    let index = reader.u32().map_err(protocol_error)?;
                    streams.playback.insert(channel, index);
                }
                Kind::Record if number == COMMAND_REPLY => {
                    let channel = reader.u32().map_err(protocol_error)?;
                    let index = reader.u32().map_err(protocol_error)?;
                    streams.record.insert(channel, index);
                }
                Kind::Handshake if number == COMMAND_REPLY => {
                    let at = reader.consumed();
                    reader.u32().map_err(protocol_error)?;
                    // The version follows its one type byte; only its flags
                    // change.
                    let field = payload
                        .get_mut(at + 1..at + 5)
                        .ok_or_else(|| io::Error::other("the sound server's handshake is short"))?;
                    let version = u32::from_be_bytes(field.try_into().expect("four bytes"));
                    field.copy_from_slice(
                        &(version & !(PROTOCOL_FLAG_SHM | PROTOCOL_FLAG_MEMFD)).to_be_bytes(),
                    );
                    streams.version = streams.version.min(version & VERSION_MASK);
                }
                _ => {}
            }
            set_tag(payload, asked.app_tag);
        }
        COMMAND_PLAYBACK_STREAM_KILLED => {
            let channel = reader.u32().map_err(protocol_error)?;
            streams.playback.remove(&channel);
        }
        COMMAND_RECORD_STREAM_KILLED => {
            let channel = reader.u32().map_err(protocol_error)?;
            streams.record.remove(&channel);
        }
        COMMAND_ENABLE_SRBCHANNEL | COMMAND_REGISTER_MEMFD_SHMID => {
            return Err(io::Error::other(
                "the sound server offered shared memory the filter switched off",
            ));
        }
        _ => {}
    }
    Ok(true)
}

#[cfg(test)]
#[path = "filter_tests.rs"]
mod tests;
