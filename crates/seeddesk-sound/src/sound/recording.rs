//! Native recording positioned on the caller's monotonic consent clock via local request/response
//! midpoints, source latency, and byte indices.
//! Pulse latency civil timestamps are ignored wire fields; PCM is never positioned by process
//! creation or socket arrival.

use super::{
    connection::{Connection, RecordPacket},
    protocol::COMMAND_REPLY,
    wire::{Payload, Reader, SampleSpec, INVALID_INDEX, NORMAL_VOLUME},
};
use std::{collections::VecDeque, io, time::Duration};

const CREATE_RECORD: u32 = 5;
const RECORD_LATENCY: u32 = 57;
const RECORD_KILLED: u32 = 65;
const RECORD_SUSPENDED: u32 = 77;
const RECORD_MOVED: u32 = 79;
pub const RATE: u32 = 48_000;
pub const FRAME_BYTES: u64 = 4;
/// The queue the server is asked to keep for this stream: two seconds.
const BUFFER_BYTES: usize = RATE as usize * FRAME_BYTES as usize * 2;
/// Covers server queue plus PulseAudio's 64 KiB mempool socket buffer (doubled by kernel) ahead of
/// a timing reply.
const BACKLOG_BYTES: usize = BUFFER_BYTES * 2;
const REFRESH_FRAMES: u64 = RATE as u64 * 2;
/// 40 ms tolerance (in frames) for quantized server block-position reporting.
/// Following every latency-reply jitter would needlessly drop or insert small audio slices.
const WITHIN_A_READING: u128 = RATE as u128 / 25;

fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "the sound source supplied no usable sample timing",
    )
}

/// A whole PCM block, on the consent sample grid. A negative position is
/// before consent and must be trimmed, never shifted to consent.
#[derive(Debug)]
pub struct Block {
    pub first_frame: i128,
    pub bytes: Vec<u8>,
}

/// One selected recording source. No source migration, shared-memory packets
/// or automatic reconnection can replace the source the person consented to.
pub struct Recording {
    connection: Connection,
    channel: u32,
    pending: VecDeque<(u64, Vec<u8>)>,
    pending_bytes: usize,
    cursor_bytes: u64,
    origin_frame: Option<i128>,
    anchored_at: u64,
}

/// The arguments that ask a server of version 22 or later for a record stream
/// from `source`, with `extra` written into its property list after its own
/// entries.
pub(crate) fn create_arguments(
    source: &[u8],
    name: &str,
    role: &str,
    extra: &[(&str, &str)],
) -> Payload {
    let mut args = Payload::new();
    args.sample_spec(SampleSpec {
        format: 3,
        channels: 2,
        rate: RATE,
    });
    args.channel_map(&[1, 2]);
    args.u32(INVALID_INDEX);
    args.string_bytes(source);
    args.u32(BUFFER_BYTES as u32);
    args.boolean(false); // uncorked
    args.u32(RATE / 50 * FRAME_BYTES as u32); // 20 ms fragments
    for flag in [false, false, false, false, false, true, false] {
        args.boolean(flag); // do not move to another source
    }
    args.boolean(false); // no peak detection
    args.boolean(true); // include device latency in the buffer request
    args.open_property_list();
    args.property("media.name", name);
    args.property("media.role", role);
    args.property("application.process.id", &std::process::id().to_string());
    for (key, value) in extra {
        args.property(key, value);
    }
    args.close_property_list();
    args.u32(INVALID_INDEX); // no direct sink input
    args.boolean(false); // no early requests
    args.boolean(false); // inhibit automatic suspension normally
    args.boolean(true); // source suspension ends this reader
    args.u8(0); // no alternate formats
    args.cvolume(&[NORMAL_VOLUME; 2]);
    for flag in [false, true, false, false, false] {
        args.boolean(flag);
    }
    args
}

