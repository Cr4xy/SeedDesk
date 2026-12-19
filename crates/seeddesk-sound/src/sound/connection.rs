//! Each connection opens the user's unprivileged sound server socket; [`Connection`] blocks with a
//! short read timeout while [`NonblockingConnection`] multiplexes readiness with a wakeup handle.
//! Neither ever runs on a window's own thread.

use std::collections::VecDeque;
use std::io::{self, ErrorKind, IoSlice, Read, Write};
use std::mem::MaybeUninit;
use std::net::Shutdown;
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::{Duration, Instant};

use rustix::net::{sendmsg, SendAncillaryBuffer, SendAncillaryMessage, SendFlags, UCred};
use rustix::process::{getgid, getpid, getuid};
use seeddesk_wait::{Bound, Interest};

use super::command::StreamKind;
use super::protocol::{
    read_playback, read_recording, refusal, StreamInfo, COMMAND_AUTH, COMMAND_ERROR,
    COMMAND_GET_SINK_INPUT_INFO_LIST, COMMAND_GET_SOURCE_OUTPUT_INFO_LIST, COMMAND_REPLY,
    COMMAND_SET_CLIENT_NAME, COMMAND_SUBSCRIBE, COMMAND_SUBSCRIBE_EVENT, COOKIE_BYTES,
    EVENT_FACILITY_MASK, EVENT_TYPE_MASK, PROPERTY_LIST_VERSION,
};
use super::wire::{header, Payload, Reader, CONTROL_CHANNEL, HEADER_BYTES};

/// How long the handshake is given. A sound server that has not answered in
/// this long is one a client comes back to later.
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(2);

/// How long a write is given before the connection is given up on. A server
/// that has stopped reading is one a client reconnects to rather than one it
/// waits for.
pub const WRITE_TIMEOUT: Duration = Duration::from_secs(2);

// Applications use the machine's monotonic clock; the root recorder injects
// its named SeedDesk watchdog through open_with_clock, without a root-library
// dependency or a second protocol implementation.
#[allow(clippy::disallowed_methods)]
pub(super) fn real_now() -> Instant {
    Instant::now()
}

/// Caps packet assembly at 4 MiB (well above a few hundred KiB for full device/property lists) to
/// avoid OOM on a misbehaving server.
/// With [`NonblockingConnection::queue_stream_list`], lists stream one entry at a time so this
/// bounds one stream description.
pub const MAX_PACKET_BYTES: usize = 4 * 1024 * 1024;

/// The command and the tag that open every control packet's body, each a
/// typed `u32`: a list reply is recognised by these alone.
const COMMAND_AND_TAG_BYTES: usize = 10;

pub const RECEIVE_BYTES: usize = 64 * 1024;

/// How many commands a client will leave unanswered before giving up on the
/// server. A window full of devices asks about six lists at once and a person
/// dragging a volume adds one command per frame.
const MAX_UNANSWERED_COMMANDS: usize = 256;

/// High bits carry shared-memory flags rather than protocol version.
const VERSION_MASK: u32 = 0x0000_ffff;

/// Who a connection belongs to, as a mixer listing the machine's clients
/// names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Client {
    pub name: &'static str,
    /// The app's reverse-domain identity, `org.seeddesk.<App>`.
    pub id: &'static str,
    /// A freedesktop icon name for the app, where it states one.
    pub icon: Option<&'static str>,
}

#[derive(Clone, Debug)]
pub struct Packet {
    pub command: u32,
    pub tag: u32,
    pub payload: Vec<u8>,
}

impl Packet {
    /// Which kind of object a notification is about, and nothing else: a
    /// window asks about the whole of whatever changed rather than trying to
    /// patch one description in place.
    #[must_use]
    pub fn facility(&self) -> Option<u32> {
        Reader::over(&self.payload)
            .u32()
            .ok()
            .map(|event| event & EVENT_FACILITY_MASK)
    }

    #[must_use]
    pub fn event_type(&self) -> Option<u32> {
        Reader::over(&self.payload)
            .u32()
            .ok()
            .map(|event| event & EVENT_TYPE_MASK)
    }

    #[must_use]
    pub fn event_index(&self) -> Option<u32> {
        let mut reader = Reader::over(&self.payload);
        let _ = reader.u32().ok()?;
        reader.u32().ok()
    }

    #[must_use]
    pub fn error_code(&self) -> u32 {
        Reader::over(&self.payload).u32().unwrap_or(0)
    }
}

pub struct Connection {
    stream: UnixStream,
    handshake_timeout: Duration,
    now: fn() -> Instant,
    /// The version the server settled on, which decides both what a client
    /// may ask for and how much of each description it may read.
    version: u32,
    incoming: Vec<u8>,
    next_tag: u32,
    /// Every tag this client is still waiting for an answer to, oldest first.
    /// The server answers in the order it was asked, so an answer retires
    /// everything asked before it.
    awaiting: VecDeque<u32>,
    /// Only acknowledged subscription changes alter the current interest.
    subscriptions: u32,
    subscription_requests: VecDeque<(u32, u32)>,
    /// Packets retained while awaiting an answer or change, handed over first in order by
    /// [`Self::receive`] because an output-change notice or sound request may never be re-sent.
    queued: VecDeque<Packet>,
    lists: StreamLists,
    /// Whether the most recent receive consumed its whole [`RECEIVE_BYTES`]
    /// socket budget without draining the socket.
    last_receive_full: bool,
}

#[derive(Clone, Copy, Debug)]
struct ListAsk {
    tag: u32,
    kind: StreamKind,
    version: u32,
}

/// The list being read one stream at a time: the reply's command and tag
/// have been taken off `incoming`, and what `incoming` holds from then on,
/// up to `remaining` bytes, is the partial description of the next stream.
#[derive(Debug)]
struct ListReading {
    ask: ListAsk,
    /// Total wire length of this list reply (header, command, tag and body),
    /// remembered so [`NonblockingConnection::server_may_be_waiting`] knows
    /// when a reply larger than [`RECEIVE_BYTES`] is only partly read.
    length: usize,
    /// The list's bytes not yet taken off as descriptions, whether they are
    /// already in `incoming` or still to come.
    remaining: usize,
    /// How much of the partial description there was when it last failed to
    /// read as a whole one, or nothing since the last description read.
    failed_at: usize,
}

/// Retry parsing a partial entry only once its buffered bytes double (or the list ends) to keep
/// parsing O(bytes) under MAX_PACKET_BYTES.
#[derive(Debug, Default)]
struct StreamLists {
    /// Every such list still unanswered. Only a tag in `awaiting` is kept
    /// here, so the bound on unanswered commands bounds this too.
    asked: Vec<ListAsk>,
    reading: Option<ListReading>,
    entries: Vec<(u32, StreamInfo)>,
    /// How often a description was tried, to prove the doubling rule.
    #[cfg(test)]
    attempts: usize,
}

enum Decoded {
    /// A whole packet, nothing in its place for one on a numbered channel,
    /// and how much of the buffer it took.
    Whole(Option<Packet>, usize),
    /// The reply to a stream list read one stream at a time, with the length
    /// of its body after the command and the tag.
    List(ListAsk, usize),
}

/// One native stream frame. Audio retains the server's sample seek offset.
pub enum RecordPacket {
    Control(Packet),
    Audio {
        channel: u32,
        offset: i64,
        flags: u32,
        bytes: Vec<u8>,
    },
}

impl Connection {
    /// Connects to `socket`, handshakes at up to `version` as `client`, and sets read timeout
    /// `wait` so the thread periodically checks outbound requests.
    /// Errors if the socket is missing, the server refuses the client, or the handshake exceeds
    /// [`HANDSHAKE_TIMEOUT`].
    pub fn open(socket: &Path, client: &Client, version: u32, wait: Duration) -> io::Result<Self> {
        Self::open_with_patience(
            socket,
            client,
            version,
            wait,
            HANDSHAKE_TIMEOUT,
            WRITE_TIMEOUT,
        )
    }

    /// Opens the same protocol using the caller's watchdog clock for reply
    /// deadlines. This clock guards peers; PCM positioning has its own caller
    /// clock and never reads a reply deadline as a sample timestamp.
    pub fn open_with_clock(
        socket: &Path,
        client: &Client,
        version: u32,
        wait: Duration,
        now: fn() -> Instant,
    ) -> io::Result<Self> {
        Self::over_with_clock(
            UnixStream::connect(socket)?,
            client,
            version,
            wait,
            HANDSHAKE_TIMEOUT,
            WRITE_TIMEOUT,
            now,
        )
    }

    /// Same as [`Self::open`] with custom handshake and write budgets for protocol fixtures on
    /// loaded machines; app reconnect policy stays in [`Self::open`].
    pub fn open_with_patience(
        socket: &Path,
        client: &Client,
        version: u32,
        wait: Duration,
        handshake_timeout: Duration,
        write_timeout: Duration,
    ) -> io::Result<Self> {
        let stream = UnixStream::connect(socket)?;
        Self::over(
            stream,
            client,
            version,
            wait,
            handshake_timeout,
            write_timeout,
        )
    }

    pub(crate) fn over(
        stream: UnixStream,
        client: &Client,
        version: u32,
        wait: Duration,
        handshake_timeout: Duration,
        write_timeout: Duration,
    ) -> io::Result<Self> {
        Self::over_with_clock(
            stream,
            client,
            version,
            wait,
            handshake_timeout,
            write_timeout,
            real_now,
        )
    }

    fn new(
        stream: UnixStream,
        version: u32,
        handshake_timeout: Duration,
        now: fn() -> Instant,
    ) -> Self {
        Self {
            stream,
            handshake_timeout,
            now,
            version,
            incoming: Vec::new(),
            next_tag: 1,
            awaiting: VecDeque::new(),
            subscriptions: 0,
            subscription_requests: VecDeque::new(),
            queued: VecDeque::new(),
            lists: StreamLists::default(),
            last_receive_full: false,
        }
    }

    fn over_with_clock(
        stream: UnixStream,
        client: &Client,
        version: u32,
        wait: Duration,
        handshake_timeout: Duration,
        write_timeout: Duration,
        now: fn() -> Instant,
    ) -> io::Result<Self> {
        stream.set_read_timeout(Some(handshake_timeout))?;
        stream.set_write_timeout(Some(write_timeout))?;
        let mut connection = Self::new(stream, version, handshake_timeout, now);
        connection.version = connection.authenticate(version)?;
        // A server too old to be told who its client is by a property list is
        // simply not told: naming an app in a mixer's list of clients is a
        // courtesy, and nothing about a volume or a sound depends on it.
        if connection.version >= PROPERTY_LIST_VERSION {
            connection.introduce(client)?;
        }
        connection.set_wait(wait)?;
        Ok(connection)
    }

    fn record_pending(&mut self, command: u32, tag: u32, arguments: &Payload) {
        self.awaiting.push_back(tag);
        if command == COMMAND_SUBSCRIBE {
            if let Ok(mask) = Reader::over(arguments.bytes()).u32() {
                self.subscription_requests.push_back((tag, mask));
            }
        }
    }

    #[must_use]
    pub const fn version(&self) -> u32 {
        self.version
    }

    pub(crate) const fn patience(&self) -> Duration {
        self.handshake_timeout
    }

    pub(crate) fn now(&self) -> Instant {
        (self.now)()
    }

    pub(crate) fn deadline(&self) -> Instant {
        self.deadline_after(self.handshake_timeout)
    }

