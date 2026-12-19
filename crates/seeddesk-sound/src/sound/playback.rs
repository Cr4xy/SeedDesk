//! Plays into the server's default sink so output follows device changes rather than pinning an
//! unplugged sink. Server requests drive flow control: sending only requested bytes maintains the
//! requested buffer latency instead of starving or running ahead.

use std::io::{self, ErrorKind};
use std::path::Path;
use std::time::{Duration, Instant};

use super::connection::{Client, Closer, Connection, HANDSHAKE_TIMEOUT};
use super::protocol::{
    refusal, CHANNEL_POSITIONS_STEREO, CHANNEL_POSITION_MONO, COMMAND_CREATE_PLAYBACK_STREAM,
    COMMAND_DRAIN_PLAYBACK_STREAM, COMMAND_ERROR, COMMAND_FLUSH_PLAYBACK_STREAM,
    COMMAND_GET_PLAYBACK_LATENCY, COMMAND_PLAYBACK_STREAM_KILLED, COMMAND_REPLY, COMMAND_REQUEST,
    PLAYBACK_VERSION, PROPERTY_LIST_VERSION, SAMPLE_FORMAT_S16LE, STREAM_FLAGS_VERSION,
    STREAM_FORMATS_VERSION, STREAM_PASSTHROUGH_VERSION, STREAM_RELATIVE_VOLUME_VERSION,
    STREAM_SUSPEND_VERSION, STREAM_VOLUME_SET_VERSION,
};
use super::wire::{Payload, Reader, SampleSpec, INVALID_INDEX, NORMAL_VOLUME};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Channels {
    Mono,
    Stereo,
}

impl Channels {
    #[must_use]
    pub const fn count(self) -> usize {
        match self {
            Self::Mono => 1,
            Self::Stereo => 2,
        }
    }

    const fn positions(self) -> &'static [u8] {
        match self {
            Self::Mono => &[CHANNEL_POSITION_MONO],
            Self::Stereo => &CHANNEL_POSITIONS_STEREO,
        }
    }
}

/// Playback stream configuration (`rate`, channels, latency/block, mixer metadata); all streams
/// carry interleaved signed 16-bit little-endian PCM.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StreamSpec {
    pub rate: u32,
    pub channels: Channels,
    /// Target server buffer size (stream latency); setting it too small for a busy machine causes
    /// an audio gap rather than tearing down the stream.
    pub buffer: Duration,
    /// The least the server is asked to accept at a time, which is also the
    /// smallest block a feed is asked to render.
    pub block: Duration,
    /// Whether the server waits for a full buffer before starting: interactive streams start
    /// immediately to avoid latency after quiet gaps, whereas finite sounds using `Playback::drain`
    /// must prebuffer so a short tail isn't held back waiting for more data.
    pub prebuffered: bool,
    pub name: &'static str,
    /// What kind of sound it is — `music`, `video` — where the app says.
    pub role: Option<&'static str>,
}

impl StreamSpec {
    #[must_use]
    pub const fn frame_bytes(&self) -> usize {
        2 * self.channels.count()
    }

    #[must_use]
    pub fn frames_in(&self, span: Duration) -> u32 {
        let frames = span.as_micros() * u128::from(self.rate) / 1_000_000;
        u32::try_from(frames).unwrap_or(u32::MAX).max(1)
    }

    #[must_use]
    pub fn bytes_in(&self, span: Duration) -> u32 {
        self.frames_in(span)
            .saturating_mul(u32::try_from(self.frame_bytes()).unwrap_or(u32::MAX))
    }

    /// Builds stream-creation arguments for protocol `version`, specifying every field explicitly
    /// because server defaults (~250ms buffer) suit file playback rather than interactive audio;
    /// version-gated fields are omitted for older servers.
    #[must_use]
    pub fn create_arguments(&self, version: u32) -> Payload {
        self.create_arguments_at(version, None, &[])
    }

    #[cfg(test)]
    pub(crate) fn create_arguments_with(
        &self,
        version: u32,
        target: Option<(u32, &[u8])>,
        extra: &[(&str, &str)],
    ) -> Payload {
        self.create_arguments_at(version, target, extra)
    }

