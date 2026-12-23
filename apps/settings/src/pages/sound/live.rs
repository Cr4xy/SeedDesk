//! Tests run against an isolated `PrivateServer` (never the host sound server whose volume would be
//! altered) using the installed Pulse provider's server-name expectation.
//! Each rung of `VERSION_LADDER` is spoken in turn so every protocol version's readability is
//! verified rather than guessed.

use std::time::{Duration, Instant};

use seeddesk_app_window::shell::calloop::{channel, EventLoop};
use seeddesk_sound::protocol::{
    peak, percent_of, read_card, read_list, read_playback, read_recording, read_server, read_sink,
    read_source, volume_of, RunState, CARD_VERSION, COMMAND_GET_CARD_INFO_LIST,
    COMMAND_GET_SERVER_INFO, COMMAND_GET_SINK_INFO_LIST, COMMAND_GET_SINK_INPUT_INFO_LIST,
    COMMAND_GET_SOURCE_INFO_LIST, COMMAND_GET_SOURCE_OUTPUT_INFO_LIST, COMMAND_REPLY,
    PROPERTY_LIST_VERSION, VERSION_LADDER,
};
use seeddesk_sound::test_server::{PrivateServer, PATIENCE};
use seeddesk_sound::wire::{Payload, Reader};
use seeddesk_sound::{Command, Connection, DeviceKind, StreamKind, Subject};

use crate::pages::sound::host::{Order, Update, World, CLIENT};

/// How long one read of a fixture's own connection waits.
const READ_WAIT: Duration = Duration::from_millis(25);

fn ask(connection: &mut Connection, command: u32) -> Vec<u8> {
    let tag = connection
        .request(command, &Payload::new())
        .expect("the question goes out");
    let deadline = Instant::now() + PATIENCE;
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
            Instant::now() < deadline,
            "the server never answered question {command}"
        );
    }
}

#[test]
fn a_real_server_is_read_at_every_version_this_app_speaks() {
    let server = PrivateServer::start();
    for asked in VERSION_LADDER {
        let mut connection = Connection::open_with_patience(
            server.socket(),
            &CLIENT,
            asked,
            READ_WAIT,
            PATIENCE,
            PATIENCE,
        )
        .expect("the server admits this app");
        let version = connection.version();
        assert_eq!(
            version, asked,
            "a server newer than this app speaks the version this app asked for"
        );

        let described = ask(&mut connection, COMMAND_GET_SERVER_INFO);
        let mut reader = Reader::over(&described);
        let described = read_server(&mut reader).expect("the server describes itself");
        assert_eq!(described.package, server.expected_package());
        assert!(!described.version.is_empty());
        assert!(described.default_sink.is_some());

        let outputs = read_list(
            &ask(&mut connection, COMMAND_GET_SINK_INFO_LIST),
            version,
            read_sink,
        )
        .unwrap_or_else(|error| panic!("the outputs are readable at version {version}: {error}"));
        assert_eq!(outputs.len(), 2, "the fixture has exactly two outputs");
        let first = outputs
            .iter()
            .find(|device| device.name == "am_one")
            .expect("the first output");
        assert_eq!(percent_of(peak(&first.volume)), 100);
        assert!(!first.muted);
        assert_eq!(
            first.monitor_name.as_deref(),
            Some("am_one.monitor"),
            "an output names the monitor source behind it"
        );
        if version >= PROPERTY_LIST_VERSION {
            assert_eq!(first.label(), "First_Output");
        }

        let inputs = read_list(
            &ask(&mut connection, COMMAND_GET_SOURCE_INFO_LIST),
            version,
            read_source,
        )
        .unwrap_or_else(|error| panic!("the inputs are readable at version {version}: {error}"));
        let microphone = inputs
            .iter()
            .find(|device| device.name == "am_mic")
            .expect("the fixture's own microphone");
        assert!(
            !microphone.is_monitor(),
            "a source that is not a monitor says so by naming no sink"
        );
        assert!(
            inputs.iter().filter(|device| device.is_monitor()).count() >= 2,
            "each output brings a monitor with it"
        );

        let playing = read_list(
            &ask(&mut connection, COMMAND_GET_SINK_INPUT_INFO_LIST),
            version,
            read_playback,
        )
        .unwrap_or_else(|error| panic!("playback is readable at version {version}: {error}"));
        assert!(playing.is_empty(), "nothing is playing through the fixture");

        let listening = read_list(
            &ask(&mut connection, COMMAND_GET_SOURCE_OUTPUT_INFO_LIST),
            version,
            read_recording,
        )
        .unwrap_or_else(|error| panic!("recording is readable at version {version}: {error}"));
        assert_eq!(
            listening.len(),
            1,
            "the virtual microphone is one program listening to a monitor"
        );

        if version >= CARD_VERSION {
            let cards = read_list(
                &ask(&mut connection, COMMAND_GET_CARD_INFO_LIST),
                version,
                read_card,
            )
            .unwrap_or_else(|error| panic!("the cards are readable at version {version}: {error}"));
            assert!(cards.is_empty(), "a null sink belongs to no card");
        }
    }
}