    pub(crate) fn deadline_after(&self, after: Duration) -> Instant {
        (self.now)() + after
    }

    pub(crate) fn expired(&self, deadline: Instant) -> bool {
        (self.now)() >= deadline
    }

    pub fn set_wait(&self, wait: Duration) -> io::Result<()> {
        self.stream.set_read_timeout(Some(wait))
    }

    /// Send explicit SCM_CREDENTIALS on the auth packet so it cannot race the server enabling
    /// SO_PASSCRED.
    fn authenticate(&mut self, version: u32) -> io::Result<u32> {
        let framed = auth_framed(version);
        self.awaiting.push_back(0);
        self.send_with_credentials(&framed)?;
        let answer = self.await_answer(0)?;
        parse_auth_version(&answer, version)
    }

    fn introduce(&mut self, client: &Client) -> io::Result<()> {
        let tag = self.request(COMMAND_SET_CLIENT_NAME, &client_name_payload(client))?;
        self.await_answer(tag)?;
        Ok(())
    }

    pub fn request(&mut self, command: u32, arguments: &Payload) -> io::Result<u32> {
        let (tag, framed) =
            frame_command(&mut self.next_tag, self.awaiting.len(), command, arguments)?;
        self.stream.write_all(&framed)?;
        self.record_pending(command, tag, arguments);
        Ok(tag)
    }

    pub(crate) const fn subscription_mask(&self) -> u32 {
        self.subscriptions
    }

    /// Temporarily borrowing an event family must preserve the caller's
    /// acknowledged interest, including when it uses asynchronous requests.
    pub(crate) fn set_subscription_mask(&mut self, mask: u32) -> io::Result<()> {
        let mut arguments = Payload::new();
        arguments.u32(mask);
        let tag = self.request(COMMAND_SUBSCRIBE, &arguments)?;
        self.await_answer(tag)?;
        Ok(())
    }

    fn observe_subscriptions(&mut self, packets: &[Packet]) {
        for packet in packets {
            if let Some(at) = self
                .subscription_requests
                .iter()
                .position(|(tag, _)| *tag == packet.tag)
            {
                let (_, mask) = self.subscription_requests.remove(at).expect("the request");
                if packet.command == COMMAND_REPLY {
                    self.subscriptions = mask;
                }
            }
        }
        // Outstanding subscription bookkeeping has the same bound as the
        // commands it describes, even if a peer omits an earlier answer.
        self.subscription_requests
            .retain(|(tag, _)| self.awaiting.contains(tag));
    }

    /// Wait for one declared provider change while retaining the caller's
    /// other packets in order. A command transaction does not consume the
    /// window's notifications about unrelated objects.
    pub(crate) fn await_change(&mut self, facility: u32, deadline: Instant) -> io::Result<()> {
        let mut deferred = Vec::new();
        let mut deferred_bytes = 0_usize;
        let result = (|| loop {
            if self.expired(deadline) {
                return Err(io::Error::new(
                    ErrorKind::TimedOut,
                    "The sound server did not publish its output change.",
                ));
            }
            let mut packets = self.receive()?.into_iter();
            while let Some(packet) = packets.next() {
                if packet.command == COMMAND_SUBSCRIBE_EVENT && packet.facility() == Some(facility)
                {
                    deferred.extend(packets);
                    return Ok(());
                }
                deferred_bytes = deferred_bytes
                    .saturating_add(HEADER_BYTES + 10)
                    .saturating_add(packet.payload.len());
                if deferred_bytes > MAX_PACKET_BYTES {
                    return Err(io::Error::new(
                        ErrorKind::InvalidData,
                        "the sound server sent too much unrelated output while publishing a change",
                    ));
                }
                deferred.push(packet);
            }
        })();
        self.queued.extend(deferred);
        result
    }

    /// Waits up to `handshake_timeout` for `tag`'s reply; intended only for setup so a wedged
    /// server triggers reconnect instead of hanging the thread.
    /// Errors if the server refuses, closes the connection, or times out.
    pub fn await_answer(&mut self, tag: u32) -> io::Result<Packet> {
        let now = self.now;
        let (answer, retained) =
            Self::await_reply(tag, self.handshake_timeout, || self.receive(), now)?;
        self.queued.extend(retained);
        Ok(answer)
    }

    /// The answer to `tag`, earlier change notifications and every packet
    /// behind it. A topology change may be announced before the reply to a
    /// query whose snapshot predates that change.
    fn await_reply(
        tag: u32,
        patience: Duration,
        mut receive: impl FnMut() -> io::Result<Vec<Packet>>,
        mut now: impl FnMut() -> Instant,
    ) -> io::Result<(Packet, Vec<Packet>)> {
        let deadline = now() + patience;
        let mut notices = Vec::new();
        let mut notice_bytes = 0_usize;
        loop {
            if let Some(packet) = take_reply(tag, receive()?, &mut notices, &mut notice_bytes)? {
                return Ok((packet, notices));
            }
            if now() >= deadline {
                return Err(io::Error::new(
                    ErrorKind::TimedOut,
                    "the sound server never answered this app",
                ));
            }
        }
    }

    /// Sends the opening packet with kernel-enforced `SCM_CREDENTIALS` for this process so the
    /// server admits the same-user client.
    /// Only the first packet needs credentials; subsequent writes go over the stream normally.
    fn send_with_credentials(&mut self, packet: &[u8]) -> io::Result<()> {
        let sent = send_credentials_packet(&self.stream, packet)?;
        // Only the first sendmsg carries SCM_CREDENTIALS; remaining bytes on a partial write go out
        // normally.
        self.stream.write_all(&packet[sent.min(packet.len())..])
    }

    pub fn write_frames(&mut self, channel: u32, frames: &[u8]) -> io::Result<()> {
        self.stream.write_all(&header(frames.len(), channel))?;
        self.stream.write_all(frames)
    }