impl Recording {
    /// Reads actual PCM without assigning a consent-clock position. A live
    /// signal meter needs samples, while a recorder still uses `read`.
    pub fn read_samples(&mut self) -> io::Result<Option<Vec<u8>>> {
        if self.pending.is_empty() {
            let Some(packet) = self.connection.receive_recorded()? else {
                return Ok(None);
            };
            self.accept(packet)?;
        }
        Ok(self.pending.pop_front().map(|(_, bytes)| {
            self.pending_bytes -= bytes.len();
            bytes
        }))
    }

    pub fn create(connection: Connection, source: &[u8]) -> io::Result<Self> {
        Self::create_named(connection, source, "Screen recording", "video")
    }

    pub(crate) fn create_named(
        mut connection: Connection,
        source: &[u8],
        name: &str,
        role: &str,
    ) -> io::Result<Self> {
        let version = connection.version();
        if version < 22 || source.is_empty() || source.contains(&0) {
            return Err(invalid());
        }
        let args = create_arguments(source, name, role, &[]);
        let tag = connection.request(CREATE_RECORD, &args)?;
        let deadline = connection.deadline();
        let mut activated_channel = None;
        let reply = loop {
            if let Some(packet) = connection.receive_recorded()? {
                match packet {
                    RecordPacket::Control(reply)
                        if reply.tag == tag && reply.command == COMMAND_REPLY =>
                    {
                        break reply
                    }
                    RecordPacket::Control(event) if event.command == RECORD_SUSPENDED => {
                        // Source activation can send RECORD_SUSPENDED before CREATE_RECORD returns
                        // its channel; defer check until reply.
                        let mut fields = Reader::over(&event.payload);
                        let channel = fields.u32().map_err(|_| invalid())?;
                        let suspended = fields.boolean().map_err(|_| invalid())?;
                        if suspended
                            || !fields.is_empty()
                            || activated_channel.is_some_and(|previous| previous != channel)
                        {
                            return Err(invalid());
                        }
                        activated_channel = Some(channel);
                    }
                    _ => {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "the sound source sent an unexpected packet before creation",
                        ))
                    }
                }
            }
            if connection.expired(deadline) {
                return Err(invalid());
            }
        };
        let mut fields = Reader::over(&reply.payload);
        let channel = fields.u32().map_err(|_| invalid())?;
        fields.u32().map_err(|_| invalid())?; // source output identity
        let maximum = fields.u32().map_err(|_| invalid())?;
        let fragment = fields.u32().map_err(|_| invalid())?;
        let spec = fields.sample_spec().map_err(|_| invalid())?;
        let map = fields.channel_map().map_err(|_| invalid())?;
        fields.u32().map_err(|_| invalid())?;
        let selected = fields.string_bytes().map_err(|_| invalid())?;
        let suspended = fields.boolean().map_err(|_| invalid())?;
        fields.usec().map_err(|_| invalid())?;
        fields.skip_value().map_err(|_| invalid())?; // negotiated format
        if channel == INVALID_INDEX
            || activated_channel.is_some_and(|activated| activated != channel)
            || maximum == 0
            || fragment == 0
            || spec.format != 3
            || spec.channels != 2
            || spec.rate != RATE
            || map != [1, 2]
            || selected != Some(source)
            || suspended
            || !fields.is_empty()
        {
            return Err(invalid());
        }
        Ok(Self {
            connection,
            channel,
            pending: VecDeque::new(),
            pending_bytes: 0,
            cursor_bytes: 0,
            origin_frame: None,
            anchored_at: 0,
        })
    }

    /// Reads one positioned block. `None` is a socket read timeout, so the
    /// owner can observe cancellation without any substituted sample or clock.
    pub fn read(&mut self, mut clock: impl FnMut() -> Duration) -> io::Result<Option<Block>> {
        if self.pending.is_empty() {
            let Some(packet) = self.connection.receive_recorded()? else {
                return Ok(None);
            };
            self.accept(packet)?;
            if self.pending.is_empty() {
                return Ok(None);
            }
        }
        let frames = self.cursor_bytes / FRAME_BYTES;
        if self.origin_frame.is_none() || frames.saturating_sub(self.anchored_at) >= REFRESH_FRAMES
        {
            self.update_timing(&mut clock)?;
        }
        let (position, bytes) = self.pending.pop_front().ok_or_else(invalid)?;
        self.pending_bytes -= bytes.len();
        Ok(Some(Block {
            first_frame: self
                .origin_frame
                .ok_or_else(invalid)?
                .checked_add(i128::from(position / FRAME_BYTES))
                .ok_or_else(invalid)?,
            bytes,
        }))
    }

    fn accept(&mut self, packet: RecordPacket) -> io::Result<()> {
        match packet {
            RecordPacket::Control(packet) => {
                if [RECORD_KILLED, RECORD_MOVED].contains(&packet.command) {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("the sound source changed: command={}", packet.command),
                    ));
                }
                if packet.command == RECORD_SUSPENDED {
                    let mut fields = Reader::over(&packet.payload);
                    let channel = fields.u32().map_err(|_| invalid())?;
                    let suspended = fields.boolean().map_err(|_| invalid())?;
                    if channel != self.channel || suspended || !fields.is_empty() {
                        return Err(io::Error::new(io::ErrorKind::InvalidData, format!(
                            "the sound source suspended or changed: channel={channel}, expected={}, suspended={suspended}", self.channel
                        )));
                    }
                }
            }
            RecordPacket::Audio {
                channel,
                offset,
                flags,
                bytes,
            } => {
                if channel != self.channel
                    || flags != 0
                    || offset < 0
                    || !(offset as u64).is_multiple_of(FRAME_BYTES)
                    || bytes.is_empty()
                    || !(bytes.len() as u64).is_multiple_of(FRAME_BYTES)
                {
                    return Err(io::Error::new(io::ErrorKind::InvalidData, format!(
                        "unusable sound block: channel={channel}, expected={}, offset={offset}, flags={flags}, bytes={}", self.channel, bytes.len()
                    )));
                }
                let position = self
                    .cursor_bytes
                    .checked_add(offset as u64)
                    .ok_or_else(invalid)?;
                self.cursor_bytes = position
                    .checked_add(bytes.len() as u64)
                    .ok_or_else(invalid)?;
                self.pending_bytes = self
                    .pending_bytes
                    .checked_add(bytes.len())
                    .ok_or_else(invalid)?;
                if self.pending_bytes > BACKLOG_BYTES {
                    return Err(io::Error::new(io::ErrorKind::InvalidData, format!(
                        "sound timing backlog exceeds its bound: queued={}, maximum={BACKLOG_BYTES}", self.pending_bytes
                    )));
                }
                self.pending.push_back((position, bytes));
            }
        }
        Ok(())
    }

    fn update_timing(&mut self, clock: &mut impl FnMut() -> Duration) -> io::Result<()> {
        let mut args = Payload::new();
        args.u32(self.channel);
        // A correlation token, echoed by the server, never a civil clock.
        args.timeval(0, 0);
        let sent = clock();
        let tag = self.connection.request(RECORD_LATENCY, &args)?;
        let deadline = self.connection.deadline();
        loop {
            if let Some(packet) = self.connection.receive_recorded()? {
                match packet {
                    RecordPacket::Control(reply) if reply.tag == tag => {
                        if reply.command != COMMAND_REPLY {
                            return Err(invalid());
                        }
                        let received = clock();
                        let mut fields = Reader::over(&reply.payload);
                        let monitor = fields.usec().map_err(|_| invalid())?;
                        let source = fields.usec().map_err(|_| invalid())?;
                        let running = fields.boolean().map_err(|_| invalid())?;
                        let echoed = fields.timeval().map_err(|_| invalid())?;
                        fields.timeval().map_err(|_| invalid())?;
                        let written = fields.s64().map_err(|_| invalid())?;
                        let read = fields.s64().map_err(|_| invalid())?;
                        if !running
                            || echoed != (0, 0)
                            || source == u64::MAX
                            || monitor == u64::MAX
                            || !fields.is_empty()
                            || read < 0
                            || written < read
                            || !(written as u64).is_multiple_of(FRAME_BYTES)
                            || read as u64 != self.cursor_bytes
                        {
                            return Err(io::Error::new(io::ErrorKind::InvalidData, format!(
                                "unusable sound timing: running={running}, source_usec={source}, monitor_usec={monitor}, echo={echoed:?}, written={written}, read={read}, received={}", self.cursor_bytes
                            )));
                        }
                        let anchored = anchor(sent, received, source, monitor, written as u64)?;
                        self.origin_frame = Some(steady(self.origin_frame, anchored));
                        self.anchored_at = self.cursor_bytes / FRAME_BYTES;
                        return Ok(());
                    }
                    other => self.accept(other)?,
                }
            }
            if self.connection.expired(deadline) {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "the sound source did not supply sample timing",
                ));
            }
        }
    }
}