#[test]
fn mono_listening_uses_the_real_server_and_stereo_retires_its_output() {
    use seeddesk_sound::{diagnostics, listening};
    let server = PrivateServer::start();
    let (mut window, _host) = Window::observe(&server);
    window.wait_for(|world| world.outputs.len() == 2);
    let mut connection = Connection::open_with_patience(
        server.socket(),
        &CLIENT,
        VERSION_LADDER[0],
        READ_WAIT,
        PATIENCE,
        PATIENCE,
    )
    .unwrap();
    let version = connection.version();
    let outputs = read_list(
        &ask(&mut connection, COMMAND_GET_SINK_INFO_LIST),
        version,
        read_sink,
    )
    .unwrap();
    let master = outputs
        .iter()
        .find(|device| device.name == "am_one")
        .unwrap();
    let original = read_server(&mut Reader::over(&ask(
        &mut connection,
        COMMAND_GET_SERVER_INFO,
    )))
    .unwrap();
    let target = diagnostics::Device {
        cookie: diagnostics::server_cookie(&mut connection).unwrap(),
        index: master.index,
        name: master.name.clone(),
    };
    listening::set_mono(&mut connection, &target, true)
        .unwrap_or_else(|error| panic!("enable mono: {error:?}\n{}", server.diagnostic_tail()));
    // Module/default commands ack before the policy manager publishes state; wait via subscriber.
    let enabled = window.wait_for(|world| {
        let Some(mono) = listening::mono_output(&world.outputs, &master.name) else {
            return false;
        };
        world.server.as_ref().is_some_and(|current| {
            current.default_sink
                == if original.default_sink.as_deref() == Some(&master.name) {
                    Some(mono.name.clone())
                } else {
                    original.default_sink.clone()
                }
        })
    });
    let mono = listening::mono_output(&enabled.outputs, &master.name)
        .expect("the real server owns a mono output");
    assert_eq!(mono.channel_map, [0]);
    let current = enabled.server.as_ref().unwrap();
    assert_eq!(
        current.default_sink,
        if original.default_sink.as_deref() == Some(&master.name) {
            Some(mono.name.clone())
        } else {
            original.default_sink.clone()
        }
    );
    listening::set_mono(&mut connection, &target, false)
        .unwrap_or_else(|error| panic!("restore stereo: {error:?}\n{}", server.diagnostic_tail()));
    let disabled = window.wait_for(|world| {
        listening::mono_output(&world.outputs, &master.name).is_none()
            && world.outputs.len() == outputs.len()
            && world
                .server
                .as_ref()
                .is_some_and(|current| current.default_sink == original.default_sink)
    });
    assert!(listening::mono_output(&disabled.outputs, &master.name).is_none());
    assert_eq!(
        disabled.outputs.len(),
        outputs.len(),
        "stereo leaves no processing output"
    );
    let current = disabled.server.as_ref().unwrap();
    assert_eq!(current.default_sink, original.default_sink);
}

/// Retains the newest `World` rather than waiting for only newly arriving updates: the worker emits
/// only on state changes, so waiting for a new update on an already-settled state would hang
/// forever.
struct Window {
    events: EventLoop<'static, Vec<Update>>,
    arrived: Vec<Update>,
    latest: Option<World>,
}

impl Window {
    fn observe(server: &PrivateServer) -> (Self, RunningHost) {
        let mut sender = None;
        let window = Self::new(&mut sender);
        let (host, worker) = crate::pages::sound::host::start_at(
            &sender.expect("the loop took an end"),
            server.socket().to_owned(),
        )
        .expect("the thread");
        (
            window,
            RunningHost {
                host: Some(host),
                worker: Some(worker),
            },
        )
    }

    fn new(sender: &mut Option<channel::Sender<Update>>) -> Self {
        let events: EventLoop<'static, Vec<Update>> = EventLoop::try_new().expect("a loop");
        let (updates, source) = channel::channel();
        events
            .handle()
            .insert_source(source, |event, (), arrived: &mut Vec<Update>| {
                if let channel::Event::Msg(update) = event {
                    arrived.push(update);
                }
            })
            .expect("the loop takes the thread's end");
        *sender = Some(updates);
        Self {
            events,
            arrived: Vec::new(),
            latest: None,
        }
    }

    fn pump(&mut self) {
        self.events
            .dispatch(Duration::from_millis(50), &mut self.arrived)
            .expect("the loop runs");
        for update in std::mem::take(&mut self.arrived) {
            match update {
                Update::Described(world) => self.latest = Some(*world),
                Update::Refused(said) => panic!("the server refused something: {said}"),
                Update::Gone(said) => eprintln!("the sound server is not there yet: {said}"),
            }
        }
    }