    /// Receives one complete frame without discarding audio. Assembly remains
    /// bounded by the existing packet ceiling, including fragmented packets.
    pub fn receive_recorded(&mut self) -> io::Result<Option<RecordPacket>> {
        if let Some(packet) = self.queued.pop_front() {
            return Ok(Some(RecordPacket::Control(packet)));
        }
        for _ in 0..8 {
            // A recording connection asks for no list to be read one stream
            // at a time, so every packet is decoded whole.
            if let Some(decoded) = Self::decode(&self.incoming, &[])? {
                let Decoded::Whole(packet, total) = decoded else {
                    return Err(io::Error::new(
                        ErrorKind::InvalidData,
                        "the sound server answered a list this connection never asked for",
                    ));
                };
                let frame = if let Some(packet) = packet {
                    if let Some(at) = self.awaiting.iter().position(|tag| *tag == packet.tag) {
                        self.awaiting.drain(..=at);
                    }
                    self.observe_subscriptions(std::slice::from_ref(&packet));
                    RecordPacket::Control(packet)
                } else {
                    let header = &self.incoming[..HEADER_BYTES];
                    RecordPacket::Audio {
                        channel: u32::from_be_bytes(header[4..8].try_into().expect("four bytes")),
                        offset: i64::from_be_bytes(header[8..16].try_into().expect("eight bytes")),
                        flags: u32::from_be_bytes(header[16..20].try_into().expect("four bytes")),
                        bytes: self.incoming[HEADER_BYTES..total].to_vec(),
                    }
                };
                self.incoming.drain(..total);
                return Ok(Some(frame));
            }
            let required = if self.incoming.len() < HEADER_BYTES {
                HEADER_BYTES
            } else {
                // decode validated the announced size even for a partial body.
                HEADER_BYTES
                    + u32::from_be_bytes(self.incoming[..4].try_into().expect("four bytes"))
                        as usize
            };
            let mut bytes = [0u8; 8192];
            let wanted = bytes.len().min(required - self.incoming.len());
            match self.stream.read(&mut bytes[..wanted]) {
                Ok(0) => {
                    return Err(io::Error::new(
                        ErrorKind::UnexpectedEof,
                        "the sound source disconnected",
                    ))
                }
                Ok(read) => self.incoming.extend_from_slice(&bytes[..read]),
                Err(error)
                    if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) =>
                {
                    return Ok(None)
                }
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
        Ok(None)
    }

    #[cfg(feature = "test-support")]
    pub fn from_stream(
        stream: UnixStream,
        client: &Client,
        version: u32,
        patience: Duration,
    ) -> io::Result<Self> {
        Self::over(
            stream,
            client,
            version,
            Duration::from_millis(20),
            patience,
            patience,
        )
    }

    /// Something another thread can end this connection with, at once and
    /// whatever this one is waiting for.
    pub(crate) fn closer(&self) -> io::Result<Closer> {
        self.stream.try_clone().map(Closer)
    }

    /// Reads up to 8 attempts / 64 KiB of complete control packets, keeping partial packets; read
    /// timeouts are normal idle states, not errors.
    /// Packets on numbered audio channels are silently skipped (recording clients use
    /// `receive_recorded`).
    pub fn receive(&mut self) -> io::Result<Vec<Packet>> {
        self.receive_counted().map(|(packets, _)| packets)
    }

    fn receive_counted(&mut self) -> io::Result<(Vec<Packet>, usize)> {
        if !self.queued.is_empty() {
            self.last_receive_full = false;
            return Ok((self.queued.drain(..).collect(), 0));
        }
        let mut bytes_read = 0_usize;
        let packets = Self::receive_with(
            &mut self.incoming,
            &mut self.awaiting,
            &mut self.lists,
            |chunk| {
                let count = self.stream.read(chunk)?;
                bytes_read += count;
                Ok(count)
            },
        )?;
        self.last_receive_full = bytes_read >= RECEIVE_BYTES;
        self.observe_subscriptions(&packets);
        Ok((packets, bytes_read))
    }

    fn receive_with(
        incoming: &mut Vec<u8>,
        awaiting: &mut VecDeque<u32>,
        lists: &mut StreamLists,
        mut read: impl FnMut(&mut [u8]) -> io::Result<usize>,
    ) -> io::Result<Vec<Packet>> {
        const READ_ATTEMPTS: usize = 8;
        let mut chunk = [0u8; 8192];
        let mut packets = Vec::new();
        let mut received = 0;
        // Drain already-buffered packets first in case the previous call hit its read budget.
        Self::retire(incoming, awaiting, lists, &mut packets)?;
        for _ in 0..READ_ATTEMPTS {
            // Stream-list mode holds only the next partial stream description (plus trailing bytes
            // after list end) in `incoming` and rejects descriptions at `MAX_PACKET_BYTES`, so the
            // same buffer bound serves both states.
            let room = (MAX_PACKET_BYTES + HEADER_BYTES)
                .saturating_sub(incoming.len())
                .min(RECEIVE_BYTES - received)
                .min(chunk.len());
            if room == 0 {
                break;
            }
            match read(&mut chunk[..room]) {
                Ok(0) if !packets.is_empty() => break,
                Ok(0) => {
                    return Err(io::Error::new(
                        ErrorKind::UnexpectedEof,
                        "the sound server closed the connection",
                    ))
                }
                Ok(count) => {
                    incoming.extend_from_slice(&chunk[..count]);
                    received += count;
                    Self::retire(incoming, awaiting, lists, &mut packets)?;
                    if count < room {
                        break;
                    }
                }
                Err(error)
                    if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) =>
                {
                    break
                }
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
        Ok(packets)
    }

    /// Drains complete packets and incremental stream descriptions (`StreamLists::reading`) from
    /// `incoming`; once a stream list ends, emits an empty reply packet after its descriptions.
    fn retire(
        incoming: &mut Vec<u8>,
        awaiting: &mut VecDeque<u32>,
        lists: &mut StreamLists,
        packets: &mut Vec<Packet>,
    ) -> io::Result<()> {
        loop {
            if lists.reading.is_some() {
                if !Self::read_entries(incoming, lists)? {
                    return Ok(());
                }
                let reading = lists.reading.take().expect("a list being read");
                Self::retire_tag(awaiting, lists, reading.ask.tag);
                packets.push(Packet {
                    command: COMMAND_REPLY,
                    tag: reading.ask.tag,
                    payload: Vec::new(),
                });
                continue;
            }
            match Self::decode(incoming, &lists.asked)? {
                None => return Ok(()),
                Some(Decoded::Whole(packet, length)) => {
                    incoming.drain(..length);
                    let Some(packet) = packet else {
                        continue;
                    };
                    Self::retire_tag(awaiting, lists, packet.tag);
                    packets.push(packet);
                }
                Some(Decoded::List(ask, remaining)) => {
                    incoming.drain(..HEADER_BYTES + COMMAND_AND_TAG_BYTES);
                    lists.reading = Some(ListReading {
                        ask,
                        length: HEADER_BYTES + COMMAND_AND_TAG_BYTES + remaining,
                        remaining,
                        failed_at: 0,
                    });
                }
            }
        }
    }

    /// Replies retire all preceding requests, and the records of any stream
    /// list among them.
    fn retire_tag(awaiting: &mut VecDeque<u32>, lists: &mut StreamLists, tag: u32) {
        if let Some(at) = awaiting.iter().position(|asked| *asked == tag) {
            awaiting.drain(..=at);
            if !lists.asked.is_empty() {
                lists.asked.retain(|ask| awaiting.contains(&ask.tag));
            }
        }
    }

    fn read_entries(incoming: &mut Vec<u8>, lists: &mut StreamLists) -> io::Result<bool> {
        let reading = lists.reading.as_mut().expect("a list being read");
        loop {
            if reading.remaining == 0 {
                return Ok(true);
            }
            let available = incoming.len().min(reading.remaining);
            let complete = available == reading.remaining;
            // Nothing past the bound is ever offered as one description, so
            // a description larger than the bound is never read.
            let window = available.min(MAX_PACKET_BYTES);
            let at_bound = window == MAX_PACKET_BYTES;
            if window == 0
                || (reading.failed_at > 0
                    && window < reading.failed_at.saturating_mul(2)
                    && !complete
                    && !at_bound)
            {
                return Ok(false);
            }
            #[cfg(test)]
            {
                lists.attempts += 1;
            }
            let mut reader = Reader::over(&incoming[..window]);
            let read = match reading.ask.kind {
                StreamKind::Playback => read_playback(&mut reader, reading.ask.version),
                StreamKind::Recording => read_recording(&mut reader, reading.ask.version),
            };
            let consumed = reader.consumed();
            match read {
                Ok(stream) if consumed > 0 => {
                    lists.entries.push((reading.ask.tag, stream));
                    incoming.drain(..consumed);
                    reading.remaining -= consumed;
                    reading.failed_at = 0;
                }
                _ if at_bound => {
                    return Err(io::Error::new(
                        ErrorKind::InvalidData,
                        format!(
                            "the sound server described one stream in more than \
                             {MAX_PACKET_BYTES} bytes"
                        ),
                    ));
                }
                _ if complete => {
                    return Err(io::Error::new(
                        ErrorKind::InvalidData,
                        "the sound server ended a stream list inside a stream's description",
                    ));
                }
                _ => {
                    reading.failed_at = window;
                    return Ok(false);
                }
            }
        }
    }

    /// Decodes one packet (returning `None` payload for numbered audio channels); when `asked` is
    /// non-empty, defers the `MAX_PACKET_BYTES` check until command and tag arrive so stream-list
    /// replies enter list-reading mode regardless of total length.
    fn decode(incoming: &[u8], asked: &[ListAsk]) -> io::Result<Option<Decoded>> {
        let Some(header) = incoming.get(..HEADER_BYTES) else {
            return Ok(None);
        };
        let length = usize::try_from(u32::from_be_bytes(
            header[..4].try_into().expect("four bytes are four bytes"),
        ))
        .expect("a packet length fits a usize on every machine this runs on");
        let channel = u32::from_be_bytes(header[4..8].try_into().expect("four bytes"));
        if !asked.is_empty() && channel == CONTROL_CHANNEL && length >= COMMAND_AND_TAG_BYTES {
            let Some(opening) = incoming.get(HEADER_BYTES..HEADER_BYTES + COMMAND_AND_TAG_BYTES)
            else {
                return Ok(None);
            };
            let mut reader = Reader::over(opening);
            if let (Ok(COMMAND_REPLY), Ok(tag)) = (reader.u32(), reader.u32()) {
                if let Some(ask) = asked.iter().find(|ask| ask.tag == tag) {
                    return Ok(Some(Decoded::List(*ask, length - COMMAND_AND_TAG_BYTES)));
                }
            }
        }
        if length > MAX_PACKET_BYTES {
            return Err(io::Error::new(
                ErrorKind::InvalidData,
                format!("the sound server announced a {length} byte packet"),
            ));
        }
        let total = HEADER_BYTES + length;
        let Some(body) = incoming.get(HEADER_BYTES..total) else {
            return Ok(None);
        };
        if channel != CONTROL_CHANNEL {
            return Ok(Some(Decoded::Whole(None, total)));
        }
        let mut reader = Reader::over(body);
        let (Ok(command), Ok(tag)) = (reader.u32(), reader.u32()) else {
            return Err(io::Error::new(
                ErrorKind::InvalidData,
                "the sound server sent a packet naming no command",
            ));
        };
        Ok(Some(Decoded::Whole(
            Some(Packet {
                command,
                tag,
                payload: body[reader.consumed()..].to_vec(),
            }),
            total,
        )))
    }
}

fn auth_framed(version: u32) -> Vec<u8> {
    let mut payload = Payload::new();
    payload.u32(COMMAND_AUTH);
    payload.u32(0);
    payload.u32(version);
    payload.arbitrary(&[0u8; COOKIE_BYTES]);
    payload.framed()
}

fn parse_auth_version(answer: &Packet, requested: u32) -> io::Result<u32> {
    let stated = Reader::over(&answer.payload).u32().map_err(|error| {
        io::Error::new(
            ErrorKind::InvalidData,
            format!("the sound server answered the handshake with no version: {error}"),
        )
    })?;
    // A server may name a version above the one it was asked for; what
    // both ends speak is the lower of the two.
    Ok((stated & VERSION_MASK).min(requested))
}

fn client_name_payload(client: &Client) -> Payload {
    let mut payload = Payload::new();
    payload.open_property_list();
    payload.property("application.name", client.name);
    payload.property("application.id", client.id);
    if let Some(icon) = client.icon {
        payload.property("application.icon_name", icon);
    }
    payload.close_property_list();
    payload
}

fn send_credentials_packet(stream: &UnixStream, packet: &[u8]) -> io::Result<usize> {
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmCredentials(1))];
    let mut ancillary = SendAncillaryBuffer::new(&mut space);
    let credentials = UCred {
        pid: getpid(),
        uid: getuid(),
        gid: getgid(),
    };
    if !ancillary.push(SendAncillaryMessage::ScmCredentials(credentials)) {
        return Err(io::Error::other(
            "this app's own credentials do not fit the room set aside for them",
        ));
    }
    loop {
        match sendmsg(
            stream,
            &[IoSlice::new(packet)],
            &mut ancillary,
            SendFlags::NOSIGNAL,
        ) {
            Err(rustix::io::Errno::INTR) => continue,
            Ok(0) => {
                return Err(io::Error::new(
                    ErrorKind::WriteZero,
                    "the sound server stopped accepting the handshake",
                ));
            }
            result => return Ok(result?),
        }
    }
}

fn frame_command(
    next_tag: &mut u32,
    unanswered: usize,
    command: u32,
    arguments: &Payload,
) -> io::Result<(u32, Vec<u8>)> {
    let tag = *next_tag;
    // u32::MAX is reserved for notifications and tags must not wrap into in-flight ones, so fail
    // instead of wrapping.
    let next = tag
        .checked_add(1)
        .filter(|tag| *tag < u32::MAX)
        .ok_or_else(|| io::Error::other("this sound connection has run out of question numbers"))?;
    if unanswered >= MAX_UNANSWERED_COMMANDS {
        return Err(io::Error::other(format!(
            "the sound server has left {MAX_UNANSWERED_COMMANDS} commands unanswered"
        )));
    }
    *next_tag = next;
    let mut payload = Payload::new();
    payload.u32(command);
    payload.u32(tag);
    payload.append(arguments);
    Ok((tag, payload.framed()))
}

fn check_reply(packet: &Packet) -> io::Result<()> {
    if packet.command == COMMAND_REPLY {
        return Ok(());
    }
    Err(io::Error::new(
        ErrorKind::PermissionDenied,
        if packet.command == COMMAND_ERROR {
            format!(
                "the sound server refused this app: {}",
                refusal(packet.error_code())
            )
        } else {
            "the sound server answered with something other than an answer".to_owned()
        },
    ))
}

fn take_reply(
    tag: u32,
    batch: Vec<Packet>,
    notices: &mut Vec<Packet>,
    notice_bytes: &mut usize,
) -> io::Result<Option<Packet>> {
    let mut packets = batch.into_iter();
    while let Some(packet) = packets.next() {
        if packet.tag != tag {
            if packet.command == COMMAND_SUBSCRIBE_EVENT {
                *notice_bytes = notice_bytes
                    .saturating_add(HEADER_BYTES + 10)
                    .saturating_add(packet.payload.len());
                if *notice_bytes > MAX_PACKET_BYTES {
                    return Err(io::Error::new(
                        ErrorKind::InvalidData,
                        "the sound server sent too many changes before answering",
                    ));
                }
                notices.push(packet);
            }
            continue;
        }
        // Keep packets that arrived behind this reply even when the reply
        // itself is a refusal, so a surviving connection does not lose
        // subsequent notifications or replies from the same batch.
        notices.extend(packets);
        check_reply(&packet)?;
        return Ok(Some(packet));
    }
    Ok(None)
}

/// Non-blocking PulseAudio connection driven by [`seeddesk_wait`], kept separate from
/// [`Connection`] to prevent mixing buffered [`Self::queue`] writes with blocking `write_all` or
/// spinning on `WouldBlock`.
pub struct NonblockingConnection {
    inner: Connection,
    outgoing: Vec<u8>,
}

impl NonblockingConnection {
    /// `bound` must be reusable (never `seeddesk_wait::Once`), because the handshake may wait
    /// multiple times.
    pub fn open(
        socket: &Path,
        client: &Client,
        version: u32,
        bound: &impl Bound,
    ) -> io::Result<Self> {
        let stream = UnixStream::connect(socket)?;
        Self::from_stream(stream, client, version, bound)
    }