fn steady(held: Option<i128>, anchored: i128) -> i128 {
    held.filter(|held| held.abs_diff(anchored) <= WITHIN_A_READING)
        .unwrap_or(anchored)
}

fn anchor(
    sent: Duration,
    received: Duration,
    source_usec: u64,
    monitor_usec: u64,
    written_bytes: u64,
) -> io::Result<i128> {
    let round_trip = received.checked_sub(sent).ok_or_else(invalid)?;
    let midpoint = sent.checked_add(round_trip / 2).ok_or_else(invalid)?;
    let nanos = i128::try_from(midpoint.as_nanos())
        .map_err(|_| invalid())?
        .checked_add(i128::from(monitor_usec) * 1000)
        .ok_or_else(invalid)?
        .checked_sub(i128::from(source_usec) * 1000)
        .ok_or_else(invalid)?;
    let frames = nanos.checked_mul(i128::from(RATE)).ok_or_else(invalid)?;
    frames
        .checked_add(500_000_000)
        .ok_or_else(invalid)?
        .div_euclid(1_000_000_000)
        .checked_sub(i128::from(written_bytes / FRAME_BYTES))
        .ok_or_else(invalid)
}

/// Appends normalized PCM to a seekable scratch. Missing beginnings and
/// forward gaps are sparse silence; overlap corrections never rewrite samples
/// that have already been accepted, and samples before consent are trimmed.
pub struct ConsentPcm<W> {
    output: W,
    frontier: u64,
}
impl<W: io::Write + io::Seek> ConsentPcm<W> {
    pub fn new(output: W) -> Self {
        Self {
            output,
            frontier: 0,
        }
    }
    pub fn append(&mut self, block: Block) -> io::Result<()> {
        if !(block.bytes.len() as u64).is_multiple_of(FRAME_BYTES) {
            return Err(invalid());
        }
        let frames = i128::from(block.bytes.len() as u64 / FRAME_BYTES);
        let end = block.first_frame.checked_add(frames).ok_or_else(invalid)?;
        let start = block.first_frame.max(i128::from(self.frontier)).max(0);
        if end <= start {
            return Ok(());
        }
        let start_bytes = u64::try_from(start)
            .map_err(|_| invalid())?
            .checked_mul(FRAME_BYTES)
            .ok_or_else(invalid)?;
        let skipped = usize::try_from((start - block.first_frame) * i128::from(FRAME_BYTES))
            .map_err(|_| invalid())?;
        self.output.seek(io::SeekFrom::Start(start_bytes))?;
        self.output.write_all(&block.bytes[skipped..])?;
        self.frontier = u64::try_from(end).map_err(|_| invalid())?;
        Ok(())
    }
    pub fn last_frame(&self) -> u64 {
        self.frontier
    }
    pub fn into_inner(self) -> W {
        self.output
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn signal_reader_returns_actual_pcm_without_requesting_consent_timing() {
        use super::super::wire::header;
        use std::io::Write;
        let (mut recording, mut server) = opened_recording();
        let samples = [i16::MIN.to_le_bytes(), i16::MAX.to_le_bytes()].concat();
        server
            .write_all(&header(samples.len(), recording.channel))
            .unwrap();
        server.write_all(&samples).unwrap();
        assert_eq!(recording.read_samples().unwrap(), Some(samples));
        assert!(recording.origin_frame.is_none());
    }
    fn opened_recording() -> (Recording, std::os::unix::net::UnixStream) {
        opened_recording_with_activation(&[]).unwrap()
    }

    fn opened_recording_with_activation(
        notifications: &[(u32, bool)],
    ) -> io::Result<(Recording, std::os::unix::net::UnixStream)> {
        let (connection, server) = super::super::connection::tests::opened(35, 35);
        created_recording(connection, server, notifications)
    }

    fn created_recording(
        connection: Connection,
        mut server: std::os::unix::net::UnixStream,
        notifications: &[(u32, bool)],
    ) -> io::Result<(Recording, std::os::unix::net::UnixStream)> {
        use super::super::connection::tests::server_packet;
        use std::io::Write;
        for &(channel, suspended) in notifications {
            let mut event = Payload::new();
            event.u32(channel);
            event.boolean(suspended);
            server.write_all(&server_packet(RECORD_SUSPENDED, u32::MAX, &event))?;
        }
        let mut reply = Payload::new();
        reply.u32(4);
        reply.u32(7);
        reply.u32(BUFFER_BYTES as u32);
        reply.u32(1920);
        reply.sample_spec(SampleSpec {
            format: 3,
            channels: 2,
            rate: RATE,
        });
        reply.channel_map(&[1, 2]);
        reply.u32(8);
        reply.string("source");
        reply.boolean(false);
        reply.usec(10_000);
        // PCM format-info: encoding, empty property list.
        reply.byte(b'f');
        reply.u8(1);
        reply.open_property_list();
        reply.close_property_list();
        server
            .write_all(&server_packet(COMMAND_REPLY, 2, &reply))
            .unwrap();
        let recording = Recording::create(connection, b"source")?;
        Ok((recording, server))
    }

    #[test]
    fn source_activation_before_creation_is_validated_against_the_created_channel() {
        for notifications in [&[(4, false)][..], &[(4, false), (4, false)][..]] {
            let (recording, _server) = opened_recording_with_activation(notifications).unwrap();
            assert!(recording.pending.is_empty());
            assert_eq!(recording.channel, 4);
        }
        for notifications in [
            &[(5, false)][..],
            &[(4, true)][..],
            &[(4, false), (5, false)][..],
        ] {
            assert!(opened_recording_with_activation(notifications).is_err());
        }
    }

    #[test]
    fn a_native_wire_reader_places_the_first_sample_at_its_real_offset() {
        use super::super::connection::tests::server_packet;
        use super::super::wire::header;
        use std::io::Write;
        for offset in [0, 350, 1400] {
            let (mut recording, mut server) = opened_recording();
            server.write_all(&header(1920, 4)).unwrap();
            server.write_all(&vec![7; 1920]).unwrap();
            let mut timing = Payload::new();
            timing.usec(0);
            timing.usec(10_000);
            timing.boolean(true);
            timing.timeval(0, 0);
            timing.timeval(u32::MAX, 999_999);
            timing.s64(1920);
            timing.s64(1920);
            server
                .write_all(&server_packet(COMMAND_REPLY, 3, &timing))
                .unwrap();
            let block = recording
                .read(|| Duration::from_millis(offset + 20))
                .unwrap()
                .unwrap();
            assert_eq!(block.first_frame, i128::from(offset) * 48);
            assert_eq!(block.bytes, vec![7; 1920]);
        }
    }

    /// The block that asks for the first timing, and the fragments a server
    /// sends, as the recording asks for them: 10 ms and 20 ms.
    const FIRST: usize = 1920;
    const FRAGMENT: usize = 3840;

    /// Spawns a server thread that sends one initial block plus `fragments` queued fragments before
    /// replying to the first timing request, simulating a lagging server.
    fn behind_by(
        fragments: usize,
    ) -> (
        Recording,
        Vec<u8>,
        std::thread::JoinHandle<io::Result<std::os::unix::net::UnixStream>>,
    ) {
        use super::super::connection::tests::{opened_on_a_stopped_clock, server_packet};
        use super::super::wire::header;
        use std::io::Write;
        let (connection, server) = opened_on_a_stopped_clock(35, 35);
        let (recording, mut server) = created_recording(connection, server, &[]).unwrap();
        let total = FIRST + fragments * FRAGMENT;
        let pcm = (0..total)
            .map(|at| (at / 4 % 251) as u8)
            .collect::<Vec<_>>();
        let mut bytes = Vec::new();
        let mut at = 0;
        for size in std::iter::once(FIRST).chain(std::iter::repeat_n(FRAGMENT, fragments)) {
            bytes.extend(header(size, 4));
            bytes.extend(&pcm[at..at + size]);
            at += size;
        }
        let mut timing = Payload::new();
        timing.usec(0);
        timing.usec(10_000);
        timing.boolean(true);
        timing.timeval(0, 0);
        timing.timeval(u32::MAX, 999_999);
        timing.s64(total as i64);
        timing.s64(total as i64);
        bytes.extend(server_packet(COMMAND_REPLY, 3, &timing));
        let writer = std::thread::spawn(move || {
            server.write_all(&bytes)?;
            Ok(server)
        });
        (recording, pcm, writer)
    }

    #[test]
    fn a_whole_server_queue_ahead_of_the_timing_reply_is_positioned_not_lost() {
        // Besides the queue, a PulseAudio connection holds its doubled 64 KiB
        // socket buffer and the one write the kernel admits past it.
        const CONNECTION_BYTES: usize = 3 * 64 * 1024;
        let fragments = (BUFFER_BYTES + CONNECTION_BYTES).div_ceil(FRAGMENT);
        let (mut recording, pcm, writer) = behind_by(fragments);
        let mut blocks = Vec::new();
        let mut received = 0;
        while received < pcm.len() {
            if let Some(block) = recording.read(|| Duration::from_millis(20)).unwrap() {
                received += block.bytes.len();
                blocks.push(block);
            }
        }
        let _server = writer.join().unwrap().unwrap();
        assert_eq!(
            blocks
                .iter()
                .flat_map(|block| block.bytes.iter().copied())
                .collect::<Vec<_>>(),
            pcm,
            "every sample the server held arrives, once and in order"
        );
        let mut next = blocks[0].first_frame;
        for block in &blocks {
            assert_eq!(block.first_frame, next, "the samples stay contiguous");
            next += (block.bytes.len() as u64 / FRAME_BYTES) as i128;
        }
        // The newest sample was captured 10 ms of source latency before the
        // 20 ms the timing round trip was centred on.
        assert_eq!(next, 480);
    }

    #[test]
    fn a_backlog_beyond_any_server_queue_and_its_connection_is_refused() {
        let (mut recording, _pcm, writer) = behind_by(BACKLOG_BYTES / FRAGMENT + 1);
        let error = loop {
            match recording.read(|| Duration::from_millis(20)) {
                Ok(None) => {}
                Ok(Some(block)) => panic!("a block positioned before its timing: {block:?}"),
                Err(error) => break error,
            }
        };
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(
            error
                .to_string()
                .contains("sound timing backlog exceeds its bound"),
            "{error}"
        );
        // A writer the closed reader stopped short is as finished as one that
        // wrote everything.
        drop(recording);
        let _ = writer.join().unwrap();
    }

    #[test]
    fn unavailable_or_inconsistent_native_timing_does_not_accept_pcm() {
        use super::super::connection::tests::server_packet;
        use super::super::wire::header;
        use std::io::Write;
        for (running, source, echo, written, read) in [
            (false, 10_000, 0, 1920, 1920),
            (true, u64::MAX, 0, 1920, 1920),
            (true, 10_000, 1, 1920, 1920),
            (true, 10_000, 0, 1919, 1920),
            (true, 10_000, 0, 1920, 1916),
        ] {
            let (mut recording, mut server) = opened_recording();
            server.write_all(&header(1920, 4)).unwrap();
            server.write_all(&[7; 1920]).unwrap();
            let mut timing = Payload::new();
            timing.usec(0);
            timing.usec(source);
            timing.boolean(running);
            timing.timeval(echo, 0);
            timing.timeval(u32::MAX, 999_999);
            timing.s64(written);
            timing.s64(read);
            server
                .write_all(&server_packet(COMMAND_REPLY, 3, &timing))
                .unwrap();
            assert_eq!(
                recording
                    .read(|| Duration::from_millis(20))
                    .unwrap_err()
                    .kind(),
                io::ErrorKind::InvalidData
            );
        }
    }

    #[test]
    fn source_changes_and_unpositioned_or_shared_memory_audio_are_refused() {
        for packet in [
            RecordPacket::Control(super::super::connection::Packet {
                command: RECORD_MOVED,
                tag: u32::MAX,
                payload: Vec::new(),
            }),
            RecordPacket::Control(super::super::connection::Packet {
                command: RECORD_SUSPENDED,
                tag: u32::MAX,
                payload: Vec::new(),
            }),
            RecordPacket::Control(super::super::connection::Packet {
                command: RECORD_KILLED,
                tag: u32::MAX,
                payload: Vec::new(),
            }),
            RecordPacket::Audio {
                channel: 5,
                offset: 0,
                flags: 0,
                bytes: vec![0; 4],
            },
            RecordPacket::Audio {
                channel: 4,
                offset: -4,
                flags: 0,
                bytes: vec![0; 4],
            },
            RecordPacket::Audio {
                channel: 4,
                offset: 1,
                flags: 0,
                bytes: vec![0; 4],
            },
            RecordPacket::Audio {
                channel: 4,
                offset: 0,
                flags: 1,
                bytes: vec![0; 4],
            },
            RecordPacket::Audio {
                channel: 4,
                offset: 0,
                flags: 0,
                bytes: vec![0; 3],
            },
        ] {
            let (connection, _server) = super::super::connection::tests::opened(35, 35);
            let mut recording = Recording {
                connection,
                channel: 4,
                pending: VecDeque::new(),
                pending_bytes: 0,
                cursor_bytes: 0,
                origin_frame: None,
                anchored_at: 0,
            };
            assert_eq!(
                recording.accept(packet).unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
            assert!(recording.pending.is_empty());
        }
    }

    #[test]
    fn answers_that_differ_by_themselves_neither_drop_nor_insert_sound() {
        assert_eq!(steady(None, 500), 500);
        for jitter in [-1_920, -5, 0, 5, 1_920] {
            assert_eq!(steady(Some(500), 500 + jitter), 500);
        }
        assert_eq!(steady(Some(500), 500 + 1_921), 2_421, "sound that moved");
    }

    #[test]
    fn sample_timing_uses_only_local_monotonic_anchors_and_device_latency() {
        for offset in [0, 350, 1400] {
            assert_eq!(
                anchor(
                    Duration::from_millis(offset + 20),
                    Duration::from_millis(offset + 20),
                    10_000,
                    0,
                    480 * FRAME_BYTES
                )
                .unwrap(),
                i128::from(offset) * 48
            );
            assert_eq!(
                anchor(
                    Duration::from_millis(offset + 18),
                    Duration::from_millis(offset + 22),
                    10_000,
                    0,
                    480 * FRAME_BYTES
                )
                .unwrap(),
                i128::from(offset) * 48
            );
        }
        assert!(anchor(Duration::from_secs(2), Duration::from_secs(1), 0, 0, 0).is_err());
    }
    #[test]
    fn normalization_trims_preconsent_preserves_gaps_and_never_overwrites_overlap() {
        let mut pcm = ConsentPcm::new(io::Cursor::new(Vec::new()));
        pcm.append(Block {
            first_frame: -1,
            bytes: [1u8; 12].to_vec(),
        })
        .unwrap();
        pcm.append(Block {
            first_frame: 1,
            bytes: [2u8; 12].to_vec(),
        })
        .unwrap();
        pcm.append(Block {
            first_frame: 6,
            bytes: [3u8; 4].to_vec(),
        })
        .unwrap();
        assert_eq!(pcm.last_frame(), 7);
        assert_eq!(
            pcm.into_inner().into_inner(),
            [vec![1; 8], vec![2; 8], vec![0; 8], vec![3; 4]].concat()
        );
    }
}