    fn create_arguments_at(
        &self,
        version: u32,
        target: Option<(u32, &[u8])>,
        extra: &[(&str, &str)],
    ) -> Payload {
        let mut payload = Payload::new();
        payload.sample_spec(SampleSpec {
            format: SAMPLE_FORMAT_S16LE,
            channels: u8::try_from(self.channels.count()).unwrap_or(u8::MAX),
            rate: self.rate,
        });
        payload.channel_map(target.map_or(self.channels.positions(), |(_, map)| map));
        payload.u32(target.map_or(INVALID_INDEX, |(index, _)| index));
        payload.no_string();
        payload.u32(self.bytes_in(self.buffer).saturating_mul(4));
        // Not paused.
        payload.boolean(false);
        payload.u32(self.bytes_in(self.buffer));
        // Must be nonzero (at least 1 frame): prebuf=0 makes PulseAudio advance past idle silence
        // and drop subsequent writes.
        payload.u32(if self.prebuffered {
            self.bytes_in(self.buffer)
        } else {
            u32::try_from(self.frame_bytes()).unwrap_or(u32::MAX)
        });
        payload.u32(self.bytes_in(self.block));
        // Synchronized with no other stream.
        payload.u32(0);
        // Exactly what was rendered: how loud the machine is belongs to the
        // machine's own volume control.
        payload.cvolume(&vec![NORMAL_VOLUME; self.channels.count()]);
        if version >= STREAM_FLAGS_VERSION {
            // Seven stream flags (remap/remix/format/rate/channels/move/variable-rate); left
            // disabled by default so the server can resample and remix to the card's native format.
            for flag in 0..7 {
                // When targeting a specific sink, disable remixing (flag 1) and sink migration
                // (flag 5).
                payload.boolean(target.is_some() && matches!(flag, 1 | 5));
            }
        }
        if version >= PROPERTY_LIST_VERSION {
            // Not muted, and the buffer above is the whole latency rather than
            // a figure to be adjusted.
            payload.boolean(false);
            payload.boolean(false);
            payload.open_property_list();
            payload.property("media.name", self.name);
            if let Some(role) = self.role {
                payload.property("media.role", role);
            }
            for (name, value) in extra {
                payload.property(name, value);
            }
            payload.close_property_list();
        }
        if version >= STREAM_VOLUME_SET_VERSION {
            // The volume above was stated; data is not asked for early.
            payload.boolean(true);
            payload.boolean(false);
        }
        if version >= STREAM_SUSPEND_VERSION {
            // The mute was not set, the sink may suspend, and a suspended sink
            // does not end the stream.
            payload.boolean(false);
            payload.boolean(false);
            payload.boolean(false);
        }
        if version >= STREAM_RELATIVE_VOLUME_VERSION {
            payload.boolean(false);
        }
        if version >= STREAM_PASSTHROUGH_VERSION {
            payload.boolean(false);
        }
        if version >= STREAM_FORMATS_VERSION {
            // No format proposals: the sample specification above is the
            // whole of what this stream is.
            payload.u8(0);
        }
        payload
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Heard {
    /// Written-byte offset currently sounding (bytes read by the server minus output-to-speaker
    /// latency); includes bytes flushed by `Playback::empty`, matching `Playback::written`'s byte
    /// space.
    pub sounding: u64,
    /// When the server's answer arrived, on the connection's clock. The
    /// sound has gone on since at the stream's own rate while `playing`.
    pub at: Instant,
    pub playing: bool,
}

pub struct Playback {
    connection: Connection,
    /// The channel the server gave this stream. Frames are written on it; the
    /// commands stay on the control channel.
    channel: u32,
    /// How many bytes the server has asked for and this client has not sent.
    credit: usize,
    frame: usize,
    block: usize,
    buffered: Duration,
    prebuffered: bool,
    draining: Option<u32>,
    /// Every byte written on the stream, those thrown away by an emptying
    /// included.
    written: u64,
    per_second: u64,
    /// The question where the sound stands that has not been answered yet:
    /// its tag, and how many bytes had been written when it was asked.
    asking: Option<(u32, u64)>,
    asked: Option<Instant>,
    heard: Option<Heard>,
    emptying: Option<u32>,
}

impl Playback {
    pub fn open(socket: &Path, client: &Client, spec: &StreamSpec) -> io::Result<Self> {
        let connection = Connection::open(socket, client, PLAYBACK_VERSION, HANDSHAKE_TIMEOUT)?;
        Self::create(connection, spec)
    }

    pub(crate) fn create(connection: Connection, spec: &StreamSpec) -> io::Result<Self> {
        let arguments = spec.create_arguments(connection.version());
        Self::create_with_arguments(connection, spec, arguments)
    }

    pub(crate) fn create_targeted(
        connection: Connection,
        spec: &StreamSpec,
        output: u32,
        map: &[u8],
    ) -> io::Result<Self> {
        if map.len() != spec.channels.count() || output == INVALID_INDEX {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                "invalid channel test destination",
            ));
        }
        let arguments = spec.create_arguments_at(connection.version(), Some((output, map)), &[]);
        Self::create_with_arguments(connection, spec, arguments)
    }