    /// Completes the non-blocking handshake over a connected socket; `bound` must be reusable
    /// (never single-shot [`seeddesk_wait::Once`]).
    pub fn from_stream(
        stream: UnixStream,
        client: &Client,
        version: u32,
        bound: &impl Bound,
    ) -> io::Result<Self> {
        stream.set_nonblocking(true)?;
        let mut connection = Self {
            inner: Connection::new(stream, version, HANDSHAKE_TIMEOUT, real_now),
            outgoing: Vec::new(),
        };
        connection.inner.version = connection.authenticate(version, bound)?;
        if connection.inner.version >= PROPERTY_LIST_VERSION {
            let tag = connection.queue(COMMAND_SET_CLIENT_NAME, &client_name_payload(client))?;
            connection.await_answer(tag, bound)?;
        }
        Ok(connection)
    }

    #[must_use]
    pub const fn version(&self) -> u32 {
        self.inner.version
    }

    #[must_use]
    pub fn wants_write(&self) -> bool {
        !self.outgoing.is_empty()
    }

    /// Whether complete packets retained during an earlier [`Self::await_answer`]
    /// call are ready to be returned by [`Self::receive`] without polling.
    #[must_use]
    pub fn has_queued(&self) -> bool {
        !self.inner.queued.is_empty()
    }

    /// True while unread server output may remain; servers may prune short-lived streams under
    /// backpressure, so lists are not current until false.
    #[must_use]
    pub fn server_may_be_waiting(&self) -> bool {
        if self.inner.last_receive_full {
            return true;
        }
        if let Some(reading) = self.inner.lists.reading.as_ref() {
            return reading.length > RECEIVE_BYTES;
        }
        self.inner
            .incoming
            .get(..HEADER_BYTES)
            .is_some_and(|header| {
                let body = usize::try_from(u32::from_be_bytes(
                    header[..4].try_into().expect("four bytes"),
                ))
                .unwrap_or(usize::MAX);
                HEADER_BYTES.saturating_add(body) > RECEIVE_BYTES
            })
    }

    pub fn queue(&mut self, command: u32, arguments: &Payload) -> io::Result<u32> {
        let (tag, framed) = frame_command(
            &mut self.inner.next_tag,
            self.inner.awaiting.len(),
            command,
            arguments,
        )?;
        self.outgoing.extend_from_slice(&framed);
        self.inner.record_pending(command, tag, arguments);
        Ok(tag)
    }

    /// Requests playback or recording streams incrementally: read entries via
    /// [`Self::take_stream_entries`], then [`Self::receive`] emits an empty reply with this tag
    /// after the last stream (or an error packet on refusal).
    pub fn queue_stream_list(&mut self, kind: StreamKind) -> io::Result<u32> {
        let command = match kind {
            StreamKind::Playback => COMMAND_GET_SINK_INPUT_INFO_LIST,
            StreamKind::Recording => COMMAND_GET_SOURCE_OUTPUT_INFO_LIST,
        };
        let tag = self.queue(command, &Payload::new())?;
        self.inner.lists.asked.push(ListAsk {
            tag,
            kind,
            version: self.inner.version,
        });
        Ok(tag)
    }

    /// Drains `(tag, StreamInfo)` entries decoded since the last call; call after every
    /// [`Self::receive`] so buffered entries never exceed one [`RECEIVE_BYTES`] batch.
    pub fn take_stream_entries(&mut self) -> Vec<(u32, StreamInfo)> {
        std::mem::take(&mut self.inner.lists.entries)
    }

    pub fn queue_frames(&mut self, channel: u32, frames: &[u8]) {
        self.outgoing
            .extend_from_slice(&header(frames.len(), channel));
        self.outgoing.extend_from_slice(frames);
    }

    pub fn flush(&mut self) -> io::Result<()> {
        while !self.outgoing.is_empty() {
            match self.inner.stream.write(&self.outgoing) {
                Ok(0) => {
                    return Err(io::Error::new(
                        ErrorKind::WriteZero,
                        "the sound server stopped accepting anything written to it",
                    ))
                }
                Ok(written) => {
                    self.outgoing.drain(..written);
                }
                Err(error) if error.kind() == ErrorKind::WouldBlock => return Ok(()),
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    pub fn receive(&mut self) -> io::Result<Vec<Packet>> {
        self.inner.receive()
    }

    /// Polls for socket readability (plus writability only when outbound bytes are queued) until
    /// `bound` passes; returns `true` when ready.
    pub fn wait_ready(&self, bound: &impl Bound) -> io::Result<bool> {
        self.wait_fds(None, bound)
    }

    /// Like [`Self::wait_ready`], also waking on readability of `extra` (e.g. a
    /// [`seeddesk_wait::Wake`]).
    pub fn wait_ready_or(&self, extra: BorrowedFd<'_>, bound: &impl Bound) -> io::Result<bool> {
        self.wait_fds(Some(extra), bound)
    }

    fn wait_fds(&self, extra: Option<BorrowedFd<'_>>, bound: &impl Bound) -> io::Result<bool> {
        let fd = self.inner.stream.as_fd();
        let mut watched = [(fd, Interest::Readable); 3];
        let mut count = 1;
        if self.wants_write() {
            watched[count] = (fd, Interest::Writable);
            count += 1;
        }
        if let Some(extra) = extra {
            watched[count] = (extra, Interest::Readable);
            count += 1;
        }
        Ok(seeddesk_wait::first_ready(&watched[..count], bound)?.is_some())
    }

    /// Flushes writes and awaits `tag`, preserving notices and trailing packets in order even on
    /// timeout or refusal; `bound` must be reusable (never [`seeddesk_wait::Once`]).
    /// Errors on refusal, disconnect, excess unrelated notices, or `bound` expiry.
    pub fn await_answer(&mut self, tag: u32, bound: &impl Bound) -> io::Result<Packet> {
        let mut notices = Vec::new();
        let mut notice_bytes = 0_usize;
        let result = loop {
            let outgoing_before = self.outgoing.len();
            if let Err(error) = self.flush() {
                break Err(error);
            }
            let partial_write = self.outgoing.len() < outgoing_before && self.wants_write();
            let was_queued = self.has_queued();
            let (batch, bytes_read) = match self.inner.receive_counted() {
                Ok(result) => result,
                Err(error) => break Err(error),
            };
            let got_any = !batch.is_empty();
            match take_reply(tag, batch, &mut notices, &mut notice_bytes) {
                Ok(Some(packet)) => break Ok(packet),
                Ok(None) => {}
                Err(error) => break Err(error),
            }
            if was_queued {
                // Only drained previously retained packets; still inspect the
                // socket at least once before checking or waiting on `bound`.
                continue;
            }
            if got_any || bytes_read > 0 || partial_write {
                // Enforce bound on non-matching I/O progress so a chattering peer cannot starve the
                // timeout.
                if bound.remaining().is_none() {
                    break Err(io::Error::new(
                        ErrorKind::TimedOut,
                        "the sound server never answered this app",
                    ));
                }
                continue;
            }
            match self.wait_ready(bound) {
                Ok(true) => {}
                Ok(false) => {
                    break Err(io::Error::new(
                        ErrorKind::TimedOut,
                        "the sound server never answered this app",
                    ));
                }
                Err(error) => break Err(error),
            }
        };
        // Restore retained notices (and packets that trailed a refusal) ahead
        // of anything queued after them so delivery stays ordered even when
        // this wait timed out or was refused.
        for notice in notices.into_iter().rev() {
            self.inner.queued.push_front(notice);
        }
        result
    }

    fn authenticate(&mut self, version: u32, bound: &impl Bound) -> io::Result<u32> {
        let framed = auth_framed(version);
        self.inner.awaiting.push_back(0);
        let sent = loop {
            match send_credentials_packet(&self.inner.stream, &framed) {
                Ok(sent) => break sent,
                Err(error) if error.kind() == ErrorKind::WouldBlock => {
                    if !seeddesk_wait::ready(&self.inner.stream, Interest::Writable, bound)? {
                        return Err(io::Error::new(
                            ErrorKind::TimedOut,
                            "the sound server never accepted the handshake",
                        ));
                    }
                }
                Err(error) => return Err(error),
            }
        };
        self.outgoing
            .extend_from_slice(&framed[sent.min(framed.len())..]);
        let answer = self.await_answer(0, bound)?;
        parse_auth_version(&answer, version)
    }
}

impl AsFd for NonblockingConnection {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.inner.stream.as_fd()
    }
}

pub(crate) struct Closer(UnixStream);

impl Closer {
    /// Ends the connection: whatever its own thread is waiting for answers at
    /// once with the connection closed, and the server stops whatever it was
    /// playing for it.
    pub(crate) fn close(&self) {
        let _ignored = self.0.shutdown(Shutdown::Both);
    }

    /// Tells the server that nothing more is asked of it, which ends what it
    /// does for this connection. What it has already sent can still be read.
    pub(crate) fn finish(&self) {
        let _ignored = self.0.shutdown(Shutdown::Write);
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::{real_now, Client, Connection, NonblockingConnection, Packet, HANDSHAKE_TIMEOUT};
    use crate::sound::protocol::{
        COMMAND_AUTH, COMMAND_ERROR, COMMAND_REPLY, COMMAND_SET_CLIENT_NAME, COMMAND_SUBSCRIBE,
        COMMAND_SUBSCRIBE_EVENT,
    };
    use crate::sound::wire::{Payload, Reader, CONTROL_CHANNEL, HEADER_BYTES};
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream;
    use std::time::Duration;

    pub const CLIENT: Client = Client {
        name: "Probe",
        id: "org.seeddesk.Probe",
        icon: Some("audio-card"),
    };

    /// Generous 90s test reply timeout for loaded machines; never actually spent when the test
    /// server writes before the client reads.
    pub const PATIENCE: Duration = Duration::from_secs(90);

    pub fn server_packet(command: u32, tag: u32, arguments: &Payload) -> Vec<u8> {
        let mut payload = Payload::new();
        payload.u32(command);
        payload.u32(tag);
        payload.append(arguments);
        payload.framed()
    }

    /// The answers a server gives the handshake, written before the client
    /// asks so that nothing here depends on two threads taking turns.
    pub fn handshake_answers(server: &mut UnixStream, version: u32) {
        use std::io::Write;
        let mut stated = Payload::new();
        stated.u32(version);
        server
            .write_all(&server_packet(COMMAND_REPLY, 0, &stated))
            .expect("the answer to the handshake");
        server
            .write_all(&server_packet(COMMAND_REPLY, 1, &Payload::new()))
            .expect("the answer to the introduction");
    }

    pub fn written(server: &mut UnixStream) -> Vec<(u32, u32, Vec<u8>)> {
        server.set_nonblocking(true).expect("a nonblocking read");
        let mut bytes = Vec::new();
        let mut chunk = [0u8; 65536];
        while let Ok(read) = server.read(&mut chunk) {
            if read == 0 {
                break;
            }
            bytes.extend_from_slice(&chunk[..read]);
        }
        server
            .set_nonblocking(false)
            .expect("a blocking read again");
        let mut packets = Vec::new();
        let mut at = 0;
        while at + HEADER_BYTES <= bytes.len() {
            let length = u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap()) as usize;
            let channel = u32::from_be_bytes(bytes[at + 4..at + 8].try_into().unwrap());
            let body = &bytes[at + HEADER_BYTES..at + HEADER_BYTES + length];
            if channel == CONTROL_CHANNEL {
                let mut reader = Reader::over(body);
                let command = reader.u32().unwrap();
                let tag = reader.u32().unwrap();
                packets.push((command, tag, body[reader.consumed()..].to_vec()));
            } else {
                packets.push((u32::MAX, channel, body.to_vec()));
            }
            at += HEADER_BYTES + length;
        }
        packets
    }

    pub fn opened(version: u32, asked: u32) -> (Connection, UnixStream) {
        let (client, mut server) = UnixStream::pair().expect("a socket pair");
        handshake_answers(&mut server, version);
        let connection = Connection::over(
            client,
            &CLIENT,
            asked,
            Duration::from_millis(1),
            PATIENCE,
            PATIENCE,
        )
        .expect("the handshake");
        (connection, server)
    }

    /// Uses a frozen clock so multi-threaded test servers never hit reply deadlines regardless of
    /// scheduling delays.
    pub fn opened_on_a_stopped_clock(version: u32, asked: u32) -> (Connection, UnixStream) {
        fn stopped() -> std::time::Instant {
            static ORIGIN: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
            *ORIGIN.get_or_init(real_now)
        }
        let (client, mut server) = UnixStream::pair().expect("a socket pair");
        handshake_answers(&mut server, version);
        let connection = Connection::over_with_clock(
            client,
            &CLIENT,
            asked,
            Duration::from_millis(1),
            PATIENCE,
            PATIENCE,
            stopped,
        )
        .expect("the handshake");
        (connection, server)
    }

    #[test]
    fn the_handshake_says_who_this_is_and_settles_on_the_lower_version() {
        let (connection, mut server) = opened(35, 32);
        assert_eq!(
            connection.version(),
            32,
            "a server newer than the client speaks the client's version"
        );
        let packets = written(&mut server);
        assert_eq!(packets.len(), 2);
        let (command, tag, auth) = &packets[0];
        assert_eq!((*command, *tag), (COMMAND_AUTH, 0));
        let mut reader = Reader::over(auth);
        assert_eq!(reader.u32().unwrap(), 32, "the version asked for");
        let mut cookie = Payload::new();
        cookie.arbitrary(&[0u8; 256]);
        assert_eq!(
            &auth[reader.consumed()..],
            cookie.bytes(),
            "the cookie is stated as nothing"
        );

        let (command, tag, introduction) = &packets[1];
        assert_eq!((*command, *tag), (COMMAND_SET_CLIENT_NAME, 1));
        let properties = Reader::over(introduction).property_list().unwrap();
        assert_eq!(
            properties,
            vec![
                ("application.name".to_owned(), "Probe".to_owned()),
                ("application.id".to_owned(), "org.seeddesk.Probe".to_owned()),
                ("application.icon_name".to_owned(), "audio-card".to_owned()),
            ]
        );

        let (older, _server) = opened(23, 35);
        assert_eq!(
            older.version(),
            23,
            "an older server is spoken to in its own"
        );
    }

    #[test]
    fn what_arrives_behind_an_awaited_answer_is_kept_for_the_next_read() {
        use std::io::Write;
        let (mut connection, mut server) = opened(35, 35);
        let tag = connection
            .request(COMMAND_REPLY + 100, &Payload::new())
            .expect("a question");
        let mut notice = Payload::new();
        notice.u32(7);
        let mut both = server_packet(COMMAND_REPLY, tag, &Payload::new());
        both.extend(server_packet(61, u32::MAX, &notice));
        server.write_all(&both).unwrap();
        assert_eq!(connection.await_answer(tag).expect("the answer").tag, tag);
        let next = connection.receive().expect("the notification");
        assert_eq!(
            next.len(),
            1,
            "the notification was not thrown away with the read"
        );
        assert_eq!(next[0].command, 61);
        assert_eq!(next[0].payload, notice.bytes());
    }

    #[test]
    fn output_notifications_before_a_query_reply_are_delivered_after_the_answer() {
        let (mut connection, mut server) = opened_on_a_stopped_clock(35, 35);
        let tag = connection.request(22, &Payload::new()).unwrap();
        let mut notice = Payload::new();
        notice.u32(super::super::protocol::EVENT_FACILITY_SINK);
        notice.u32(7);
        let mut packets = server_packet(COMMAND_SUBSCRIBE_EVENT, u32::MAX, &notice);
        packets.extend(server_packet(COMMAND_REPLY, tag, &Payload::new()));
        server.write_all(&packets).unwrap();
        connection.await_answer(tag).unwrap();
        let notifications = connection.receive().unwrap();
        assert_eq!(notifications.len(), 1);
        assert_eq!(notifications[0].command, COMMAND_SUBSCRIBE_EVENT);
        assert_eq!(notifications[0].payload, notice.bytes());
    }

    #[test]
    fn waiting_for_an_output_change_keeps_unrelated_notifications() {
        let (mut connection, mut server) = opened_on_a_stopped_clock(35, 35);
        let mut input = Payload::new();
        input.u32(super::super::protocol::EVENT_FACILITY_SOURCE);
        input.u32(8);
        let mut output = Payload::new();
        output.u32(super::super::protocol::EVENT_FACILITY_SINK);
        output.u32(7);
        let mut packets = server_packet(COMMAND_SUBSCRIBE_EVENT, u32::MAX, &input);
        packets.extend(server_packet(COMMAND_SUBSCRIBE_EVENT, u32::MAX, &output));
        server.write_all(&packets).unwrap();
        connection
            .await_change(
                super::super::protocol::EVENT_FACILITY_SINK,
                connection.deadline(),
            )
            .unwrap();
        let remaining = connection.receive().unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].payload, input.bytes());
    }

