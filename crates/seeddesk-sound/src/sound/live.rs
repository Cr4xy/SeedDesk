//! Live playback integration checks against a real sound server: wire-byte snapshots only prove
//! client output didn't change, while a live server proves the server accepts, plays, and names the
//! stream.

use super::connection::real_now;
use std::time::Duration;

use super::connection::tests::CLIENT;
use super::connection::Connection;
use super::playback::{Channels, Playback, StreamSpec};
use super::protocol::{
    read_list, read_playback, COMMAND_GET_SINK_INPUT_INFO_LIST, COMMAND_REPLY, PLAYBACK_VERSION,
    VERSION_LADDER,
};
use super::test_server::{PrivateServer, PATIENCE};
use super::wire::Payload;

const TONE: StreamSpec = StreamSpec {
    rate: 48_000,
    channels: Channels::Stereo,
    buffer: Duration::from_millis(40),
    block: Duration::from_millis(10),
    prebuffered: false,
    name: "Probe tone",
    role: Some("music"),
};

const CHIME: StreamSpec = StreamSpec {
    channels: Channels::Mono,
    prebuffered: true,
    name: "Probe chime",
    role: None,
    ..TONE
};

fn joined(server: &PrivateServer, version: u32) -> Connection {
    Connection::open_with_patience(
        server.socket(),
        &CLIENT,
        version,
        Duration::from_millis(25),
        PATIENCE,
        PATIENCE,
    )
    .expect("the server admits this client")
}

fn ask(connection: &mut Connection, command: u32) -> Vec<u8> {
    let tag = connection
        .request(command, &Payload::new())
        .expect("the question goes out");
    let deadline = real_now() + PATIENCE;
    loop {
        for packet in connection.receive().expect("the connection stays up") {
            if packet.tag == tag {
                assert_eq!(
                    packet.command, COMMAND_REPLY,
                    "the server answered question {command} with a refusal"
                );
                return packet.payload;
            }
        }
        assert!(
            real_now() < deadline,
            "the server never answered question {command}"
        );
    }
}

#[test]
fn a_real_server_plays_a_stream_and_lists_it_by_the_name_it_was_given() {
    let server = PrivateServer::start();
    let mut playback = Playback::create(joined(&server, PLAYBACK_VERSION), &TONE)
        .expect("the server makes the stream");
    assert!(
        playback.wanted() > 0,
        "a stream that buffers nothing before playing is asked for sound at once"
    );

    // Everything the server asks for is given, until it has asked for more
    // than it can hold at once: only a stream it is playing asks again.
    let held = usize::try_from(TONE.bytes_in(TONE.buffer)).expect("a buffer") * 4;
    let block = playback.block();
    let mut given = 0usize;
    let deadline = real_now() + PATIENCE;
    while given <= held {
        while playback.wanted() >= block {
            let frames = vec![0u8; playback.wanted().min(block * 2)];
            playback
                .write(&frames)
                .expect("the server takes what it asked for");
            given += frames.len();
        }
        assert!(real_now() < deadline, "the server stopped asking for sound");
        playback.listen().expect("the stream stays up");
    }

    let mut mixer = joined(&server, VERSION_LADDER[0]);
    let streams = read_list(
        &ask(&mut mixer, COMMAND_GET_SINK_INPUT_INFO_LIST),
        mixer.version(),
        read_playback,
    )
    .expect("the playing streams are readable");
    let ours = streams
        .iter()
        .find(|stream| stream.property("media.name") == Some("Probe tone"))
        .expect("the stream is listed by the name it was given");
    assert_eq!(ours.application(), "Probe");
    assert_eq!(ours.property("media.role"), Some("music"));
    assert_eq!(ours.property("application.id"), Some("org.seeddesk.Probe"));
    assert_eq!(ours.sample_spec.rate, 48_000);
    assert_eq!(ours.sample_spec.channels, 2);
}

#[test]
fn a_real_server_says_when_the_last_of_a_sound_has_been_heard() {
    let server = PrivateServer::start();
    let mut playback = Playback::create(joined(&server, PLAYBACK_VERSION), &CHIME)
        .expect("the server makes the stream");
    let mut left = usize::try_from(CHIME.bytes_in(Duration::from_millis(100))).expect("a sound");
    let deadline = real_now() + PATIENCE;
    while left > 0 {
        let giving = playback.wanted().min(left);
        if giving > 0 {
            playback
                .write(&vec![0u8; giving])
                .expect("the server takes what it asked for");
            left -= giving;
        } else {
            assert!(real_now() < deadline, "the server stopped asking for sound");
            playback.listen().expect("the stream stays up");
        }
    }
    playback
        .drain()
        .expect("the server says when the last of it was heard");
}