    fn create_with_arguments(
        mut connection: Connection,
        spec: &StreamSpec,
        arguments: Payload,
    ) -> io::Result<Self> {
        let tag = connection.request(COMMAND_CREATE_PLAYBACK_STREAM, &arguments)?;
        let answer = connection.await_answer(tag)?;
        let mut reader = Reader::over(&answer.payload);
        let channel = reader.u32()?;
        // The stream's own index, which this client never names anything by.
        reader.u32()?;
        let credit = usize::try_from(reader.u32()?).unwrap_or(usize::MAX);
        Ok(Self {
            connection,
            channel,
            credit,
            frame: spec.frame_bytes(),
            block: usize::try_from(spec.bytes_in(spec.block)).unwrap_or(usize::MAX),
            buffered: spec.buffer.saturating_mul(4),
            prebuffered: spec.prebuffered,
            draining: None,
            written: 0,
            per_second: u64::from(spec.rate) * spec.frame_bytes() as u64,
            asking: None,
            asked: None,
            heard: None,
            emptying: None,
        })
    }

    #[must_use]
    pub const fn wanted(&self) -> usize {
        self.credit - self.credit % self.frame
    }

    #[must_use]
    pub const fn block(&self) -> usize {
        self.block
    }

    pub fn set_wait(&self, wait: Duration) -> io::Result<()> {
        self.connection.set_wait(wait)
    }

    pub fn write(&mut self, frames: &[u8]) -> io::Result<()> {
        if frames.is_empty() {
            return Ok(());
        }
        self.connection.write_frames(self.channel, frames)?;
        self.credit = self.credit.saturating_sub(frames.len());
        self.written = self.written.saturating_add(frames.len() as u64);
        Ok(())
    }

    /// Every byte written on the stream so far, those an emptying threw
    /// away included.
    #[must_use]
    pub const fn written(&self) -> u64 {
        self.written
    }

    /// Flushes all unplayed buffered bytes on the server (used on seek/jump so the next write is
    /// heard next); the server re-requests credit for the discarded bytes.
    /// # Errors: When the server has stopped reading.
    pub fn empty(&mut self) -> io::Result<()> {
        let mut channel = Payload::new();
        channel.u32(self.channel);
        let tag = self
            .connection
            .request(COMMAND_FLUSH_PLAYBACK_STREAM, &channel)?;
        self.emptying = Some(tag);
        Ok(())
    }

    /// Queries playback position unless a query is already in flight or `every` has not elapsed;
    /// the reply arrives via `Self::listen` and is consumed once with `Self::take_heard`.
    /// # Errors: When the server has stopped reading.
    pub fn ask_where(&mut self, every: Duration) -> io::Result<()> {
        let now = self.connection.now();
        if self.asking.is_some()
            || self
                .asked
                .is_some_and(|asked| now.saturating_duration_since(asked) < every)
        {
            return Ok(());
        }
        let mut arguments = Payload::new();
        arguments.u32(self.channel);
        // The client's own time, which the server says back and this client
        // never reads: the server's latency is what it measured itself.
        arguments.timeval(0, 0);
        let tag = self
            .connection
            .request(COMMAND_GET_PLAYBACK_LATENCY, &arguments)?;
        self.asking = Some((tag, self.written));
        self.asked = Some(now);
        Ok(())
    }