    #[test]
    fn only_acknowledged_subscription_changes_replace_the_callers_interest() {
        let (mut connection, mut server) = opened_on_a_stopped_clock(35, 35);
        let mut mask = Payload::new();
        mask.u32(2);
        let tag = connection.request(COMMAND_SUBSCRIBE, &mask).unwrap();
        assert_eq!(connection.subscription_mask(), 0);
        server
            .write_all(&server_packet(COMMAND_REPLY, tag, &Payload::new()))
            .unwrap();
        connection.await_answer(tag).unwrap();
        assert_eq!(connection.subscription_mask(), 2);

        mask = Payload::new();
        mask.u32(3);
        let tag = connection.request(COMMAND_SUBSCRIBE, &mask).unwrap();
        let mut refusal = Payload::new();
        refusal.u32(1);
        server
            .write_all(&server_packet(COMMAND_ERROR, tag, &refusal))
            .unwrap();
        assert!(connection.await_answer(tag).is_err());
        assert_eq!(connection.subscription_mask(), 2);
        assert!(connection.subscription_requests.is_empty());
    }

    #[test]
    fn notifications_cannot_accumulate_without_a_bound_while_a_reply_is_pending() {
        let origin = real_now();
        let error = Connection::await_reply(
            7,
            PATIENCE,
            || {
                Ok(vec![Packet {
                    command: COMMAND_SUBSCRIBE_EVENT,
                    tag: u32::MAX,
                    payload: vec![0; super::MAX_PACKET_BYTES],
                }])
            },
            || origin,
        )
        .unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
    }

    #[test]
    fn a_server_that_refuses_the_handshake_is_reported_as_a_refusal() {
        use std::io::Write;
        let (client, mut server) = UnixStream::pair().expect("a socket pair");
        let mut code = Payload::new();
        code.u32(1);
        server
            .write_all(&server_packet(COMMAND_ERROR, 0, &code))
            .unwrap();
        let refused = Connection::over(
            client,
            &CLIENT,
            35,
            Duration::from_millis(1),
            PATIENCE,
            PATIENCE,
        )
        .err()
        .expect("a refusal");
        assert_eq!(refused.kind(), std::io::ErrorKind::PermissionDenied);
        assert!(refused.to_string().contains("did not allow"), "{refused}");
    }

    #[test]
    fn audio_on_a_numbered_channel_is_passed_over_and_an_oversized_packet_refused() {
        use std::io::Write;
        let (mut connection, mut server) = opened(35, 35);
        server
            .write_all(&crate::sound::wire::header(4, 3))
            .and_then(|()| server.write_all(&[1, 2, 3, 4]))
            .unwrap();
        server
            .write_all(&server_packet(COMMAND_REPLY, 9, &Payload::new()))
            .unwrap();
        let packets = connection.receive().expect("the packets");
        assert_eq!(packets.len(), 1, "only the control packet is read");
        assert_eq!(packets[0].tag, 9);

        let mut huge = crate::sound::wire::header(0, CONTROL_CHANNEL);
        huge[0..4].copy_from_slice(&(64u32 << 20).to_be_bytes());
        server.write_all(&huge).unwrap();
        assert!(
            connection.receive().is_err(),
            "a packet larger than any a server has reason to send is not assembled"
        );
    }

    #[test]
    fn an_oversized_header_in_a_full_read_stops_before_the_next_read() {
        let mut reads = 0;
        let mut incoming = Vec::new();
        let error = Connection::receive_with(
            &mut incoming,
            &mut Default::default(),
            &mut Default::default(),
            |chunk| {
                reads += 1;
                chunk.fill(0);
                chunk[..4].copy_from_slice(&((super::MAX_PACKET_BYTES + 1) as u32).to_be_bytes());
                Ok(chunk.len())
            },
        )
        .unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
        assert_eq!(reads, 1);
        assert_eq!(incoming.len(), 8192);
    }

    #[test]
    fn an_endless_stream_returns_a_bounded_ordered_batch() {
        let mut incoming = Vec::new();
        let mut awaiting = (0..8).collect();
        let mut reads = 0u32;
        let packets = Connection::receive_with(
            &mut incoming,
            &mut awaiting,
            &mut Default::default(),
            |chunk| {
                assert_eq!(chunk.len(), 8192);
                let mut frame = if reads.is_multiple_of(2) {
                    server_packet(COMMAND_REPLY, reads, &Payload::new())
                } else {
                    Vec::from(crate::sound::wire::header(8192 - HEADER_BYTES, 3))
                };
                frame.resize(8192, 0);
                frame[..4].copy_from_slice(&((8192 - HEADER_BYTES) as u32).to_be_bytes());
                chunk.copy_from_slice(&frame);
                reads += 1;
                Ok(chunk.len())
            },
        )
        .unwrap();
        assert_eq!(reads, 8);
        assert_eq!(
            packets.iter().map(|packet| packet.tag).collect::<Vec<_>>(),
            [0, 2, 4, 6]
        );
        assert_eq!(awaiting.into_iter().collect::<Vec<_>>(), [7]);
        assert!(incoming.is_empty());
    }

    #[test]
    fn a_maximum_frame_assembles_across_calls_and_every_header_split() {
        for split in 1..HEADER_BYTES {
            let mut frame = server_packet(COMMAND_REPLY, 42, &Payload::new());
            frame.resize(HEADER_BYTES + super::MAX_PACKET_BYTES, 7);
            frame[..4].copy_from_slice(&(super::MAX_PACKET_BYTES as u32).to_be_bytes());
            let mut incoming = Vec::new();
            let mut awaiting = [42].into();
            let mut position = 0;
            let mut packets = Vec::new();
            while position < frame.len() {
                let before = position;
                let mut reads = 0;
                packets.extend(
                    Connection::receive_with(
                        &mut incoming,
                        &mut awaiting,
                        &mut Default::default(),
                        |chunk| {
                            reads += 1;
                            if position == frame.len() {
                                // The next frame has not arrived; this live
                                // connection has not ended at the script's edge.
                                return Err(std::io::ErrorKind::WouldBlock.into());
                            }
                            let count = if position == 0 {
                                split
                            } else {
                                chunk.len().min(frame.len() - position)
                            };
                            chunk[..count].copy_from_slice(&frame[position..position + count]);
                            position += count;
                            Ok(count)
                        },
                    )
                    .unwrap(),
                );
                assert!(reads <= 8);
                assert!(position - before <= 64 * 1024);
                assert!(incoming.len() <= HEADER_BYTES + super::MAX_PACKET_BYTES);
            }
            assert_eq!(packets.len(), 1);
            assert_eq!(packets[0].tag, 42);
            assert_eq!(packets[0].payload.len(), super::MAX_PACKET_BYTES - 10);
            assert!(awaiting.is_empty());
            assert!(incoming.is_empty());
        }
    }

