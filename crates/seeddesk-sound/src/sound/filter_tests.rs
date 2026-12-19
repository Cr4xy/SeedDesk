//! What a sandboxed app can and cannot ask of a sound server through the
//! filter in front of it: one that is really running, and for the checks that
//! need the answers' order chosen, one the test plays itself.

use super::{
    SoundFilter, SoundPolicy, COMMAND_CREATE_RECORD_STREAM, COMMAND_GET_SINK_INFO_LIST,
    COMMAND_LOOKUP_SINK, COMMAND_PLAY_SAMPLE, COMMAND_REMOVE_CLIENT_PROPLIST,
    COMMAND_REMOVE_PLAYBACK_STREAM_PROPLIST, COMMAND_REMOVE_RECORD_STREAM_PROPLIST,
    COMMAND_SET_CLIENT_NAME, COMMAND_SET_PLAYBACK_STREAM_BUFFER_ATTR,
    COMMAND_SET_PLAYBACK_STREAM_NAME, COMMAND_SET_RECORD_STREAM_NAME, COMMAND_SET_SINK_INPUT_MUTE,
    COMMAND_STAT, COMMAND_UPDATE_CLIENT_PROPLIST, COMMAND_UPDATE_PLAYBACK_STREAM_PROPLIST,
    COMMAND_UPDATE_RECORD_STREAM_PROPLIST, ERROR_ACCESS, MAX_NAME_BYTES, MAX_OUTSTANDING,
    MAX_VALUE_BYTES, NO_TAG, PROTOCOL_FLAG_MEMFD, PROTOCOL_FLAG_SHM,
};
use crate::sound::connection::tests::{server_packet, CLIENT};
use crate::sound::connection::Connection;
use crate::sound::playback::{Channels, Playback, StreamSpec};
use crate::sound::protocol::{
    read_list, read_playback, COMMAND_AUTH, COMMAND_CREATE_PLAYBACK_STREAM, COMMAND_ERROR,
    COMMAND_GET_SINK_INPUT_INFO_LIST, COMMAND_GET_SOURCE_INFO_LIST, COMMAND_REPLY,
    COMMAND_SET_DEFAULT_SINK, COMMAND_SET_SINK_INPUT_VOLUME, COMMAND_SET_SINK_VOLUME, DEFAULT_SINK,
    PLAYBACK_VERSION, PROPERTY_LIST_VERSION, RECORDING_VOLUME_VERSION, VERSION_LADDER,
};
use crate::sound::recording::{self, Recording};
use crate::sound::test_server::{private_directory, PrivateServer, PATIENCE};
use crate::sound::wire::{
    Payload, Reader, SampleSpec, HEADER_BYTES, INVALID_INDEX, NORMAL_VOLUME, TAG_PROPLIST,
};
use std::io::{Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::time::Duration;

const LOAD_MODULE: u32 = 51;
const EXTENSION: u32 = 87;

const TONE: StreamSpec = StreamSpec {
    rate: 48_000,
    channels: Channels::Stereo,
    buffer: Duration::from_millis(40),
    block: Duration::from_millis(10),
    prebuffered: false,
    name: "Filtered tone",
    role: Some("music"),
};

const LAUNCH: &str = "org.seeddesk.app.test.player_000000000000";

fn policy(recording: bool) -> SoundPolicy {
    SoundPolicy {
        recording,
        launch: LAUNCH.into(),
    }
}

struct Filtered {
    server: PrivateServer,
    filter: SoundFilter,
    directory: std::path::PathBuf,
}

impl Drop for Filtered {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

fn filtered(policy: SoundPolicy) -> Filtered {
    let server = PrivateServer::start();
    let directory = private_directory();
    let filter = SoundFilter::start(&directory.join("s"), server.socket(), policy)
        .expect("the filter listens");
    Filtered {
        server,
        filter,
        directory,
    }
}

fn joined(filtered: &Filtered, version: u32) -> Connection {
    Connection::open_with_patience(
        filtered.filter.socket_path(),
        &CLIENT,
        version,
        Duration::from_millis(25),
        PATIENCE,
        PATIENCE,
    )
    .expect("the filter admits this client")
}

fn refused(connection: &mut Connection, command: u32, arguments: &Payload) -> bool {
    let tag = connection
        .request(command, arguments)
        .expect("the command goes out");
    connection.await_answer(tag).is_err()
}

#[test]
fn an_app_plays_sound_through_the_filter_and_controls_only_its_own_stream() {
    let filtered = filtered(policy(false));
    let mut playback = Playback::create(joined(&filtered, PLAYBACK_VERSION), &TONE)
        .expect("the server makes the stream through the filter");
    assert!(playback.wanted() > 0, "the stream is asked for sound");
    let block = vec![0u8; playback.block()];
    playback.write(&block).expect("the server takes the sound");
    assert_eq!(
        filtered.filter.refused(),
        0,
        "playing needs nothing refused"
    );

    // Another program's stream, or one that does not exist, is not this
    // app's to change.
    let mut other = joined(&filtered, VERSION_LADDER[0]);
    let mut volume = Payload::new();
    volume.u32(0);
    volume.cvolume(&[NORMAL_VOLUME / 2, NORMAL_VOLUME / 2]);
    assert!(refused(&mut other, COMMAND_SET_SINK_INPUT_VOLUME, &volume));
}

#[test]
fn a_mixers_controls_and_other_programs_lists_never_reach_the_server() {
    let filtered = filtered(policy(false));
    let mut connection = joined(&filtered, VERSION_LADDER[0]);

    let mut module = Payload::new();
    module.string("module-null-sink");
    module.string("sink_name=filter_probe");
    assert!(refused(&mut connection, LOAD_MODULE, &module));

    let mut default = Payload::new();
    default.u32(INVALID_INDEX);
    default.string("am_two");
    assert!(refused(&mut connection, COMMAND_SET_DEFAULT_SINK, &default));

    let mut device_volume = Payload::new();
    device_volume.u32(INVALID_INDEX);
    device_volume.string("am_one");
    device_volume.cvolume(&[0, 0]);
    assert!(refused(
        &mut connection,
        COMMAND_SET_SINK_VOLUME,
        &device_volume
    ));

    assert!(refused(
        &mut connection,
        COMMAND_GET_SINK_INPUT_INFO_LIST,
        &Payload::new()
    ));
    let mut extension = Payload::new();
    extension.u32(INVALID_INDEX);
    extension.string("module-stream-restore");
    assert!(refused(&mut connection, EXTENSION, &extension));
    assert!(refused(
        &mut connection,
        COMMAND_GET_SOURCE_INFO_LIST,
        &Payload::new()
    ));
    assert_eq!(filtered.filter.refused(), 6);

    // The connection is still the app's after every refusal.
    let mut playback = Playback::create(joined(&filtered, PLAYBACK_VERSION), &TONE)
        .expect("refusals leave playing alone");
    assert!(playback.wanted() > 0);
    playback
        .write(&vec![0u8; playback.block()])
        .expect("the server takes the sound");
}

#[test]
fn recording_needs_the_declared_capability() {
    let without = filtered(policy(false));
    assert!(
        Recording::create(joined(&without, PLAYBACK_VERSION), b"am_mic").is_err(),
        "an app that declared no recording records nothing"
    );
    assert!(
        Recording::create(joined(&without, PLAYBACK_VERSION), b"am_one.monitor").is_err(),
        "nor does it hear what other programs play"
    );

    let with = filtered(policy(true));
    Recording::create(joined(&with, PLAYBACK_VERSION), b"am_mic")
        .expect("an app that declared recording records from an input");
    assert_eq!(with.filter.refused(), 0);
}

/// A server the test plays itself: one app's connection through the filter,
/// and the filter's own to this server. Every step is the test's, so the
/// answers come in the order it writes them.
struct Scripted {
    app: UnixStream,
    server: UnixStream,
    listener: UnixListener,
    filter: SoundFilter,
    directory: std::path::PathBuf,
}

impl Drop for Scripted {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Packet {
    command: u32,
    tag: u32,
    arguments: Vec<u8>,
}

fn next_packet(stream: &mut UnixStream) -> Packet {
    let mut header = [0u8; HEADER_BYTES];
    stream.read_exact(&mut header).expect("a whole header");
    let length = u32::from_be_bytes(header[..4].try_into().expect("four bytes")) as usize;
    let mut payload = vec![0u8; length];
    stream.read_exact(&mut payload).expect("a whole packet");
    let mut reader = Reader::over(&payload);
    let command = reader.u32().expect("a command");
    let tag = reader.u32().expect("a tag");
    Packet {
        command,
        tag,
        arguments: payload[reader.consumed()..].to_vec(),
    }
}

fn arguments(values: &[u32]) -> Payload {
    let mut payload = Payload::new();
    for value in values {
        payload.u32(*value);
    }
    payload
}

impl Scripted {
    fn silent() -> Self {
        Self::silent_with(policy(false))
    }

    fn silent_with(policy: SoundPolicy) -> Self {
        let directory = private_directory();
        let upstream = directory.join("upstream");
        let listener = UnixListener::bind(&upstream).expect("the scripted server listens");
        let filter = SoundFilter::start(&directory.join("s"), &upstream, policy)
            .expect("the filter listens");
        let (app, server) = Self::connect(&filter, &listener);
        Self {
            app,
            server,
            listener,
            filter,
            directory,
        }
    }

    fn connect(filter: &SoundFilter, listener: &UnixListener) -> (UnixStream, UnixStream) {
        let app = UnixStream::connect(filter.socket_path()).expect("the app connects");
        let (server, _) = listener.accept().expect("the filter connects");
        // Only ever reached by a filter that lost a packet.
        for end in [&app, &server] {
            end.set_read_timeout(Some(PATIENCE))
                .expect("a bounded read");
        }
        (app, server)
    }

    fn joined() -> Self {
        Self::joined_with(policy(false), PLAYBACK_VERSION)
    }

    fn joined_with(policy: SoundPolicy, version: u32) -> Self {
        let mut scripted = Self::silent_with(policy);
        scripted.handshake(version);
        scripted
    }

    fn handshake(&mut self, version: u32) {
        let version = arguments(&[version]);
        self.asks(COMMAND_AUTH, 0, &version);
        let asked = self.forwarded();
        self.answers(COMMAND_REPLY, asked.tag, &version);
        assert_eq!(self.answered().tag, 0);
    }

    /// Opens another connection as the active one and returns the earlier connection's streams so
    /// it stays open while the caller holds them.
    fn another_connection(&mut self, version: u32) -> (UnixStream, UnixStream) {
        let (app, server) = Self::connect(&self.filter, &self.listener);
        let earlier = (
            std::mem::replace(&mut self.app, app),
            std::mem::replace(&mut self.server, server),
        );
        self.handshake(version);
        earlier
    }

    fn ended(&mut self) -> bool {
        let mut byte = [0u8; 1];
        [&mut self.server, &mut self.app]
            .into_iter()
            .all(|end| end.read(&mut byte).is_ok_and(|read| read == 0))
    }

    fn asks(&mut self, command: u32, tag: u32, arguments: &Payload) {
        self.app
            .write_all(&server_packet(command, tag, arguments))
            .expect("the app asks");
    }

    fn forwarded(&mut self) -> Packet {
        next_packet(&mut self.server)
    }

    fn answers(&mut self, command: u32, tag: u32, arguments: &Payload) {
        self.server
            .write_all(&server_packet(command, tag, arguments))
            .expect("the server answers");
    }

    fn answered(&mut self) -> Packet {
        next_packet(&mut self.app)
    }

    fn still_works(&mut self) {
        self.asks(COMMAND_STAT, 900, &Payload::new());
        let asked = self.forwarded();
        assert_eq!(asked.command, COMMAND_STAT);
        self.answers(COMMAND_REPLY, asked.tag, &arguments(&[1, 2]));
        assert_eq!(
            self.answered(),
            Packet {
                command: COMMAND_REPLY,
                tag: 900,
                arguments: arguments(&[1, 2]).bytes().to_vec(),
            }
        );
    }
}

#[test]
fn a_reused_tag_never_makes_another_stream_the_apps_own() {
    const CHANNEL: u32 = 0;
    const OWN: u32 = 41;
    const OTHER: u32 = 77;
    const REUSED: u32 = 5;

    let muted = |index: u32| {
        let mut mute = arguments(&[index]);
        mute.boolean(true);
        mute
    };
    for creation_first in [true, false] {
        let mut scripted = Scripted::joined();
        scripted.asks(
            COMMAND_CREATE_PLAYBACK_STREAM,
            REUSED,
            &TONE.create_arguments(PLAYBACK_VERSION),
        );
        let mut buffer = arguments(&[CHANNEL, u32::MAX, OTHER, 0, 0]);
        buffer.boolean(false);
        buffer.boolean(false);
        scripted.asks(COMMAND_SET_PLAYBACK_STREAM_BUFFER_ATTR, REUSED, &buffer);
        let creation = scripted.forwarded();
        let attributes = scripted.forwarded();
        assert_eq!(creation.command, COMMAND_CREATE_PLAYBACK_STREAM);
        assert_eq!(attributes.command, COMMAND_SET_PLAYBACK_STREAM_BUFFER_ATTR);
        assert_eq!(attributes.arguments, buffer.bytes());
        assert_ne!(creation.tag, attributes.tag);
        for tag in [creation.tag, attributes.tag] {
            assert!(tag != 0 && tag != NO_TAG, "the filter chose tag {tag}");
        }

        let mut answers = [
            (creation.tag, arguments(&[CHANNEL, OWN, 0])),
            (attributes.tag, arguments(&[u32::MAX, OTHER, 0, 0])),
        ];
        if !creation_first {
            answers.reverse();
        }
        for (tag, values) in &answers {
            scripted.answers(COMMAND_REPLY, *tag, values);
            assert_eq!(
                scripted.answered(),
                Packet {
                    command: COMMAND_REPLY,
                    tag: REUSED,
                    arguments: values.bytes().to_vec(),
                }
            );
        }

        scripted.asks(COMMAND_SET_SINK_INPUT_MUTE, 6, &muted(OTHER));
        assert_eq!(
            scripted.answered(),
            Packet {
                command: COMMAND_ERROR,
                tag: 6,
                arguments: arguments(&[ERROR_ACCESS]).bytes().to_vec(),
            }
        );
        scripted.asks(COMMAND_SET_SINK_INPUT_MUTE, 7, &muted(OWN));
        let mute = scripted.forwarded();
        assert_eq!(mute.command, COMMAND_SET_SINK_INPUT_MUTE);
        assert_eq!(mute.arguments, muted(OWN).bytes());
        scripted.answers(COMMAND_REPLY, mute.tag, &Payload::new());
        assert_eq!(scripted.answered().tag, 7);
    }
}

#[test]
fn only_the_handshakes_own_answer_is_stripped_of_shared_memory() {
    const REUSED: u32 = 3;
    let offered = arguments(&[PLAYBACK_VERSION | PROTOCOL_FLAG_SHM | PROTOCOL_FLAG_MEMFD]);
    let stripped = arguments(&[PLAYBACK_VERSION]);

    let mut scripted = Scripted::silent();
    scripted.asks(COMMAND_AUTH, REUSED, &offered);
    scripted.asks(COMMAND_STAT, REUSED, &Payload::new());
    let handshake = scripted.forwarded();
    let next = scripted.forwarded();
    assert_eq!(handshake.command, COMMAND_AUTH);
    assert_eq!(handshake.arguments, stripped.bytes());
    assert_eq!(next.command, COMMAND_STAT);
    for (tag, expected) in [(handshake.tag, &stripped), (next.tag, &offered)] {
        scripted.answers(COMMAND_REPLY, tag, &offered);
        assert_eq!(
            scripted.answered(),
            Packet {
                command: COMMAND_REPLY,
                tag: REUSED,
                arguments: expected.bytes().to_vec(),
            }
        );
    }
}

#[test]
fn an_error_naming_no_command_reaches_the_app_unchanged() {
    let mut scripted = Scripted::joined();
    let failed = arguments(&[5]);
    scripted.answers(COMMAND_ERROR, NO_TAG, &failed);
    assert_eq!(
        scripted.answered(),
        Packet {
            command: COMMAND_ERROR,
            tag: NO_TAG,
            arguments: failed.bytes().to_vec(),
        }
    );
    scripted.still_works();
}

#[test]
fn an_answer_to_nothing_the_filter_asked_never_reaches_the_app() {
    let mut scripted = Scripted::joined();
    for command in [COMMAND_REPLY, COMMAND_ERROR] {
        scripted.answers(command, 0x00ab_cdef, &arguments(&[0, 12]));
    }
    // What the app reads next is the answer to its own command.
    scripted.still_works();
}

#[test]
fn too_many_unanswered_commands_end_the_connection() {
    let mut scripted = Scripted::joined();
    for tag in 0..u32::try_from(MAX_OUTSTANDING).expect("a small bound") {
        scripted.asks(COMMAND_STAT, tag, &Payload::new());
        assert_eq!(scripted.forwarded().command, COMMAND_STAT);
    }
    scripted.asks(COMMAND_STAT, 0, &Payload::new());
    assert!(scripted.ended());
}

/// Keys a server or session manager acts on, each with a value no server
/// writes itself, so that finding the value anywhere means the app's entry got
/// through.
const STEERING: [(&str, &str); 9] = [
    ("media.class", "Audio/Source"),
    ("priority.session", "4242"),
    ("filter.want", "probe-filter"),
    ("filter.apply", "probe-filter"),
    ("filter.apply.echo-cancel.parameters", "probe-parameters"),
    ("target.object", "probe-target"),
    ("node.name", "probe-node"),
    ("node.force-quantum", "4242"),
    ("application.process.binary", "probe-binary"),
];

fn property_lists(arguments: &[u8]) -> Vec<Vec<(String, String)>> {
    let mut reader = Reader::over(arguments);
    let mut lists = Vec::new();
    while !reader.is_finished() {
        if reader.peek_tag().expect("a value") == TAG_PROPLIST {
            let mut list = reader.property_list().expect("a property list");
            list.sort();
            lists.push(list);
        } else {
            reader.skip_value().expect("a value");
        }
    }
    lists
}

fn entries(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    let mut entries: Vec<_> = pairs
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect();
    entries.sort();
    entries
}

fn stream_list(descriptive: &[(&str, &str)]) -> Vec<(String, String)> {
    let mut all = descriptive.to_vec();
    all.extend([("node.name", LAUNCH), ("application.id", LAUNCH)]);
    entries(&all)
}

fn list_of(payload: &mut Payload, pairs: &[(&str, &str)]) {
    payload.open_property_list();
    for (name, value) in pairs {
        payload.property(name, value);
    }
    payload.close_property_list();
}

fn with_output(body: &Payload, index: u32, name: Option<&str>) -> Payload {
    let bytes = body.bytes();
    let mut reader = Reader::over(bytes);
    for _ in 0..2 {
        reader.skip_value().expect("the stream's format");
    }
    let front = reader.consumed();
    for _ in 0..2 {
        reader.skip_value().expect("the stream's output");
    }
    let back = reader.consumed();
    let mut payload = Payload::new();
    payload.raw(&bytes[..front]);
    payload.u32(index);
    match name {
        Some(name) => payload.string(name),
        None => payload.no_string(),
    }
    payload.raw(&bytes[back..]);
    payload
}

/// The output a playback creation names: its third and fourth values.
fn output_of(arguments: &[u8]) -> (u32, Option<String>) {
    let mut reader = Reader::over(arguments);
    for _ in 0..2 {
        reader.skip_value().expect("the stream's format");
    }
    let index = reader.u32().expect("the output's index");
    let name = reader.string().expect("the output's name");
    (index, name)
}

/// One output as a server of version 13 describes it.
fn described_output(index: u32, name: &str) -> Payload {
    let mut payload = Payload::new();
    payload.u32(index);
    payload.string(name);
    payload.string("Probe output");
    payload.sample_spec(SampleSpec {
        format: 3,
        channels: 2,
        rate: 48_000,
    });
    payload.channel_map(&[1, 2]);
    payload.u32(INVALID_INDEX);
    payload.cvolume(&[NORMAL_VOLUME, NORMAL_VOLUME]);
    payload.boolean(false);
    payload.u32(INVALID_INDEX);
    payload.no_string();
    payload.usec(0);
    payload.string("probe");
    payload.u32(0);
    list_of(&mut payload, &[("device.description", "Probe output")]);
    payload.usec(0);
    payload
}

#[test]
fn a_playback_stream_reaches_the_server_with_only_descriptive_properties_and_the_launchs_names() {
    for version in VERSION_LADDER {
        let mut scripted = Scripted::joined_with(policy(false), version);
        scripted.asks(
            COMMAND_CREATE_PLAYBACK_STREAM,
            1,
            &TONE.create_arguments_with(version, None, &STEERING),
        );
        let creation = scripted.forwarded();
        assert_eq!(creation.command, COMMAND_CREATE_PLAYBACK_STREAM);
        assert_eq!(
            creation.arguments,
            TONE.create_arguments_with(
                version,
                None,
                &[("node.name", LAUNCH), ("application.id", LAUNCH)]
            )
            .bytes(),
            "version {version}"
        );
    }
}

#[test]
fn a_record_stream_reaches_the_server_with_only_descriptive_properties_and_the_launchs_names() {
    for version in VERSION_LADDER
        .into_iter()
        .filter(|version| *version >= RECORDING_VOLUME_VERSION)
    {
        let mut scripted = Scripted::joined_with(policy(true), version);
        scripted.asks(
            COMMAND_CREATE_RECORD_STREAM,
            1,
            &recording::create_arguments(b"am_mic", "Probe recording", "production", &STEERING),
        );
        let creation = scripted.forwarded();
        assert_eq!(creation.command, COMMAND_CREATE_RECORD_STREAM);
        assert_eq!(
            property_lists(&creation.arguments),
            vec![stream_list(&[
                ("media.name", "Probe recording"),
                ("media.role", "production"),
            ])],
            "version {version}"
        );
    }
}

#[test]
fn a_stored_sound_and_every_list_update_keep_only_descriptive_properties() {
    let mut given = vec![("media.name", "Next")];
    given.extend(STEERING);
    let mut scripted = Scripted::joined_with(policy(true), PLAYBACK_VERSION);

    let mut sample = Payload::new();
    sample.u32(INVALID_INDEX);
    sample.no_string();
    sample.u32(NORMAL_VOLUME);
    sample.string("bell");
    let front = sample.bytes().to_vec();
    list_of(&mut sample, &given);
    let mut stream = arguments(&[0, 1]);
    let stream_front = stream.bytes().to_vec();
    list_of(&mut stream, &given);
    let mut client = arguments(&[1]);
    let client_front = client.bytes().to_vec();
    list_of(&mut client, &given);

    let stream_kept = stream_list(&[("media.name", "Next")]);
    let client_kept = entries(&[
        ("media.name", "Next"),
        ("application.name", LAUNCH),
        ("application.id", LAUNCH),
    ]);
    for (command, payload, front, kept) in [
        (COMMAND_PLAY_SAMPLE, &sample, &front, &stream_kept),
        (
            COMMAND_UPDATE_PLAYBACK_STREAM_PROPLIST,
            &stream,
            &stream_front,
            &stream_kept,
        ),
        (
            COMMAND_UPDATE_RECORD_STREAM_PROPLIST,
            &stream,
            &stream_front,
            &stream_kept,
        ),
        (
            COMMAND_UPDATE_CLIENT_PROPLIST,
            &client,
            &client_front,
            &client_kept,
        ),
    ] {
        scripted.asks(command, 1, payload);
        let forwarded = scripted.forwarded();
        assert_eq!(forwarded.command, command);
        assert!(
            forwarded.arguments.starts_with(front),
            "command {command} keeps the values in front of its list"
        );
        assert_eq!(
            property_lists(&forwarded.arguments),
            vec![kept.clone()],
            "command {command}"
        );
    }
}

#[test]
fn a_format_description_keeps_only_its_format_keys() {
    // A version 32 body ends with its number of formats, none.
    let with_formats = |body: &Payload, formats: &[(&str, &str)]| {
        let bytes = body.bytes();
        let mut payload = Payload::new();
        payload.raw(&bytes[..bytes.len() - 2]);
        payload.u8(1);
        payload.open_format_info(1);
        list_of(&mut payload, formats);
        payload
    };
    let mut scripted = Scripted::joined_with(policy(false), VERSION_LADDER[0]);
    scripted.asks(
        COMMAND_CREATE_PLAYBACK_STREAM,
        1,
        &with_formats(
            &TONE.create_arguments(VERSION_LADDER[0]),
            &[
                ("format.sample_format", "\"s16le\""),
                ("format.rate", "48000"),
                ("target.object", "probe-target"),
                ("format.channels", "1"),
                ("format.padding", "extra"),
                ("format.channel_map", "\"front-left,front-right\""),
                ("format.channels", "2"),
                ("node.name", "probe-node"),
            ],
        ),
    );
    let creation = scripted.forwarded();
    assert_eq!(
        creation.arguments,
        with_formats(
            &TONE.create_arguments_with(
                VERSION_LADDER[0],
                None,
                &[("node.name", LAUNCH), ("application.id", LAUNCH)]
            ),
            &[
                ("format.sample_format", "\"s16le\""),
                ("format.rate", "48000"),
                ("format.channel_map", "\"front-left,front-right\""),
                ("format.channels", "2"),
            ],
        )
        .bytes()
    );

    let overlong_map = "m".repeat(MAX_VALUE_BYTES + 1);
    assert_eq!(overlong_map.len(), 1_025);
    scripted.asks(
        COMMAND_CREATE_PLAYBACK_STREAM,
        2,
        &with_formats(
            &TONE.create_arguments(VERSION_LADDER[0]),
            &[
                ("format.rate", "48000"),
                ("format.channel_map", &overlong_map),
                ("format.channels", "2"),
            ],
        ),
    );
    let trimmed = scripted.forwarded();
    assert_eq!(
        trimmed.arguments,
        with_formats(
            &TONE.create_arguments_with(
                VERSION_LADDER[0],
                None,
                &[("node.name", LAUNCH), ("application.id", LAUNCH)]
            ),
            &[("format.rate", "48000"), ("format.channels", "2")],
        )
        .bytes()
    );
}

#[test]
fn every_kept_value_reaches_the_server_cut_to_the_value_bound() {
    let long_title = format!("x{}", "é".repeat(30_000));
    let cut_title = format!("x{}", "é".repeat(511));
    assert_eq!(cut_title.len(), MAX_VALUE_BYTES - 1);
    let long_app = "a".repeat(300);
    let cut_app = "a".repeat(MAX_NAME_BYTES);

    let mut scripted = Scripted::joined_with(policy(true), PLAYBACK_VERSION);
    scripted.asks(
        COMMAND_CREATE_PLAYBACK_STREAM,
        1,
        &TONE.create_arguments_with(
            PLAYBACK_VERSION,
            None,
            &[
                ("media.title", &long_title),
                ("application.name", &long_app),
            ],
        ),
    );
    let creation = scripted.forwarded();
    assert_eq!(creation.command, COMMAND_CREATE_PLAYBACK_STREAM);
    assert_eq!(
        property_lists(&creation.arguments),
        vec![stream_list(&[
            ("media.name", "Filtered tone"),
            ("media.role", "music"),
            ("media.title", &cut_title),
            ("application.name", &cut_app),
        ])]
    );

    let given = [("media.title", long_title.as_str()), ("media.name", "Next")];
    let mut sample = Payload::new();
    sample.u32(INVALID_INDEX);
    sample.no_string();
    sample.u32(NORMAL_VOLUME);
    sample.string("bell");
    let front = sample.bytes().to_vec();
    list_of(&mut sample, &given);
    let mut stream = arguments(&[0, 1]);
    let stream_front = stream.bytes().to_vec();
    list_of(&mut stream, &given);
    let mut client = arguments(&[1]);
    let client_front = client.bytes().to_vec();
    list_of(&mut client, &given);

    let stream_kept = stream_list(&[("media.title", &cut_title), ("media.name", "Next")]);
    let client_kept = entries(&[
        ("media.title", &cut_title),
        ("media.name", "Next"),
        ("application.name", LAUNCH),
        ("application.id", LAUNCH),
    ]);
    for (command, payload, front, kept) in [
        (COMMAND_PLAY_SAMPLE, &sample, &front, &stream_kept),
        (
            COMMAND_UPDATE_PLAYBACK_STREAM_PROPLIST,
            &stream,
            &stream_front,
            &stream_kept,
        ),
        (
            COMMAND_UPDATE_RECORD_STREAM_PROPLIST,
            &stream,
            &stream_front,
            &stream_kept,
        ),
        (
            COMMAND_UPDATE_CLIENT_PROPLIST,
            &client,
            &client_front,
            &client_kept,
        ),
    ] {
        scripted.asks(command, 2, payload);
        let forwarded = scripted.forwarded();
        assert_eq!(forwarded.command, command);
        assert!(
            forwarded.arguments.starts_with(front),
            "command {command} keeps the values in front of its list"
        );
        assert_eq!(
            property_lists(&forwarded.arguments),
            vec![kept.clone()],
            "command {command}"
        );
    }
}

#[test]
fn a_renamed_stream_reaches_the_server_with_its_name_cut() {
    const CHANNEL: u32 = 7;
    let rename_args = |channel: u32, name: Option<&[u8]>| {
        let mut args = arguments(&[channel]);
        match name {
            Some(bytes) => args.string_bytes(bytes),
            None => args.no_string(),
        }
        args
    };
    let long_name = "n".repeat(200 * 1024);
    let cut_name = &long_name[..MAX_VALUE_BYTES];

    let mut scripted = Scripted::joined_with(policy(true), PLAYBACK_VERSION);
    for command in [
        COMMAND_SET_PLAYBACK_STREAM_NAME,
        COMMAND_SET_RECORD_STREAM_NAME,
    ] {
        scripted.asks(
            command,
            1,
            &rename_args(CHANNEL, Some(long_name.as_bytes())),
        );
        let forwarded = scripted.forwarded();
        assert_eq!(forwarded.command, command);
        assert_eq!(
            forwarded.arguments,
            rename_args(CHANNEL, Some(cut_name.as_bytes())).bytes(),
            "command {command}"
        );

        let short = rename_args(CHANNEL, Some(b"Track 1"));
        scripted.asks(command, 2, &short);
        let forwarded = scripted.forwarded();
        assert_eq!(forwarded.command, command);
        assert_eq!(forwarded.arguments, short.bytes(), "command {command}");

        for (tag, rejected) in [(3, Some(b"bad\xffname".as_slice())), (4, None)] {
            scripted.asks(command, tag, &rename_args(CHANNEL, rejected));
            assert_eq!(
                scripted.answered(),
                Packet {
                    command: COMMAND_ERROR,
                    tag,
                    arguments: arguments(&[ERROR_ACCESS]).bytes().to_vec(),
                }
            );
            scripted.still_works();
        }
    }

    let mut playback_only = Scripted::joined_with(policy(false), PLAYBACK_VERSION);
    playback_only.asks(
        COMMAND_SET_RECORD_STREAM_NAME,
        5,
        &rename_args(CHANNEL, Some(b"Mic")),
    );
    assert_eq!(
        playback_only.answered(),
        Packet {
            command: COMMAND_ERROR,
            tag: 5,
            arguments: arguments(&[ERROR_ACCESS]).bytes().to_vec(),
        }
    );
    playback_only.still_works();

    for command in [
        COMMAND_SET_PLAYBACK_STREAM_NAME,
        COMMAND_SET_RECORD_STREAM_NAME,
    ] {
        let mut trailing = Scripted::joined_with(policy(true), PLAYBACK_VERSION);
        let mut extra = rename_args(CHANNEL, Some(b"Track 1"));
        extra.u32(1);
        trailing.asks(command, 6, &extra);
        assert!(trailing.ended(), "command {command}");
    }
}

#[test]
fn a_record_stream_naming_an_overlong_input_is_refused() {
    let mut scripted = Scripted::joined_with(policy(true), PLAYBACK_VERSION);
    let overlong = vec![b's'; MAX_NAME_BYTES + 1];
    assert_eq!(overlong.len(), 257);
    scripted.asks(
        COMMAND_CREATE_RECORD_STREAM,
        1,
        &recording::create_arguments(&overlong, "Probe recording", "production", &[]),
    );
    assert_eq!(
        scripted.answered(),
        Packet {
            command: COMMAND_ERROR,
            tag: 1,
            arguments: arguments(&[ERROR_ACCESS]).bytes().to_vec(),
        }
    );
    scripted.still_works();

    for (tag, source) in [
        (2, "s".repeat(MAX_NAME_BYTES)),
        (3, "@DEFAULT_SOURCE@".to_owned()),
    ] {
        scripted.asks(
            COMMAND_CREATE_RECORD_STREAM,
            tag,
            &recording::create_arguments(source.as_bytes(), "Probe recording", "production", &[]),
        );
        let forwarded = scripted.forwarded();
        assert_eq!(forwarded.command, COMMAND_CREATE_RECORD_STREAM);
        assert_eq!(
            output_of(&forwarded.arguments),
            (INVALID_INDEX, Some(source))
        );
    }
}

#[test]
fn the_connection_is_named_after_the_launch_and_its_streams_after_the_app() {
    let mut scripted = Scripted::joined();
    let mut name = Payload::new();
    list_of(
        &mut name,
        &[
            ("application.name", "Player"),
            ("application.id", "org.example.Player"),
            ("application.icon_name", "player-icon"),
            ("application.process.binary", "probe-binary"),
        ],
    );
    scripted.asks(COMMAND_SET_CLIENT_NAME, 1, &name);
    let named = scripted.forwarded();
    assert_eq!(named.command, COMMAND_SET_CLIENT_NAME);
    assert_eq!(
        property_lists(&named.arguments),
        vec![entries(&[
            ("application.icon_name", "player-icon"),
            ("application.name", LAUNCH),
            ("application.id", LAUNCH),
        ])]
    );

    let own = [("media.name", "Filtered tone"), ("media.role", "music")];
    scripted.asks(
        COMMAND_CREATE_PLAYBACK_STREAM,
        2,
        &TONE.create_arguments(PLAYBACK_VERSION),
    );
    let mut labelled = own.to_vec();
    labelled.push(("application.name", "Player"));
    assert_eq!(
        property_lists(&scripted.forwarded().arguments),
        vec![stream_list(&labelled)],
        "a stream naming no application is labelled with the app's name"
    );

    scripted.asks(
        COMMAND_CREATE_PLAYBACK_STREAM,
        3,
        &TONE.create_arguments_with(PLAYBACK_VERSION, None, &[("application.name", "Own")]),
    );
    let mut named_itself = own.to_vec();
    named_itself.push(("application.name", "Own"));
    assert_eq!(
        property_lists(&scripted.forwarded().arguments),
        vec![stream_list(&named_itself)],
        "a stream keeps the application name it gave itself"
    );
}

#[test]
fn only_an_update_that_replaces_the_whole_list_is_given_the_apps_name() {
    let mut scripted = Scripted::joined();
    let mut name = Payload::new();
    list_of(&mut name, &[("application.name", "Player")]);
    scripted.asks(COMMAND_SET_CLIENT_NAME, 1, &name);
    scripted.forwarded();

    // Set, merge and replace, as the protocol numbers them.
    for (mode, labelled) in [(0, true), (1, false), (2, false)] {
        let mut update = arguments(&[0, mode]);
        list_of(&mut update, &[("media.name", "Next")]);
        scripted.asks(COMMAND_UPDATE_PLAYBACK_STREAM_PROPLIST, 2, &update);
        let mut expected = vec![("media.name", "Next")];
        if labelled {
            expected.push(("application.name", "Player"));
        }
        assert_eq!(
            property_lists(&scripted.forwarded().arguments),
            vec![stream_list(&expected)],
            "mode {mode}"
        );
    }
}

#[test]
fn a_listed_role_passes_and_any_other_is_dropped() {
    let roleless = StreamSpec { role: None, ..TONE };
    let mut scripted = Scripted::joined();
    for (role, kept) in [("phone", true), ("Camera", false)] {
        scripted.asks(
            COMMAND_CREATE_PLAYBACK_STREAM,
            1,
            &roleless.create_arguments_with(PLAYBACK_VERSION, None, &[("media.role", role)]),
        );
        let mut expected = vec![("media.name", "Filtered tone")];
        if kept {
            expected.push(("media.role", role));
        }
        assert_eq!(
            property_lists(&scripted.forwarded().arguments),
            vec![stream_list(&expected)],
            "role {role}"
        );
    }
}

fn created_on(
    scripted: &mut Scripted,
    tag: u32,
    body: &Payload,
    output: (u32, Option<&str>),
) -> (u32, Option<String>) {
    scripted.asks(
        COMMAND_CREATE_PLAYBACK_STREAM,
        tag,
        &with_output(body, output.0, output.1),
    );
    let creation = scripted.forwarded();
    assert_eq!(creation.command, COMMAND_CREATE_PLAYBACK_STREAM);
    output_of(&creation.arguments)
}

#[test]
fn a_stream_keeps_only_an_output_the_server_described_to_the_launch() {
    const VERSION: u32 = PROPERTY_LIST_VERSION;
    const OUTPUT: u32 = 7;
    const NAME: &str = "probe_output";
    let body = TONE.create_arguments(VERSION);
    let default = (INVALID_INDEX, None);
    let mut scripted = Scripted::joined_with(policy(false), VERSION);
    assert_eq!(
        created_on(&mut scripted, 1, &body, (OUTPUT, None)),
        default,
        "an index the server never described"
    );
    assert_eq!(
        created_on(&mut scripted, 2, &body, (INVALID_INDEX, Some(NAME))),
        default,
        "a name the server never described"
    );
    assert_eq!(
        created_on(&mut scripted, 3, &body, (INVALID_INDEX, Some(DEFAULT_SINK))),
        (INVALID_INDEX, Some(DEFAULT_SINK.to_owned())),
        "the default output by its name"
    );

    scripted.asks(COMMAND_GET_SINK_INFO_LIST, 4, &Payload::new());
    let asked = scripted.forwarded();
    assert_eq!(asked.command, COMMAND_GET_SINK_INFO_LIST);
    let mut outputs = described_output(3, "other_output");
    outputs.append(&described_output(OUTPUT, NAME));
    scripted.answers(COMMAND_REPLY, asked.tag, &outputs);
    assert_eq!(
        scripted.answered(),
        Packet {
            command: COMMAND_REPLY,
            tag: 4,
            arguments: outputs.bytes().to_vec(),
        },
        "the list reaches the app unchanged"
    );
    let described = (OUTPUT, None);
    let named = (INVALID_INDEX, Some(NAME.to_owned()));
    assert_eq!(
        created_on(&mut scripted, 5, &body, (OUTPUT, None)),
        described
    );
    assert_eq!(
        created_on(&mut scripted, 6, &body, (INVALID_INDEX, Some(NAME))),
        named
    );

    // Another connection of the same launch finds the same outputs.
    let _first = scripted.another_connection(VERSION);
    assert_eq!(
        created_on(&mut scripted, 7, &body, (OUTPUT, None)),
        described
    );
    assert_eq!(
        created_on(&mut scripted, 8, &body, (INVALID_INDEX, Some(NAME))),
        named
    );
}

#[test]
fn a_looked_up_output_may_be_named() {
    const OUTPUT: u32 = 9;
    const NAME: &str = "looked_up_output";
    let body = TONE.create_arguments(PLAYBACK_VERSION);
    let mut scripted = Scripted::joined();
    let mut lookup = Payload::new();
    lookup.string(NAME);
    scripted.asks(COMMAND_LOOKUP_SINK, 1, &lookup);
    let asked = scripted.forwarded();
    assert_eq!(asked.command, COMMAND_LOOKUP_SINK);
    assert_eq!(asked.arguments, lookup.bytes());
    scripted.answers(COMMAND_REPLY, asked.tag, &arguments(&[OUTPUT]));
    assert_eq!(scripted.answered().tag, 1);
    assert_eq!(
        created_on(&mut scripted, 2, &body, (INVALID_INDEX, Some(NAME))),
        (INVALID_INDEX, Some(NAME.to_owned()))
    );
    assert_eq!(
        created_on(&mut scripted, 3, &body, (OUTPUT, None)),
        (OUTPUT, None)
    );
}

#[test]
fn a_client_older_than_property_lists_is_refused() {
    let mut scripted = Scripted::silent();
    scripted.asks(COMMAND_AUTH, 0, &arguments(&[PROPERTY_LIST_VERSION - 1]));
    assert!(scripted.ended());
}

#[test]
fn a_creation_cut_off_inside_its_property_list_ends_the_connection() {
    let body = TONE.create_arguments(PLAYBACK_VERSION);
    let mut reader = Reader::over(body.bytes());
    while reader.peek_tag().expect("a property list") != TAG_PROPLIST {
        reader.skip_value().expect("a value");
    }
    let mut cut = Payload::new();
    cut.raw(&body.bytes()[..reader.consumed() + 5]);
    let mut scripted = Scripted::joined();
    scripted.asks(COMMAND_CREATE_PLAYBACK_STREAM, 1, &cut);
    assert!(scripted.ended());
}

fn removal_of(channel: Option<u32>, keys: &[&str]) -> Payload {
    let mut payload = Payload::new();
    if let Some(channel) = channel {
        payload.u32(channel);
    }
    for key in keys {
        payload.string(key);
    }
    payload.no_string();
    payload
}

#[test]
fn a_removal_keeps_the_launchs_names_and_removes_every_other_key_in_order() {
    let mut scripted = Scripted::joined_with(policy(true), PLAYBACK_VERSION);
    for (command, channel, launch_keys) in [
        (
            COMMAND_REMOVE_PLAYBACK_STREAM_PROPLIST,
            Some(3),
            ["node.name", "application.id"],
        ),
        (
            COMMAND_REMOVE_RECORD_STREAM_PROPLIST,
            Some(4),
            ["node.name", "application.id"],
        ),
        (
            COMMAND_REMOVE_CLIENT_PROPLIST,
            None,
            ["application.name", "application.id"],
        ),
    ] {
        let [first, second] = launch_keys;
        for (tag, asked, passed) in [
            (
                7,
                removal_of(channel, &[first, "media.title", second, "media.artist"]),
                removal_of(channel, &["media.title", "media.artist"]),
            ),
            (
                8,
                removal_of(channel, &launch_keys),
                removal_of(channel, &[]),
            ),
        ] {
            scripted.asks(command, tag, &asked);
            let forwarded = scripted.forwarded();
            assert_eq!(forwarded.command, command);
            assert_eq!(forwarded.arguments, passed.bytes(), "command {command}");
            scripted.answers(COMMAND_REPLY, forwarded.tag, &Payload::new());
            assert_eq!(
                scripted.answered(),
                Packet {
                    command: COMMAND_REPLY,
                    tag,
                    arguments: Vec::new(),
                },
                "command {command}"
            );
        }
    }
    // A removal whose list never ends cannot be walked to its end.
    let mut unended = Payload::new();
    unended.string("media.title");
    scripted.asks(COMMAND_REMOVE_CLIENT_PROPLIST, 9, &unended);
    assert!(scripted.ended());
}

#[test]
fn a_real_server_files_a_filtered_stream_under_the_launch_with_none_of_its_steering_keys() {
    let filtered = filtered(policy(false));
    let spec = StreamSpec {
        name: "Probe filtered tone",
        ..TONE
    };
    let mut app = joined(&filtered, PLAYBACK_VERSION);
    let creation = app
        .request(
            COMMAND_CREATE_PLAYBACK_STREAM,
            &spec.create_arguments_with(app.version(), None, &STEERING),
        )
        .expect("the creation goes out");
    app.await_answer(creation)
        .expect("the server accepts the rewritten creation");

    // Listed straight from the server, as a mixer of the person's sees it.
    let mut mixer = Connection::open_with_patience(
        filtered.server.socket(),
        &CLIENT,
        VERSION_LADDER[0],
        Duration::from_millis(25),
        PATIENCE,
        PATIENCE,
    )
    .expect("the server admits the mixer");
    let listing = mixer
        .request(COMMAND_GET_SINK_INPUT_INFO_LIST, &Payload::new())
        .expect("the question goes out");
    let listed = mixer
        .await_answer(listing)
        .expect("the server lists its streams");
    let streams = read_list(&listed.payload, mixer.version(), read_playback)
        .expect("the streams are readable");
    let ours = streams
        .iter()
        .find(|stream| stream.property("media.name") == Some(spec.name))
        .expect("the stream is listed by the name it was given");
    assert_eq!(ours.property("application.id"), Some(LAUNCH));
    assert_eq!(
        ours.application(),
        CLIENT.name,
        "the stream is labelled with the name the app gave its connection"
    );
    for (key, value) in STEERING {
        assert_ne!(
            ours.property(key),
            Some(value),
            "the app's {key} reached the server"
        );
    }
}

/// Fills this process's descriptor table, whose limit it lowers first, and
/// returns what fills it. Each test runs in a process of its own, so the
/// lowered limit is the test's alone.
fn fill_descriptors() -> Vec<std::os::fd::OwnedFd> {
    use rustix::process::{getrlimit, setrlimit, Resource, Rlimit};
    let limit = getrlimit(Resource::Nofile);
    let lowered = limit.maximum.map_or(256, |hard| hard.min(256));
    setrlimit(
        Resource::Nofile,
        Rlimit {
            current: Some(lowered),
            maximum: limit.maximum,
        },
    )
    .expect("lower the descriptor limit");
    let source = std::os::fd::OwnedFd::from(
        std::fs::File::open("/dev/null").expect("open a descriptor to copy"),
    );
    let mut held = Vec::new();
    loop {
        match rustix::io::fcntl_dupfd_cloexec(&source, 0) {
            Ok(copy) => held.push(copy),
            Err(error) => {
                assert!(
                    seeddesk_wait::descriptor_limit::is_exhaustion(&error.into()),
                    "the table did not fill: {error}"
                );
                held.push(source);
                return held;
            }
        }
    }
}

/// A filter's loop not yet started, and everything it will need a
/// descriptor for: its listener, the stop it watches, an upstream server that
/// listens at the filter's upstream path, and an app already connected.
struct Unstarted {
    directory: std::path::PathBuf,
    listener: UnixListener,
    stop: UnixStream,
    stopped: UnixStream,
    shared: std::sync::Arc<super::Shared>,
    upstream: UnixListener,
    /// Connected before the loop starts, and kept open.
    _app: UnixStream,
}

impl Unstarted {
    fn new() -> Self {
        let directory = private_directory();
        let upstream_path = directory.join("upstream");
        let upstream = UnixListener::bind(&upstream_path).expect("the upstream listens");
        let listener = UnixListener::bind(directory.join("s")).expect("the filter listens");
        let (stop, stopped) = UnixStream::pair().expect("a stop pair");
        let shared = std::sync::Arc::new(super::Shared {
            upstream: upstream_path,
            policy: policy(false),
            refused: std::sync::Arc::default(),
            outputs: std::sync::Mutex::default(),
        });
        let app = UnixStream::connect(directory.join("s")).expect("the app connects");
        Self {
            directory,
            listener,
            stop,
            stopped,
            shared,
            upstream,
            _app: app,
        }
    }
}

impl Drop for Unstarted {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

fn patience() -> impl Fn() -> Option<Duration> {
    let deadline = crate::sound::connection::real_now() + PATIENCE;
    move || deadline.checked_duration_since(crate::sound::connection::real_now())
}

#[test]
fn a_filter_out_of_descriptors_pauses_and_serves_once_one_frees() {
    let unstarted = Unstarted::new();
    let listener = unstarted.listener.try_clone().expect("copy the listener");
    let stopped = unstarted.stopped.try_clone().expect("copy the stop");
    let shared = std::sync::Arc::clone(&unstarted.shared);
    let held = fill_descriptors();
    // Started only now, so its first accept finds the table full.
    let accepting = std::thread::Builder::new()
        .name("seeddesk-sound-filter".to_owned())
        .spawn(move || super::accept_loop(&listener, &stopped, &shared))
        .expect("start the filter's loop");
    assert!(
        super::listener_pauses::await_pause(&patience()),
        "the filter never paused for want of descriptors"
    );
    drop(held);
    assert!(
        seeddesk_wait::ready(
            &unstarted.upstream,
            seeddesk_wait::Interest::Readable,
            &patience()
        )
        .expect("watch the upstream"),
        "the app's connection never reached the sound server"
    );
    let _server = unstarted.upstream.accept().expect("the filter connected");
    (&unstarted.stop).write_all(b"x").expect("stop the filter");
    accepting.join().expect("the filter's loop ended");
}

#[test]
fn a_stop_ends_a_filter_out_of_descriptors_with_a_connection_waiting() {
    let unstarted = Unstarted::new();
    let listener = unstarted.listener.try_clone().expect("copy the listener");
    let stopped = unstarted.stopped.try_clone().expect("copy the stop");
    let shared = std::sync::Arc::clone(&unstarted.shared);
    // Started before the table fills: its end signal needs descriptors. Its
    // loop waits for the channel, which needs none.
    let (begin, begun) = std::sync::mpsc::channel::<()>();
    let accepting = seeddesk_wait::spawn(
        std::thread::Builder::new().name("seeddesk-sound-filter".to_owned()),
        move || {
            begun.recv().expect("the test begins the loop");
            super::accept_loop(&listener, &stopped, &shared);
        },
    )
    .expect("start the filter's loop");
    let held = fill_descriptors();
    begin.send(()).expect("begin the loop");
    assert!(
        super::listener_pauses::await_pause(&patience()),
        "the filter never paused for want of descriptors"
    );
    // Written, not closed: a close would free a descriptor for the waiting
    // connection.
    (&unstarted.stop).write_all(b"x").expect("stop the filter");
    let ended = accepting.wait(&patience()).expect("watch the loop");
    drop(held);
    assert!(ended, "a stopped filter kept trying its full table");
    accepting.join().expect("the filter's loop ended");
}

#[test]
fn a_server_whose_queue_is_full_ends_the_app_connection_at_once() {
    let directory = private_directory();
    let upstream = directory.join("upstream");
    // Declared before the server's listener, so that in a failing run the
    // listener closes first and wakes a connect stuck on its queue.
    let filter = SoundFilter::start(&directory.join("s"), &upstream, policy(false))
        .expect("the filter listens");
    let server = rustix::net::socket_with(
        rustix::net::AddressFamily::UNIX,
        rustix::net::SocketType::STREAM,
        rustix::net::SocketFlags::CLOEXEC,
        None,
    )
    .expect("a server socket");
    rustix::net::bind(
        &server,
        &rustix::net::SocketAddrUnix::new(&upstream).expect("an upstream address"),
    )
    .expect("the server binds");
    rustix::net::listen(&server, 0).expect("the server listens");
    // The server never accepts: fill its queue until a connect would wait.
    let mut queued = Vec::new();
    loop {
        let waiting = rustix::net::socket_with(
            rustix::net::AddressFamily::UNIX,
            rustix::net::SocketType::STREAM,
            rustix::net::SocketFlags::NONBLOCK | rustix::net::SocketFlags::CLOEXEC,
            None,
        )
        .expect("a waiting socket");
        match rustix::net::connect(
            &waiting,
            &rustix::net::SocketAddrUnix::new(&upstream).expect("an upstream address"),
        ) {
            Ok(()) => queued.push(waiting),
            Err(rustix::io::Errno::AGAIN) => break,
            Err(error) => panic!("fill the server's queue: {error}"),
        }
    }

    let mut app = UnixStream::connect(filter.socket_path()).expect("the app connects");
    app.set_read_timeout(Some(PATIENCE))
        .expect("a bounded read");
    assert_eq!(
        app.read(&mut [0_u8; 1]).expect("the filter answers"),
        0,
        "the filter did not end the app's connection"
    );
    drop(filter);
    drop(server);
    drop(queued);
    let _ = std::fs::remove_dir_all(&directory);
}