    pub fn take_heard(&mut self) -> Option<Heard> {
        self.heard.take()
    }

    /// Computes `Heard::sounding` from `written` and the server's latency reply: flushing resets
    /// the server's write count to its read count and silence underruns advance it forward, so
    /// queued-unplayed bytes lie between those two counts and output latency is what has left them
    /// but not reached the speakers.
    fn hear_where(&mut self, payload: &[u8], written: u64) -> io::Result<()> {
        let mut reader = Reader::over(payload);
        let latency = reader.usec()?;
        // The latency of a source, which a playback stream has none of.
        reader.usec()?;
        let playing = reader.boolean()?;
        reader.timeval()?;
        reader.timeval()?;
        let held = i128::from(reader.s64()?);
        let read = i128::from(reader.s64()?);
        let unheard = i128::from(latency) * i128::from(self.per_second) / 1_000_000;
        let sounding = i128::from(written) - (held - read) - unheard;
        let sounding = u64::try_from(sounding.max(0)).map_or(written, |byte| byte.min(written));
        let frame = self.frame as u64;
        self.heard = Some(Heard {
            sounding: sounding - sounding % frame.max(1),
            at: self.connection.now(),
            playing,
        });
        Ok(())
    }

    /// Reads server packets up to the stream's wait timeout and folds credit requests; timing out
    /// with nothing received is normal when the server has all it asked for.
    /// # Errors: When the connection closes, or the server ends the stream or refuses a drain.
    pub fn listen(&mut self) -> io::Result<()> {
        for packet in self.connection.receive()? {
            match packet.command {
                COMMAND_REQUEST => {
                    let mut reader = Reader::over(&packet.payload);
                    if reader.u32()? == self.channel {
                        let bytes = usize::try_from(reader.u32()?).unwrap_or(usize::MAX);
                        self.credit = self.credit.saturating_add(bytes);
                    }
                }
                COMMAND_PLAYBACK_STREAM_KILLED => {
                    if Reader::over(&packet.payload).u32()? == self.channel {
                        return Err(io::Error::new(
                            ErrorKind::ConnectionAborted,
                            "the sound server ended this stream",
                        ));
                    }
                }
                COMMAND_REPLY if Some(packet.tag) == self.draining => self.draining = None,
                COMMAND_REPLY if self.asking.is_some_and(|(tag, _)| tag == packet.tag) => {
                    if let Some((_, written)) = self.asking.take() {
                        self.hear_where(&packet.payload, written)?;
                    }
                }
                // A server that will not say where the sound stands leaves
                // the app to keep time by its own clock; one that will not
                // empty the stream plays out the little it holds.
                COMMAND_ERROR if self.asking.is_some_and(|(tag, _)| tag == packet.tag) => {
                    self.asking = None;
                }
                COMMAND_REPLY | COMMAND_ERROR if Some(packet.tag) == self.emptying => {
                    self.emptying = None;
                }
                COMMAND_ERROR if Some(packet.tag) == self.draining => {
                    return Err(io::Error::other(format!(
                        "the sound server would not finish the sound: {}",
                        refusal(packet.error_code())
                    )));
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// Waits until all written audio has played, preventing tail truncation on close.
    /// # Errors: When `!prebuffered` (server never reports drain completion), connection ends,
    /// server refuses, or drain exceeds timeout.
    pub fn drain(&mut self) -> io::Result<()> {
        if !self.prebuffered {
            return Err(io::Error::new(
                ErrorKind::Unsupported,
                "a stream that starts at once is never known to have played out",
            ));
        }
        let mut channel = Payload::new();
        channel.u32(self.channel);
        let tag = self
            .connection
            .request(COMMAND_DRAIN_PLAYBACK_STREAM, &channel)?;
        self.draining = Some(tag);
        let deadline = self
            .connection
            .deadline_after(self.buffered + self.connection.patience());
        while self.draining.is_some() {
            if self.connection.expired(deadline) {
                return Err(io::Error::new(
                    ErrorKind::TimedOut,
                    "the sound server never said the sound had finished",
                ));
            }
            self.listen()?;
        }
        Ok(())
    }

    pub(crate) fn closer(&self) -> io::Result<Closer> {
        self.connection.closer()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    #[test]
    fn a_channel_test_names_its_output_and_forbids_remix_and_migration() {
        let spec = StreamSpec {
            channels: Channels::Mono,
            ..MUSIC
        };
        let payload = spec.create_arguments_at(35, Some((8, &[2])), &[]);
        let mut fields = Reader::over(payload.bytes());
        assert_eq!(fields.sample_spec().unwrap().channels, 1);
        assert_eq!(fields.channel_map().unwrap(), [2]);
        assert_eq!(fields.u32().unwrap(), 8);
        assert_eq!(fields.string().unwrap(), None);
        fields.u32().unwrap();
        fields.boolean().unwrap();
        for _ in 0..4 {
            fields.u32().unwrap();
        }
        assert_eq!(fields.cvolume().unwrap(), [NORMAL_VOLUME]);
        let flags: Vec<_> = (0..7).map(|_| fields.boolean().unwrap()).collect();
        assert_eq!(flags, [false, true, false, false, false, true, false]);
    }

    use super::{Channels, Playback, StreamSpec};
    use crate::sound::connection::tests::{opened, server_packet, written};
    use crate::sound::protocol::{
        COMMAND_CREATE_PLAYBACK_STREAM, COMMAND_DRAIN_PLAYBACK_STREAM, COMMAND_ERROR,
        COMMAND_FLUSH_PLAYBACK_STREAM, COMMAND_GET_PLAYBACK_LATENCY,
        COMMAND_PLAYBACK_STREAM_KILLED, COMMAND_REPLY, COMMAND_REQUEST, PLAYBACK_VERSION,
    };
    use crate::sound::wire::{Payload, Reader, INVALID_INDEX, NORMAL_VOLUME};
    use std::io::Write;
    use std::os::unix::net::UnixStream;
    use std::time::Duration;

    /// A stereo music stream matching the original playback wire shape.
    pub const MUSIC: StreamSpec = StreamSpec {
        rate: 44_100,
        channels: Channels::Stereo,
        buffer: Duration::from_millis(40),
        block: Duration::from_millis(10),
        prebuffered: false,
        name: "Fixture music",
        role: Some("music"),
    };

    pub const CHIME: StreamSpec = StreamSpec {
        channels: Channels::Mono,
        prebuffered: true,
        name: "Chime",
        role: None,
        ..MUSIC
    };

    pub const CHANNEL: u32 = 5;

    /// What a server answers a stream it created: its channel, its index and
    /// how much it wants first.
    pub fn created(server: &mut UnixStream, tag: u32, wanted: u32) {
        let mut answer = Payload::new();
        answer.u32(CHANNEL);
        answer.u32(17);
        answer.u32(wanted);
        server
            .write_all(&server_packet(COMMAND_REPLY, tag, &answer))
            .expect("the stream's answer");
    }

    pub fn request(server: &mut UnixStream, bytes: u32) {
        let mut arguments = Payload::new();
        arguments.u32(CHANNEL);
        arguments.u32(bytes);
        server
            .write_all(&server_packet(COMMAND_REQUEST, u32::MAX, &arguments))
            .expect("a request");
    }

    fn stands(latency_micros: u64, held: i64, read: i64) -> Vec<u8> {
        let mut answer = Payload::new();
        answer.usec(latency_micros);
        answer.usec(0);
        answer.boolean(true);
        answer.timeval(0, 0);
        answer.timeval(12, 34);
        answer.s64(held);
        answer.s64(read);
        // A server of version 13 or later says how long the stream has been
        // short of sound and how long it has played, which nobody reads.
        answer.u64(0);
        answer.u64(0);
        answer.bytes().to_vec()
    }

    pub fn where_it_stands(
        server: &mut UnixStream,
        tag: u32,
        latency_micros: u64,
        held: i64,
        read: i64,
    ) {
        let mut answer = Payload::new();
        answer.raw(&stands(latency_micros, held, read));
        server
            .write_all(&server_packet(COMMAND_REPLY, tag, &answer))
            .expect("the answer");
    }

    pub fn stream(spec: &StreamSpec, wanted: u32) -> (Playback, UnixStream) {
        let (connection, mut server) = opened(PLAYBACK_VERSION, PLAYBACK_VERSION);
        created(&mut server, 2, wanted);
        let playback = Playback::create(connection, spec).expect("the stream");
        playback
            .set_wait(Duration::from_millis(1))
            .expect("a short wait");
        (playback, server)
    }

    #[test]
    fn a_span_is_a_whole_number_of_frames_and_never_none() {
        assert_eq!(MUSIC.frames_in(Duration::from_secs(1)), 44_100);
        assert_eq!(MUSIC.bytes_in(Duration::from_secs(1)), 44_100 * 4);
        assert_eq!(MUSIC.bytes_in(MUSIC.block) % MUSIC.frame_bytes() as u32, 0);
        assert!(MUSIC.frames_in(Duration::from_nanos(1)) >= 1);
        let mono = StreamSpec {
            channels: Channels::Mono,
            ..MUSIC
        };
        assert_eq!(mono.frame_bytes(), 2);
        assert_eq!(mono.bytes_in(Duration::from_secs(1)), 44_100 * 2);
    }

    /// The bytes every playback client writes, written out value by value. It
    /// waits for one stereo frame: a server plays on through a stream that
    /// waits for nothing, whether or not there is anything to play.
    fn value_by_value(spec: &StreamSpec) -> Vec<u8> {
        let mut payload = Payload::new();
        payload.byte(b'a');
        payload.byte(3);
        payload.byte(2);
        let mut bytes = payload.bytes().to_vec();
        bytes.extend_from_slice(&spec.rate.to_be_bytes());
        let mut payload = Payload::new();
        payload.byte(b'm');
        payload.byte(2);
        payload.byte(1);
        payload.byte(2);
        payload.u32(INVALID_INDEX);
        payload.no_string();
        payload.u32(spec.bytes_in(spec.buffer) * 4);
        payload.boolean(false);
        payload.u32(spec.bytes_in(spec.buffer));
        payload.u32(4);
        payload.u32(spec.bytes_in(spec.block));
        payload.u32(0);
        payload.cvolume(&[NORMAL_VOLUME; 2]);
        for _ in 0..7 {
            payload.boolean(false);
        }
        payload.boolean(false);
        payload.boolean(false);
        payload.open_property_list();
        payload.property("media.name", spec.name);
        payload.property("media.role", spec.role.expect("a role"));
        payload.close_property_list();
        payload.boolean(true);
        for _ in 0..6 {
            payload.boolean(false);
        }
        payload.byte(b'B');
        payload.byte(0);
        bytes.extend_from_slice(payload.bytes());
        bytes
    }

    #[test]
    fn a_stream_is_asked_for_in_these_very_bytes_and_waits_for_its_first_frame() {
        assert_eq!(
            MUSIC.create_arguments(PLAYBACK_VERSION).bytes(),
            value_by_value(&MUSIC)
        );
        let timeline = StreamSpec {
            rate: 48_000,
            buffer: Duration::from_millis(120),
            block: Duration::from_millis(20),
            name: "Timeline",
            role: Some("video"),
            ..MUSIC
        };
        assert_eq!(
            timeline.create_arguments(PLAYBACK_VERSION).bytes(),
            value_by_value(&timeline)
        );
    }

    #[test]
    fn an_older_server_is_asked_only_for_what_its_version_states() {
        let full = MUSIC.create_arguments(PLAYBACK_VERSION).bytes().len();
        let mut previous = full;
        for version in [21, 18, 17, 15, 14, 13, 12] {
            let shorter = MUSIC.create_arguments(version - 1).bytes().len();
            assert!(
                shorter < previous,
                "version {} states less than {version}",
                version - 1
            );
            previous = shorter;
        }
        let alarm = StreamSpec {
            channels: Channels::Mono,
            role: None,
            name: "Countdown",
            ..MUSIC
        };
        let arguments = alarm.create_arguments(PLAYBACK_VERSION);
        let mut reader = Reader::over(arguments.bytes());
        assert_eq!(reader.sample_spec().unwrap().channels, 1);
        assert_eq!(reader.channel_map().unwrap(), vec![0]);
        for _ in 0..8 {
            reader.skip_value().unwrap();
        }
        assert_eq!(reader.cvolume().unwrap(), vec![NORMAL_VOLUME]);
        for _ in 0..9 {
            reader.skip_value().unwrap();
        }
        assert_eq!(
            reader.property_list().unwrap(),
            vec![("media.name".to_owned(), "Countdown".to_owned())]
        );
    }

    #[test]
    fn the_server_s_requests_are_all_that_is_ever_sent() {
        let (mut playback, mut server) = stream(&MUSIC, 6_000);
        let packets = written(&mut server);
        let (command, tag, arguments) = packets.last().expect("the stream was asked for");
        assert_eq!((*command, *tag), (COMMAND_CREATE_PLAYBACK_STREAM, 2));
        assert_eq!(arguments, &MUSIC.create_arguments(PLAYBACK_VERSION).bytes());
        assert_eq!(playback.wanted(), 6_000);
        assert_eq!(playback.block(), 1_764);

        playback.write(&[0u8; 4_000]).expect("frames");
        assert_eq!(playback.wanted(), 2_000);
        request(&mut server, 1_002);
        playback.listen().expect("the request");
        assert_eq!(
            playback.wanted(),
            3_000,
            "only whole frames are wanted, however the server counts"
        );
        // A request for another stream on the same connection is not this
        // one's.
        let mut elsewhere = Payload::new();
        elsewhere.u32(super::tests::CHANNEL + 1);
        elsewhere.u32(9_999);
        server
            .write_all(&server_packet(COMMAND_REQUEST, u32::MAX, &elsewhere))
            .unwrap();
        playback.listen().expect("nothing for this stream");
        assert_eq!(playback.wanted(), 3_000);

        let frames = written(&mut server);
        assert_eq!(frames.len(), 1);
        assert_eq!(
            frames[0].0,
            u32::MAX,
            "frames travel on the stream's channel"
        );
        assert_eq!(frames[0].1, CHANNEL);
        assert_eq!(frames[0].2.len(), 4_000);
    }

    #[test]
    fn a_stream_the_server_ends_or_a_connection_that_closes_ends_the_playback() {
        let (mut playback, mut server) = stream(&MUSIC, 0);
        let mut channel = Payload::new();
        channel.u32(CHANNEL);
        server
            .write_all(&server_packet(
                COMMAND_PLAYBACK_STREAM_KILLED,
                u32::MAX,
                &channel,
            ))
            .unwrap();
        assert!(playback.listen().is_err());

        let (mut playback, server) = stream(&MUSIC, 0);
        drop(server);
        assert!(playback.listen().is_err());
    }

    #[test]
    fn a_stream_that_waits_for_its_buffer_says_so_and_one_that_does_not_cannot_drain() {
        let waits = CHIME.create_arguments(PLAYBACK_VERSION);
        let mut reader = Reader::over(waits.bytes());
        // The shape, the channels, the sink by index and by name, the most it
        // holds and whether it is paused.
        for _ in 0..6 {
            reader.skip_value().unwrap();
        }
        let buffer = reader.u32().unwrap();
        assert_eq!(buffer, CHIME.bytes_in(CHIME.buffer));
        assert_eq!(
            reader.u32().unwrap(),
            buffer,
            "it starts once a buffer is there"
        );

        let (mut playback, _server) = stream(&MUSIC, 4);
        assert_eq!(
            playback.drain().expect_err("no drain").kind(),
            std::io::ErrorKind::Unsupported,
            "a stream that starts at once is never known to have played out"
        );
    }

    #[test]
    fn a_drain_waits_for_the_server_to_say_everything_has_been_played() {
        let (mut playback, mut server) = stream(&CHIME, 4);
        playback.write(&[1, 2, 3, 4]).unwrap();
        // The drain is the third question this connection asks, after the
        // introduction and the stream, and its answer is written before it is
        // asked so that nothing here depends on two threads taking turns.
        server
            .write_all(&server_packet(COMMAND_REPLY, 3, &Payload::new()))
            .unwrap();
        playback.drain().expect("everything was played");
        let packets = written(&mut server);
        let (command, tag, arguments) = packets.last().expect("the drain");
        assert_eq!((*command, *tag), (COMMAND_DRAIN_PLAYBACK_STREAM, 3));
        assert_eq!(Reader::over(arguments).u32().unwrap(), CHANNEL);

        let (mut playback, mut server) = stream(&CHIME, 4);
        let mut code = Payload::new();
        code.u32(5);
        server
            .write_all(&server_packet(COMMAND_ERROR, 3, &code))
            .unwrap();
        assert!(playback.drain().is_err(), "a refused drain is said");
    }

    #[test]
    fn the_sound_sounding_counts_what_the_output_holds_and_an_emptying_threw_away() {
        let (mut playback, mut server) = stream(&MUSIC, 8_000);
        playback.write(&[0u8; 4_000]).unwrap();
        // The third question this connection asks, after the introduction
        // and the stream; its answer is written before it is read.
        playback.ask_where(Duration::ZERO).unwrap();
        // Asked once until it is answered, however often asked.
        playback.ask_where(Duration::ZERO).unwrap();
        // Ten milliseconds of the output's latency are 1,764 bytes of this
        // stream, which the server has read and nobody has heard yet.
        where_it_stands(&mut server, 3, 10_000, 4_000, 3_000);
        playback.listen().unwrap();
        let heard = playback.take_heard().expect("the server said");
        assert_eq!(heard.sounding, 3_000 - 1_764);
        assert!(heard.playing);
        assert_eq!(playback.take_heard(), None, "taken once");

        // Emptied, the server holds 1,000 bytes fewer than were written, and
        // the bytes after them count on from the written ones.
        playback.empty().unwrap();
        playback.write(&[0u8; 400]).unwrap();
        assert_eq!(playback.written(), 4_400);
        server
            .write_all(&server_packet(COMMAND_REPLY, 4, &Payload::new()))
            .unwrap();
        playback.ask_where(Duration::ZERO).unwrap();
        where_it_stands(&mut server, 5, 0, 3_400, 3_200);
        playback.listen().unwrap();
        assert_eq!(
            playback.take_heard().map(|heard| heard.sounding),
            Some(4_200)
        );

        // Not asked again before its interval.
        playback.ask_where(Duration::from_secs(3_600)).unwrap();
        // A server that had played on through silence counts more than was
        // ever written: only what it holds and has not played is ahead of
        // what sounds.
        playback
            .hear_where(&stands(0, 604_672, 600_000), 4_400)
            .unwrap();
        assert_eq!(
            playback.take_heard().map(|heard| heard.sounding),
            Some(0),
            "it has more ahead than was written since"
        );
        playback
            .hear_where(&stands(0, 604_672, 604_272), 4_400)
            .unwrap();
        assert_eq!(
            playback.take_heard().map(|heard| heard.sounding),
            Some(4_000),
            "not the end of everything written"
        );
        playback
            .hear_where(&stands(0, 604_672, 700_000), 4_400)
            .unwrap();
        assert_eq!(
            playback.take_heard().map(|heard| heard.sounding),
            Some(4_400),
            "and never past it"
        );
        let asked: Vec<_> = written(&mut server)
            .into_iter()
            .filter(|(command, _, _)| {
                [COMMAND_GET_PLAYBACK_LATENCY, COMMAND_FLUSH_PLAYBACK_STREAM].contains(command)
            })
            .map(|(command, tag, arguments)| {
                (command, tag, Reader::over(&arguments).u32().unwrap())
            })
            .collect();
        assert_eq!(
            asked,
            [
                (COMMAND_GET_PLAYBACK_LATENCY, 3, CHANNEL),
                (COMMAND_FLUSH_PLAYBACK_STREAM, 4, CHANNEL),
                (COMMAND_GET_PLAYBACK_LATENCY, 5, CHANNEL),
            ]
        );

        // A server that will not say leaves nothing heard and can be asked
        // again.
        let (mut playback, mut server) = stream(&MUSIC, 8_000);
        playback.ask_where(Duration::ZERO).unwrap();
        let mut code = Payload::new();
        code.u32(5);
        server
            .write_all(&server_packet(COMMAND_ERROR, 3, &code))
            .unwrap();
        playback.listen().unwrap();
        assert_eq!(playback.take_heard(), None);
        playback.ask_where(Duration::ZERO).unwrap();
        assert!(written(&mut server)
            .iter()
            .any(|(command, tag, _)| (*command, *tag) == (COMMAND_GET_PLAYBACK_LATENCY, 4)));
    }
}