    #[test]
    fn receive_errors_and_interrupted_attempts_keep_their_meaning() {
        use std::io::{Error, ErrorKind};
        let mut incoming = Vec::new();
        let mut awaiting = Default::default();
        let mut reads = 0;
        assert!(Connection::receive_with(
            &mut incoming,
            &mut awaiting,
            &mut Default::default(),
            |_| {
                reads += 1;
                Err(Error::from(ErrorKind::Interrupted))
            }
        )
        .unwrap()
        .is_empty());
        assert_eq!(reads, 8);
        for kind in [ErrorKind::TimedOut, ErrorKind::WouldBlock] {
            assert!(Connection::receive_with(
                &mut incoming,
                &mut awaiting,
                &mut Default::default(),
                |_| Err(Error::from(kind))
            )
            .unwrap()
            .is_empty());
        }
        assert_eq!(
            Connection::receive_with(
                &mut incoming,
                &mut awaiting,
                &mut Default::default(),
                |_| Ok(0)
            )
            .unwrap_err()
            .kind(),
            ErrorKind::UnexpectedEof
        );
        incoming.extend(crate::sound::wire::header(1, CONTROL_CHANNEL));
        incoming.push(0);
        assert_eq!(
            Connection::receive_with(
                &mut incoming,
                &mut awaiting,
                &mut Default::default(),
                |_| panic!("invalid body precedes reading")
            )
            .unwrap_err()
            .kind(),
            ErrorKind::InvalidData
        );
    }

    fn deadline_bound(limit: Duration) -> impl Fn() -> Option<Duration> {
        let deadline = real_now() + limit;
        move || {
            deadline
                .checked_duration_since(real_now())
                .filter(|remaining| !remaining.is_zero())
        }
    }

    #[test]
    fn nonblocking_handshake_queue_flush_and_await_preserve_order_and_notices() {
        use crate::sound::protocol::{EVENT_FACILITY_SINK, EVENT_TYPE_NEW, EVENT_TYPE_REMOVE};
        use std::sync::mpsc;

        let (client, mut server) = UnixStream::pair().expect("a socket pair");
        handshake_answers(&mut server, 35);
        let bound = deadline_bound(PATIENCE);
        let mut connection = NonblockingConnection::from_stream(client, &CLIENT, 32, &bound)
            .expect("nonblocking handshake");
        assert_eq!(connection.version(), 32);
        let handshake = written(&mut server);
        assert_eq!(handshake.len(), 2);
        assert_eq!((handshake[0].0, handshake[0].1), (COMMAND_AUTH, 0));
        assert_eq!(
            (handshake[1].0, handshake[1].1),
            (COMMAND_SET_CLIENT_NAME, 1)
        );

        let tag = connection.queue(21, &Payload::new()).expect("queue");
        connection.queue_frames(9, &[1, 2, 3, 4]);
        assert!(connection.wants_write());
        connection.flush().expect("flush");
        assert!(!connection.wants_write());

        let (ready_tx, ready_rx) = mpsc::channel::<()>();
        let reply = std::thread::scope(|scope| {
            let peer = scope.spawn(move || {
                let sent = written(&mut server);
                assert_eq!(sent.len(), 2);
                assert_eq!((sent[0].0, sent[0].1), (21, tag));
                assert_eq!(sent[1], (u32::MAX, 9, vec![1, 2, 3, 4]));
                ready_rx.recv().unwrap();
                let mut arrival = Payload::new();
                arrival.u32(EVENT_FACILITY_SINK | EVENT_TYPE_NEW);
                arrival.u32(0);
                let mut removal = Payload::new();
                removal.u32(EVENT_FACILITY_SINK | EVENT_TYPE_REMOVE);
                removal.u32(0);
                let mut batch = server_packet(COMMAND_SUBSCRIBE_EVENT, u32::MAX, &arrival);
                batch.extend(server_packet(COMMAND_REPLY, tag, &Payload::new()));
                batch.extend(server_packet(COMMAND_SUBSCRIBE_EVENT, u32::MAX, &removal));
                server.write_all(&batch).unwrap();
                server
            });
            ready_tx.send(()).unwrap();
            let reply = connection
                .await_answer(tag, &bound)
                .expect("the awaited answer");
            let _server = peer.join().unwrap();
            reply
        });
        assert_eq!(reply.tag, tag);
        assert!(connection.has_queued());
        let retained = connection.receive().expect("retained notices");
        assert!(!connection.has_queued());
        assert_eq!(retained.len(), 2);
        assert_eq!(retained[0].facility(), Some(EVENT_FACILITY_SINK));
        assert_eq!(retained[0].event_type(), Some(EVENT_TYPE_NEW));
        assert_eq!(retained[1].event_type(), Some(EVENT_TYPE_REMOVE));

        // Older servers below PROPERTY_LIST_VERSION skip SET_CLIENT_NAME.
        let (old_client, mut old_server) = UnixStream::pair().expect("a socket pair");
        let mut stated = Payload::new();
        stated.u32(12);
        old_server
            .write_all(&server_packet(COMMAND_REPLY, 0, &stated))
            .unwrap();
        let old = NonblockingConnection::from_stream(old_client, &CLIENT, 35, &bound)
            .expect("v12 handshake");
        assert_eq!(old.version(), 12);
        let old_handshake = written(&mut old_server);
        assert_eq!(old_handshake.len(), 1);
        assert_eq!((old_handshake[0].0, old_handshake[0].1), (COMMAND_AUTH, 0));
    }