    fn wait_for(&mut self, mut content: impl FnMut(&World) -> bool) -> World {
        let deadline = Instant::now() + PATIENCE;
        loop {
            if let Some(world) = self.latest.as_ref().filter(|world| content(world)) {
                return world.clone();
            }
            assert!(
                Instant::now() < deadline,
                "the thread never described a machine this test recognizes"
            );
            self.pump();
        }
    }
}

/// The fixture must join its worker before its sound server and event loop
/// disappear, including when a protocol assertion unwinds the test.
struct RunningHost {
    host: Option<crate::pages::sound::host::Host>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl std::ops::Deref for RunningHost {
    type Target = crate::pages::sound::host::Host;

    fn deref(&self) -> &Self::Target {
        self.host.as_ref().expect("the fixture is running")
    }
}

impl Drop for RunningHost {
    fn drop(&mut self) {
        drop(self.host.take());
        if let Err(error) = self
            .worker
            .take()
            .expect("the fixture owns its worker")
            .join()
        {
            if !std::thread::panicking() {
                std::panic::resume_unwind(error);
            }
        }
    }
}

#[test]
fn a_fixture_reports_a_worker_panic_before_it_finishes() {
    let worker = std::thread::spawn(|| std::panic::panic_any("fixture worker failed"));
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        drop(RunningHost {
            host: None,
            worker: Some(worker),
        });
    }));
    assert_eq!(
        result
            .expect_err("the fixture must join its worker")
            .downcast_ref::<&str>(),
        Some(&"fixture worker failed"),
    );
}

#[track_caller]
fn ask_order(host: &RunningHost, world: &World, sequence: u64, command: Command) {
    host.ask(
        Order::named_in(world, sequence, command).expect("the description names what is changed"),
    );
}

#[test]
fn a_change_this_window_makes_comes_back_from_the_server() {
    let server = PrivateServer::start();
    // Give this worker its fixture address without changing the environment
    // of every other test running in this process.
    let (mut window, host) = Window::observe(&server);

    let world = window.wait_for(|world| world.outputs.len() == 2);
    assert!(world.unreadable.is_empty(), "{:?}", world.unreadable);
    assert_eq!(world.version, VERSION_LADDER[0]);
    assert!(world.server.is_some());
    assert_eq!(world.cards.len(), 0);
    assert_eq!(world.recording.len(), 1);
    let quiet = world
        .outputs
        .iter()
        .find(|device| device.name == "am_two")
        .expect("the second output")
        .clone();
    assert!(!world.is_default(DeviceKind::Output, &quiet));

    ask_order(
        &host,
        &world,
        1,
        Command::DeviceVolume {
            kind: DeviceKind::Output,
            index: quiet.index,
            channels: vec![volume_of(40); quiet.volume.len()],
        },
    );
    ask_order(
        &host,
        &world,
        2,
        Command::DeviceMute {
            kind: DeviceKind::Output,
            index: quiet.index,
            muted: true,
        },
    );
    ask_order(
        &host,
        &world,
        3,
        Command::MakeDefault {
            kind: DeviceKind::Output,
            name: quiet.name.clone(),
        },
    );
    let world = window.wait_for(|world| {
        world
            .device(DeviceKind::Output, quiet.index)
            .is_some_and(|device| device.muted && percent_of(peak(&device.volume)) == 40)
            && world.default_name(DeviceKind::Output) == Some("am_two")
    });
    assert!(
        world.applied >= 3,
        "a description that answers these changes was asked for after them"
    );

    ask_order(
        &host,
        &world,
        4,
        Command::Suspend {
            kind: DeviceKind::Output,
            index: quiet.index,
            suspended: true,
        },
    );
    window.wait_for(|world| {
        world
            .device(DeviceKind::Output, quiet.index)
            .is_some_and(|device| device.state == RunState::Suspended)
    });

    // The one program listening to this machine is the fixture's own virtual
    // microphone, and moving it is the same command the window sends.
    let listening = window.wait_for(|world| !world.recording.is_empty());
    let stream = listening.recording[0].clone();
    let elsewhere = listening
        .inputs
        .iter()
        .find(|device| device.name == "am_two.monitor")
        .expect("the second output's monitor")
        .index;
    ask_order(
        &host,
        &listening,
        5,
        Command::MoveStream {
            kind: StreamKind::Recording,
            index: stream.index,
            device: elsewhere,
        },
    );
    window.wait_for(|world| {
        world
            .recording
            .first()
            .is_some_and(|moved| moved.device == elsewhere)
    });

    let settled = window.wait_for(|_| true);
    assert!(
        settled.unreadable.is_empty(),
        "the top rung read everything: {:?}",
        settled
            .unreadable
            .iter()
            .map(|subject| Subject::label(*subject))
            .collect::<Vec<_>>()
    );
}