    #[test]
    fn nonblocking_await_reports_refusal_timeout_and_eof_after_last_packet() {
        use crate::sound::protocol::{EVENT_FACILITY_SINK, EVENT_TYPE_NEW, EVENT_TYPE_REMOVE};
        use seeddesk_wait::{Forever, Now, Wake};
        use std::net::Shutdown;
        use std::os::fd::AsFd;

        let (client, mut server) = UnixStream::pair().expect("a socket pair");
        handshake_answers(&mut server, 35);
        let bound = deadline_bound(PATIENCE);
        let mut connection = NonblockingConnection::from_stream(client, &CLIENT, 35, &bound)
            .expect("nonblocking handshake");

        let wake = Wake::new().expect("wakeup");
        wake.wake().expect("signal wakeup");
        assert!(connection.wait_ready_or(wake.as_fd(), &Now).unwrap());
        wake.clear().expect("clear wakeup");

        // `await_answer` with `Now` times out while preserving an already-queued
        // notice, and still inspects the socket once when a reply is ready.
        let mut arrival = Payload::new();
        arrival.u32(EVENT_FACILITY_SINK | EVENT_TYPE_NEW);
        arrival.u32(0);
        let mut removal = Payload::new();
        removal.u32(EVENT_FACILITY_SINK | EVENT_TYPE_REMOVE);
        removal.u32(0);
        let tag = connection.queue(21, &Payload::new()).expect("queue");
        server
            .write_all(&server_packet(COMMAND_SUBSCRIBE_EVENT, u32::MAX, &arrival))
            .unwrap();
        assert_eq!(
            connection.await_answer(tag, &Now).unwrap_err().kind(),
            std::io::ErrorKind::TimedOut
        );
        assert!(
            connection.has_queued(),
            "timeout must preserve retained notices"
        );
        server
            .write_all(&server_packet(COMMAND_REPLY, tag, &Payload::new()))
            .unwrap();
        let reply = connection
            .await_answer(tag, &Now)
            .expect("Now bound still inspects the socket after draining queued notices");
        assert_eq!(reply.tag, tag);
        let kept = connection.receive().expect("notice survived timeout + Now");
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].event_type(), Some(EVENT_TYPE_NEW));

        // A COMMAND_ERROR surfaces as PermissionDenied while preserving both
        // earlier notices and trailing packets from the same batch.
        let refused_tag = connection.queue(21, &Payload::new()).expect("queue");
        let mut code = Payload::new();
        code.u32(1);
        let mut refusal_batch = server_packet(COMMAND_SUBSCRIBE_EVENT, u32::MAX, &arrival);
        refusal_batch.extend(server_packet(COMMAND_ERROR, refused_tag, &code));
        refusal_batch.extend(server_packet(COMMAND_SUBSCRIBE_EVENT, u32::MAX, &removal));
        server.write_all(&refusal_batch).unwrap();
        assert_eq!(
            connection
                .await_answer(refused_tag, &bound)
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::PermissionDenied
        );
        let after_refusal = connection.receive().expect("notices around refusal");
        assert_eq!(after_refusal.len(), 2);
        assert_eq!(after_refusal[0].event_type(), Some(EVENT_TYPE_NEW));
        assert_eq!(after_refusal[1].event_type(), Some(EVENT_TYPE_REMOVE));

        // Drain earlier handshake/request bytes so `queued_total` counts only
        // the frames queued in the partial-flush check below.
        let _ = written(&mut server);

        // Partial flush on a full socket buffer leaves `wants_write` true and
        // completes once the peer drains.
        let big = vec![0x5Au8; 64 * 1024];
        let mut queued_total = 0_usize;
        while !connection.wants_write() {
            connection.queue_frames(4, &big);
            queued_total += HEADER_BYTES + big.len();
            connection.flush().unwrap();
        }
        assert!(connection.wants_write());
        std::thread::scope(|scope| {
            let drain = scope.spawn(|| {
                let mut buf = [0u8; 65536];
                server.set_nonblocking(true).unwrap();
                let mut total = 0;
                while total < queued_total {
                    match server.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => total += n,
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            let _ = seeddesk_wait::ready(
                                &server,
                                seeddesk_wait::Interest::Readable,
                                &Forever,
                            );
                        }
                        Err(e) => panic!("drain server socket: {e}"),
                    }
                }
                server.set_nonblocking(false).unwrap();
                assert_eq!(total, queued_total);
            });
            while connection.wants_write() {
                assert!(connection.wait_ready(&bound).unwrap());
                connection.flush().unwrap();
            }
            drain.join().unwrap();
        });

        // Non-control audio frames keeping POLLIN ready beyond `RECEIVE_BYTES`
        // must still honor an expired bound rather than looping past `Now`.
        let audio_tag = connection.queue(21, &Payload::new()).expect("queue");
        connection.flush().unwrap();
        let _ = written(&mut server);
        let audio_body = vec![0u8; 40 * 1024];
        let audio_header = crate::sound::wire::header(audio_body.len(), 7);
        for _ in 0..2 {
            server.write_all(&audio_header).unwrap();
            server.write_all(&audio_body).unwrap();
        }
        assert_eq!(
            connection.await_answer(audio_tag, &Now).unwrap_err().kind(),
            std::io::ErrorKind::TimedOut
        );
        while !connection.receive().unwrap().is_empty() {}
        // One more receive clears any leftover bytes of the second audio frame.
        assert!(connection.receive().unwrap().is_empty());

        // A final packet arriving right before peer EOF is still delivered
        // before the next receive reports EOF.
        let next_tag = connection.queue(21, &Payload::new()).expect("queue");
        connection.flush().unwrap();
        let mut reply = server_packet(COMMAND_REPLY, next_tag, &Payload::new());
        reply.resize(8192, 0);
        reply[..4].copy_from_slice(&((8192 - HEADER_BYTES) as u32).to_be_bytes());
        server.write_all(&reply).unwrap();
        server.shutdown(Shutdown::Write).unwrap();
        let delivered = connection.receive().expect("final packet before EOF");
        assert_eq!(delivered.len(), 1);
        assert_eq!(delivered[0].tag, next_tag);
        assert_eq!(
            connection.receive().unwrap_err().kind(),
            std::io::ErrorKind::UnexpectedEof
        );
    }

    #[test]
    fn protocol_checks_can_wait_past_the_applications_reconnect_budget() {
        for (patience, succeeds) in [(HANDSHAKE_TIMEOUT, false), (Duration::from_secs(90), true)] {
            let origin = real_now();
            let mut clock_reads = 0;
            let mut receives = 0;
            let result = Connection::await_reply(
                7,
                patience,
                || {
                    receives += 1;
                    Ok(if receives == 1 {
                        Vec::new()
                    } else {
                        vec![Packet {
                            command: COMMAND_REPLY,
                            tag: 7,
                            payload: vec![42],
                        }]
                    })
                },
                || {
                    clock_reads += 1;
                    origin
                        + if clock_reads == 1 {
                            Duration::ZERO
                        } else {
                            Duration::from_secs(3)
                        }
                },
            );
            if succeeds {
                assert_eq!(
                    result
                        .expect("the fixture budget includes the delay")
                        .0
                        .payload,
                    [42]
                );
                assert_eq!(receives, 2);
            } else {
                assert_eq!(
                    result.expect_err("the app reconnects").kind(),
                    std::io::ErrorKind::TimedOut
                );
                assert_eq!(receives, 1);
            }
        }
    }

    const LIST_VERSION: u32 = crate::sound::protocol::PLAYBACK_VERSION;

    const LIST_TAG: u32 = 42;

    fn list_state(kind: crate::sound::command::StreamKind) -> super::StreamLists {
        super::StreamLists {
            asked: vec![super::ListAsk {
                tag: LIST_TAG,
                kind,
                version: LIST_VERSION,
            }],
            ..Default::default()
        }
    }

    /// The opening of one stream's description, as far as the playback and
    /// the recording shapes share it.
    fn stream_opening(payload: &mut Payload, index: u32, device: u32) {
        use crate::sound::protocol::{CHANNEL_POSITIONS_STEREO, SAMPLE_FORMAT_S16LE};
        payload.u32(index);
        payload.string("Some stream");
        payload.u32(crate::sound::wire::INVALID_INDEX);
        payload.u32(7);
        payload.u32(device);
        payload.sample_spec(crate::sound::wire::SampleSpec {
            format: SAMPLE_FORMAT_S16LE,
            channels: 2,
            rate: 48_000,
        });
        payload.channel_map(&CHANNEL_POSITIONS_STEREO);
    }

    fn padding(payload: &mut Payload, properties: usize, each: usize) {
        payload.open_property_list();
        let value = "p".repeat(each);
        for property in 0..properties {
            payload.property(&format!("padding.{property}"), &value);
        }
        payload.close_property_list();
    }

    fn playback_entry(payload: &mut Payload, index: u32, properties: usize, each: usize) {
        use crate::sound::wire::NORMAL_VOLUME;
        stream_opening(payload, index, 0);
        payload.cvolume(&[NORMAL_VOLUME, NORMAL_VOLUME]);
        payload.usec(0);
        payload.usec(0);
        payload.string("speex-float-1");
        payload.string("protocol-native.c");
        payload.boolean(false);
        padding(payload, properties, each);
        payload.boolean(false);
        payload.boolean(true);
        payload.boolean(true);
        payload.byte(b'f');
        payload.u8(1);
        payload.open_property_list();
        payload.close_property_list();
    }

    fn recording_entry(payload: &mut Payload, index: u32, device: u32, corked: bool) {
        use crate::sound::wire::NORMAL_VOLUME;
        stream_opening(payload, index, device);
        payload.usec(0);
        payload.usec(0);
        payload.string("speex-float-1");
        payload.string("protocol-native.c");
        padding(payload, 1, 16);
        payload.boolean(corked);
        payload.cvolume(&[NORMAL_VOLUME, NORMAL_VOLUME]);
        payload.boolean(false);
        payload.boolean(true);
        payload.boolean(true);
        payload.byte(b'f');
        payload.u8(1);
        payload.open_property_list();
        payload.close_property_list();
    }

    fn length_of(build: impl FnOnce(&mut Payload)) -> usize {
        let mut payload = Payload::new();
        build(&mut payload);
        payload.bytes().len()
    }

    type Delivered = (Vec<Packet>, Vec<(u32, crate::sound::protocol::StreamInfo)>);

    /// Drives `receive_with` over `script` using `read_size(delivered)`, draining stream
    /// descriptions after each call like a host until exhausted.
    fn deliver(
        script: &[u8],
        awaiting: &mut std::collections::VecDeque<u32>,
        lists: &mut super::StreamLists,
        incoming: &mut Vec<u8>,
        mut read_size: impl FnMut(usize, usize) -> usize,
        mut after_call: impl FnMut(&[u8], &[(u32, crate::sound::protocol::StreamInfo)]),
    ) -> std::io::Result<Delivered> {
        let mut position = 0;
        let mut packets = Vec::new();
        let mut entries = Vec::new();
        loop {
            let before = position;
            let batch = Connection::receive_with(incoming, awaiting, lists, |chunk| {
                if position == script.len() {
                    return Err(std::io::ErrorKind::WouldBlock.into());
                }
                let count = read_size(position, chunk.len())
                    .min(chunk.len())
                    .min(script.len() - position);
                chunk[..count].copy_from_slice(&script[position..position + count]);
                position += count;
                Ok(count)
            })?;
            assert!(position - before <= super::RECEIVE_BYTES);
            let taken = std::mem::take(&mut lists.entries);
            after_call(incoming, &taken);
            let quiet = batch.is_empty() && taken.is_empty();
            packets.extend(batch);
            entries.extend(taken);
            if position == script.len() && before == position && quiet {
                return Ok((packets, entries));
            }
        }
    }

    /// Verifies oversized stream lists decode one entry at a time across every opening split, emit
    /// the empty reply last, and buffer at most one description plus one read.
    #[test]
    fn a_long_stream_list_is_read_one_stream_at_a_time_at_every_split() {
        use crate::sound::command::StreamKind;
        let mut list = Payload::new();
        let mut largest = 0;
        let mut at = 0;
        for index in 0..3_000 {
            playback_entry(&mut list, index, 1, 2_100);
            largest = largest.max(list.bytes().len() - at);
            at = list.bytes().len();
        }
        assert!(list.bytes().len() > super::MAX_PACKET_BYTES + super::MAX_PACKET_BYTES / 2);
        let mut script = server_packet(COMMAND_REPLY, LIST_TAG, &list);
        let mut after = Payload::new();
        after.u32(5);
        script.extend(server_packet(COMMAND_REPLY, LIST_TAG + 1, &after));

        let opening = HEADER_BYTES + super::COMMAND_AND_TAG_BYTES;
        for split in (1..=opening).map(Some).chain([None]) {
            let mut awaiting = [LIST_TAG, LIST_TAG + 1].into();
            let mut lists = list_state(StreamKind::Playback);
            let mut incoming = Vec::new();
            let (packets, entries) = deliver(
                &script,
                &mut awaiting,
                &mut lists,
                &mut incoming,
                |position, room| match split {
                    Some(split) if position < split => split - position,
                    _ => room,
                },
                |incoming, _| assert!(incoming.len() <= largest + super::RECEIVE_BYTES),
            )
            .unwrap();
            assert_eq!(entries.len(), 3_000, "split {split:?}");
            for (expected, (tag, stream)) in entries.iter().enumerate() {
                assert_eq!(*tag, LIST_TAG);
                assert_eq!(stream.index as usize, expected);
            }
            assert_eq!(packets.len(), 2);
            assert_eq!(
                (packets[0].command, packets[0].tag, packets[0].payload.len()),
                (COMMAND_REPLY, LIST_TAG, 0)
            );
            assert_eq!(
                (packets[1].tag, &packets[1].payload),
                (LIST_TAG + 1, &after.bytes().to_vec())
            );
            assert!(awaiting.is_empty());
            assert!(lists.asked.is_empty() && lists.reading.is_none());
            assert!(incoming.is_empty());
        }
    }

    /// A description that first fails to read above half the bound is read
    /// once more at the bound, though doubling would carry it past it.
    #[test]
    fn a_description_of_three_mebibytes_is_read_at_the_bound() {
        use crate::sound::command::StreamKind;
        let mut list = Payload::new();
        playback_entry(&mut list, 0, 53, 60_000);
        let first = list.bytes().len();
        assert!(first > 3 * 1024 * 1024 && first < super::MAX_PACKET_BYTES);
        for index in 1..700 {
            playback_entry(&mut list, index, 1, 1_900);
        }
        let script = server_packet(COMMAND_REPLY, LIST_TAG, &list);
        let opening = 5 * super::MAX_PACKET_BYTES / 8;
        let mut incoming = script[..opening].to_vec();
        let mut awaiting = [LIST_TAG].into();
        let mut lists = list_state(StreamKind::Playback);
        let (packets, entries) = deliver(
            &script[opening..],
            &mut awaiting,
            &mut lists,
            &mut incoming,
            |_, room| room,
            |_, _| {},
        )
        .unwrap();
        assert_eq!(entries.len(), 700);
        assert_eq!(entries[0].1.properties.len(), 53);
        assert_eq!(packets.len(), 1);
        assert!(awaiting.is_empty());
    }

    #[test]
    fn an_oversized_or_cut_description_ends_the_reading() {
        use crate::sound::command::StreamKind;
        let mut list = Payload::new();
        playback_entry(&mut list, 0, 1, 100);
        playback_entry(&mut list, 1, 70, 60_000);
        assert!(list.bytes().len() > super::MAX_PACKET_BYTES);
        let script = server_packet(COMMAND_REPLY, LIST_TAG, &list);
        let error = deliver(
            &script,
            &mut [LIST_TAG].into(),
            &mut list_state(StreamKind::Playback),
            &mut Vec::new(),
            |_, room| room,
            |_, _| {},
        )
        .unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
        assert!(error.to_string().contains("more than"), "{error}");

        let mut cut = Payload::new();
        playback_entry(&mut cut, 0, 1, 100);
        playback_entry(&mut cut, 1, 1, 100);
        let mut script = server_packet(COMMAND_REPLY, LIST_TAG, &cut);
        script.truncate(script.len() - 3);
        let body = u32::try_from(script.len() - HEADER_BYTES).unwrap();
        script[..4].copy_from_slice(&body.to_be_bytes());
        let error = deliver(
            &script,
            &mut [LIST_TAG].into(),
            &mut list_state(StreamKind::Playback),
            &mut Vec::new(),
            |_, room| room,
            |_, _| {},
        )
        .unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
        assert!(error.to_string().contains("inside"), "{error}");
    }

    /// A stream description holding an over-long property value is read on
    /// without that property instead of ending the list or the connection.
    #[test]
    fn a_stream_with_an_overlong_text_is_counted_like_any_other() {
        use crate::sound::command::StreamKind;
        let mut list = Payload::new();
        playback_entry(&mut list, 0, 1, 100);
        playback_entry(&mut list, 1, 1, 100_000);
        playback_entry(&mut list, 2, 1, 100);
        let script = server_packet(COMMAND_REPLY, LIST_TAG, &list);

        let mut awaiting = [LIST_TAG].into();
        let mut lists = list_state(StreamKind::Playback);
        let mut incoming = Vec::new();
        let (packets, entries) = deliver(
            &script,
            &mut awaiting,
            &mut lists,
            &mut incoming,
            |_, room| room,
            |_, _| {},
        )
        .unwrap();
        assert_eq!(entries.len(), 3);
        for (expected, (tag, stream)) in entries.iter().enumerate() {
            assert_eq!(*tag, LIST_TAG);
            assert_eq!(stream.index as usize, expected);
        }
        assert_eq!(entries[0].1.properties.len(), 1);
        assert!(entries[1].1.properties.is_empty());
        assert_eq!(entries[2].1.properties.len(), 1);
        assert_eq!(packets.len(), 1);
        assert_eq!(
            (packets[0].command, packets[0].tag, packets[0].payload.len()),
            (COMMAND_REPLY, LIST_TAG, 0)
        );
        assert!(awaiting.is_empty());
        assert!(lists.asked.is_empty() && lists.reading.is_none());
        assert!(incoming.is_empty());
    }

    /// Delivered a byte at a time, a description is tried only as it doubles,
    /// so reading it costs at most about twice its bytes.
    #[test]
    fn a_description_arriving_a_byte_at_a_time_is_tried_only_as_it_doubles() {
        use crate::sound::command::StreamKind;
        let lengths = [
            length_of(|payload| recording_entry(payload, 0, 3, false)),
            length_of(|payload| recording_entry(payload, 1, 3, true)),
        ];
        let mut list = Payload::new();
        recording_entry(&mut list, 0, 3, false);
        recording_entry(&mut list, 1, 3, true);
        let script = server_packet(COMMAND_REPLY, LIST_TAG, &list);
        let mut lists = list_state(StreamKind::Recording);
        let (packets, entries) = deliver(
            &script,
            &mut [LIST_TAG].into(),
            &mut lists,
            &mut Vec::new(),
            |_, _| 1,
            |_, _| {},
        )
        .unwrap();
        assert_eq!(entries.len(), 2);
        assert!(!entries[0].1.corked && entries[1].1.corked);
        assert_eq!(entries[1].1.device, 3);
        assert_eq!(packets.len(), 1);
        let bound = |length: usize| length.ilog2() as usize + 2;
        assert!(
            lists.attempts <= bound(lengths[0]) + bound(lengths[1]),
            "{} attempts for descriptions of {lengths:?} bytes",
            lists.attempts
        );
    }

    /// With a stream list asked for, any other packet keeps the packet bound:
    /// it is refused as soon as its command and tag show it is not the list.
    #[test]
    fn another_oversized_packet_is_refused_once_its_tag_is_in() {
        use crate::sound::command::StreamKind;
        let mut script =
            crate::sound::wire::header(super::MAX_PACKET_BYTES + 1, CONTROL_CHANNEL).to_vec();
        let mut opening = Payload::new();
        opening.u32(COMMAND_REPLY);
        opening.u32(LIST_TAG + 1);
        script.extend_from_slice(opening.bytes());
        let mut incoming = Vec::new();
        let mut awaiting = [LIST_TAG, LIST_TAG + 1].into();
        let mut lists = list_state(StreamKind::Playback);
        let mut position = 0;
        let held = script.len() - 1;
        assert!(
            Connection::receive_with(&mut incoming, &mut awaiting, &mut lists, |chunk| {
                if position == held {
                    return Err(std::io::ErrorKind::WouldBlock.into());
                }
                chunk[..held].copy_from_slice(&script[..held]);
                position = held;
                Ok(held)
            })
            .unwrap()
            .is_empty()
        );
        let error = Connection::receive_with(&mut incoming, &mut awaiting, &mut lists, |chunk| {
            chunk[0] = script[held];
            Ok(1)
        })
        .unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
    }

    /// Covers real-socket streaming via `take_stream_entries`, empty lists (reply only), and
    /// refused lists (ordinary error packet).
    #[test]
    fn stream_lists_asked_on_a_nonblocking_connection_come_out_one_stream_at_a_time() {
        use crate::sound::command::StreamKind;
        let (client, mut server) = UnixStream::pair().expect("a socket pair");
        handshake_answers(&mut server, LIST_VERSION);
        let bound = deadline_bound(PATIENCE);
        let mut connection =
            NonblockingConnection::from_stream(client, &CLIENT, LIST_VERSION, &bound)
                .expect("nonblocking handshake");
        let recording = connection.queue_stream_list(StreamKind::Recording).unwrap();
        let playback = connection.queue_stream_list(StreamKind::Playback).unwrap();
        let refused = connection.queue_stream_list(StreamKind::Playback).unwrap();
        connection.flush().unwrap();
        let asked = written(&mut server);
        assert_eq!(
            asked[2..]
                .iter()
                .map(|(command, tag, payload)| (*command, *tag, payload.len()))
                .collect::<Vec<_>>(),
            [
                (
                    crate::sound::protocol::COMMAND_GET_SOURCE_OUTPUT_INFO_LIST,
                    recording,
                    0
                ),
                (
                    crate::sound::protocol::COMMAND_GET_SINK_INPUT_INFO_LIST,
                    playback,
                    0
                ),
                (
                    crate::sound::protocol::COMMAND_GET_SINK_INPUT_INFO_LIST,
                    refused,
                    0
                ),
            ]
        );
        let mut list = Payload::new();
        recording_entry(&mut list, 10, 3, false);
        recording_entry(&mut list, 11, 4, true);
        let mut answers = server_packet(COMMAND_REPLY, recording, &list);
        answers.extend(server_packet(COMMAND_REPLY, playback, &Payload::new()));
        let mut code = Payload::new();
        code.u32(1);
        answers.extend(server_packet(COMMAND_ERROR, refused, &code));
        server.write_all(&answers).unwrap();

        let packets = connection.receive().unwrap();
        let entries = connection.take_stream_entries();
        assert_eq!(
            entries
                .iter()
                .map(|(tag, stream)| (*tag, stream.index, stream.device, stream.corked))
                .collect::<Vec<_>>(),
            [(recording, 10, 3, false), (recording, 11, 4, true)]
        );
        assert_eq!(
            packets
                .iter()
                .map(|packet| (packet.command, packet.tag, packet.payload.len()))
                .collect::<Vec<_>>(),
            [
                (COMMAND_REPLY, recording, 0),
                (COMMAND_REPLY, playback, 0),
                (COMMAND_ERROR, refused, 5),
            ]
        );
        assert!(connection.take_stream_entries().is_empty());
        assert!(connection.inner.awaiting.is_empty());
        assert!(connection.inner.lists.asked.is_empty());
        assert!(!connection.server_may_be_waiting());
    }

    #[test]
    fn server_may_be_waiting_tracks_full_receives_and_oversized_partial_answers() {
        use super::RECEIVE_BYTES;
        use crate::sound::command::StreamKind;

        let (client, mut server) = UnixStream::pair().expect("a socket pair");
        handshake_answers(&mut server, LIST_VERSION);
        let bound = deadline_bound(PATIENCE);
        let mut connection =
            NonblockingConnection::from_stream(client, &CLIENT, LIST_VERSION, &bound)
                .expect("nonblocking handshake");

        let short_tag = connection.queue_stream_list(StreamKind::Recording).unwrap();
        connection.flush().unwrap();
        let _ = written(&mut server);
        let mut short_list = Payload::new();
        recording_entry(&mut short_list, 10, 3, false);
        server
            .write_all(&server_packet(COMMAND_REPLY, short_tag, &short_list))
            .unwrap();
        let packets = connection.receive().unwrap();
        assert_eq!(packets.len(), 1);
        assert_eq!(packets[0].tag, short_tag);
        assert!(!connection.server_may_be_waiting());

        // 2. Oversized stream list: write < `RECEIVE_BYTES` first to verify partial oversized-list
        //    detection independently of `RECEIVE_BYTES` saturation, then saturate and drain.
        let long_tag = connection.queue_stream_list(StreamKind::Recording).unwrap();
        connection.flush().unwrap();
        let _ = written(&mut server);
        let mut long_list = Payload::new();
        let mut index = 100;
        while long_list.bytes().len() <= RECEIVE_BYTES + 4096 {
            recording_entry(&mut long_list, index, 3, false);
            index += 1;
        }
        let framed = server_packet(COMMAND_REPLY, long_tag, &long_list);
        assert!(framed.len() > RECEIVE_BYTES + 4096);

        let first_slice = 256;
        server.write_all(&framed[..first_slice]).unwrap();
        assert!(connection.receive().unwrap().is_empty());
        assert!(
            connection.server_may_be_waiting(),
            "a part-read stream list longer than RECEIVE_BYTES must report behind"
        );

        // Write a chunk large enough to make the next receive consume the full
        // RECEIVE_BYTES budget while still leaving trailing bytes.
        let second_end = first_slice + RECEIVE_BYTES + 128;
        server.write_all(&framed[first_slice..second_end]).unwrap();
        let _ = connection.receive().unwrap();
        assert!(
            connection.server_may_be_waiting(),
            "a receive that consumed its whole RECEIVE_BYTES budget must report behind"
        );

        server.write_all(&framed[second_end..]).unwrap();
        let mut closed = false;
        while !closed {
            let packets = connection.receive().unwrap();
            let _ = connection.take_stream_entries();
            if packets.iter().any(|packet| packet.tag == long_tag) {
                closed = true;
            }
        }
        // Drain once more in case the closing read itself hit RECEIVE_BYTES.
        if connection.server_may_be_waiting() {
            assert!(connection.receive().unwrap().is_empty());
        }
        assert!(
            !connection.server_may_be_waiting(),
            "once the list is complete and the socket is empty, behind must clear"
        );

        // 3. Partial non-list packet > `RECEIVE_BYTES` reports behind via its header length, then
        //    clears once complete.
        let big_tag = connection
            .queue(COMMAND_REPLY + 100, &Payload::new())
            .unwrap();
        connection.flush().unwrap();
        let _ = written(&mut server);
        let mut big_body = Payload::new();
        big_body.raw(&vec![0u8; RECEIVE_BYTES + 512]);
        let big_packet = server_packet(COMMAND_REPLY, big_tag, &big_body);
        server.write_all(&big_packet[..128]).unwrap();
        assert!(connection.receive().unwrap().is_empty());
        assert!(
            connection.server_may_be_waiting(),
            "a part-read non-list packet longer than RECEIVE_BYTES must report behind"
        );
        server.write_all(&big_packet[128..]).unwrap();
        let mut got_big = false;
        while !got_big {
            let packets = connection.receive().unwrap();
            if packets.iter().any(|packet| packet.tag == big_tag) {
                got_big = true;
            }
        }
        if connection.server_may_be_waiting() {
            assert!(connection.receive().unwrap().is_empty());
        }
        assert!(!connection.server_may_be_waiting());
    }
}
