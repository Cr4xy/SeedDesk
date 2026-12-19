use super::*;
use crate::wait::{self, Forever};

/// A path inside `directory` short enough for a socket address, however long
/// the scratch directory's own path is.
fn short(directory: &Path, name: &str) -> (std::fs::File, String) {
    let pinned = std::fs::File::open(directory).unwrap();
    // descriptor-path: in-process the test binds or connects to it at once and starts no child
    let path = format!("/proc/self/fd/{}/{name}", pinned.as_raw_fd());
    (pinned, path)
}

fn listen(directory: &Path, name: &str) -> UnixListener {
    let (_pinned, path) = short(directory, name);
    UnixListener::bind(path).unwrap()
}

fn number(id: &str, value: i64) -> Control {
    Control {
        id: id.to_owned(),
        label: "Gain".to_owned(),
        enabled: true,
        kind: Kind::Integer {
            minimum: 0,
            maximum: 3600,
            step: 100,
            decimals: 2,
            unit: Unit::Decibel,
        },
        value: Value::Integer(value),
    }
}

fn device() -> Device {
    Device {
        id: "microphone-1".to_owned(),
        name: "Desk microphone".to_owned(),
        usb: Some(Usb {
            sysfs: "/sys/devices/pci0000:00/0000:00:14.0/usb1/1-2".to_owned(),
            serial: "A1".to_owned(),
        }),
        problem: None,
        groups: vec![
            Group {
                label: String::new(),
                controls: vec![
                    number("gain", 2400),
                    Control {
                        id: "auto".to_owned(),
                        label: "Sets its own gain".to_owned(),
                        enabled: true,
                        kind: Kind::Boolean,
                        value: Value::Boolean(false),
                    },
                    Control {
                        id: "firmware".to_owned(),
                        label: "Firmware".to_owned(),
                        enabled: false,
                        kind: Kind::Text,
                        value: Value::Text("1.0".to_owned()),
                    },
                ],
            },
            Group {
                label: "Lights".to_owned(),
                controls: vec![
                    Control {
                        id: "behaviour".to_owned(),
                        label: "Show".to_owned(),
                        enabled: true,
                        kind: Kind::Choice {
                            choices: vec![
                                Choice {
                                    id: "steady".to_owned(),
                                    label: "Steady".to_owned(),
                                },
                                Choice {
                                    id: "pulsing".to_owned(),
                                    label: "Pulsing".to_owned(),
                                },
                            ],
                        },
                        value: Value::Choice("steady".to_owned()),
                    },
                    Control {
                        id: "colour".to_owned(),
                        label: "Colour".to_owned(),
                        enabled: true,
                        kind: Kind::Colour,
                        value: Value::Colour(Rgb::new(1, 2, 3)),
                    },
                ],
            },
        ],
    }
}

fn statement() -> FromDriver {
    FromDriver::Devices {
        applied: 0,
        devices: vec![device()],
    }
}

#[test]
fn a_statement_crosses_the_line_unchanged_and_checked() {
    let line = statement().encode();
    assert!(!line.contains('\n'));
    assert_eq!(FromDriver::decode(line.as_bytes()), Ok(statement()));
    let asked = ToDriver::Set {
        request: 7,
        device: "microphone-1".to_owned(),
        control: "colour".to_owned(),
        value: Value::Colour(Rgb::new(255, 0, 9)),
    };
    assert_eq!(ToDriver::decode(asked.encode().as_bytes()), Ok(asked));
}

#[test]
fn a_number_holds_only_the_values_its_range_and_step_reach() {
    let kind = number("gain", 0).kind;
    assert!(kind.holds(&Value::Integer(0)));
    assert!(kind.holds(&Value::Integer(3600)));
    assert!(!kind.holds(&Value::Integer(3700)), "past the maximum");
    assert!(!kind.holds(&Value::Integer(-100)), "below the minimum");
    assert!(!kind.holds(&Value::Integer(150)), "between two steps");
    assert!(!kind.holds(&Value::Boolean(true)), "another kind's value");
}

#[test]
fn a_statement_outside_the_bounds_is_refused_with_what_it_broke() {
    let refused = |change: fn(&mut Device)| {
        let mut broken = device();
        change(&mut broken);
        FromDriver::Devices {
            applied: 0,
            devices: vec![broken],
        }
        .check()
        .unwrap_err()
        .0
    };
    assert!(refused(|device| device.id = "Not An Id".to_owned()).contains("device"));
    assert!(refused(|device| device.name = "x".repeat(MAX_TEXT_BYTES + 1)).contains("name"));
    assert!(refused(|device| device.name = "two\nlines".to_owned()).contains("name"));
    assert!(
        refused(|device| device.groups[0].controls[0].value = Value::Integer(50)).contains("gain")
    );
    assert!(refused(|device| {
        let again = device.groups[0].controls[0].clone();
        device.groups[1].controls.push(again);
    })
    .contains("repeats"));
    assert!(refused(|device| {
        device.usb.as_mut().unwrap().sysfs = "/home/someone".to_owned();
    })
    .contains("USB"));
    assert!(refused(|device| {
        device.usb.as_mut().unwrap().sysfs = "/sys/devices/../../home".to_owned();
    })
    .contains("USB"));
    assert!(refused(|device| {
        device.groups[0].controls = (0..=MAX_CONTROLS)
            .map(|index| number(&format!("n{index}"), 0))
            .collect();
    })
    .contains("controls"));
    assert!(refused(|device| {
        device.groups[0].controls[0].kind = Kind::Integer {
            minimum: 0,
            maximum: 1,
            step: 0,
            decimals: 0,
            unit: Unit::None,
        };
    })
    .contains("step"));
    let twice = FromDriver::Devices {
        applied: 0,
        devices: vec![device(), device()],
    };
    assert!(twice.check().unwrap_err().0.contains("twice"));
    assert!(FromDriver::decode(b"{\"devices\":{}}").is_err());
    assert!(FromDriver::decode(&vec![b' '; MAX_LINE_BYTES + 1]).is_err());
}

#[test]
fn a_device_accepts_a_change_only_to_an_offered_control_it_can_hold() {
    let mut device = device();
    assert!(device.accepts("gain", &Value::Integer(1200)));
    assert!(!device.accepts("gain", &Value::Integer(1250)), "off a step");
    assert!(
        !device.accepts("firmware", &Value::Text("2.0".to_owned())),
        "read-only text"
    );
    assert!(!device.accepts("missing", &Value::Boolean(true)));
    assert!(device.accepts("behaviour", &Value::Choice("pulsing".to_owned())));
    assert!(!device.accepts("behaviour", &Value::Choice("blinking".to_owned())));
    device.groups[0].controls[0].enabled = false;
    assert!(
        !device.accepts("gain", &Value::Integer(1200)),
        "not offered now"
    );
    device.problem = Some("It does not answer.".to_owned());
    assert!(
        !device.accepts("auto", &Value::Boolean(true)),
        "a device in trouble"
    );
}

#[test]
fn a_hello_names_this_schema_and_an_interface_language() {
    let hello = |schema: u32, language: &str| {
        ToDriver::decode(
            ToDriver::Hello {
                schema,
                language: language.to_owned(),
            }
            .encode()
            .as_bytes(),
        )
    };
    assert!(hello(SCHEMA, "pt_BR").is_ok());
    assert!(hello(SCHEMA + 1, "de").is_err());
    assert!(hello(SCHEMA, "../de").is_err());
    assert!(hello(SCHEMA, "").is_err());
}

fn served(server: &mut Server) -> Vec<Asked> {
    loop {
        wait::first_ready(&server.descriptors(), &Forever).unwrap();
        let asked = server.serve();
        if !asked.is_empty() {
            return asked;
        }
    }
}

fn heard(connection: &mut Connection) -> Heard {
    loop {
        wait::ready(&*connection, connection.interest(), &Forever).unwrap();
        connection.flush().unwrap();
        match connection.hear() {
            Heard::Said(said) if said.is_empty() => {}
            other => return other,
        }
    }
}

#[test]
fn settings_and_a_driver_meet_in_the_channel_directory_and_talk() {
    let directory = crate::test_scratch_directory("device-controls", "conversation");
    let mut server = Server::bind_in(&directory, "desk-microphone").unwrap();
    let found = endpoints(&directory).unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].name, "desk-microphone");

    let mut connection = Connection::open(&found[0], "de").unwrap();
    let asked = served(&mut server);
    let [Asked::Hello { peer }] = asked.as_slice() else {
        panic!("a hello first, not {asked:?}");
    };
    assert_eq!(server.peers(), vec![(*peer, "de".to_owned())]);

    server.state(*peer, &statement());
    assert_eq!(heard(&mut connection), Heard::Said(vec![statement()]));

    connection
        .send(&ToDriver::Set {
            request: 1,
            device: "microphone-1".to_owned(),
            control: "gain".to_owned(),
            value: Value::Integer(1200),
        })
        .unwrap();
    assert_eq!(
        served(&mut server),
        vec![Asked::Set {
            peer: *peer,
            request: 1,
            device: "microphone-1".to_owned(),
            control: "gain".to_owned(),
            value: Value::Integer(1200),
        }]
    );
    server.answer(*peer, 1, Some("It is unplugged.".to_owned()));
    assert_eq!(
        heard(&mut connection),
        Heard::Said(vec![FromDriver::Outcome {
            request: 1,
            failure: Some("It is unplugged.".to_owned()),
        }])
    );

    drop(server);
    assert!(
        endpoints(&directory).unwrap().is_empty(),
        "a driver that ends takes its socket with it"
    );
    assert_eq!(heard(&mut connection), Heard::Gone(None));
    crate::remove_test_scratch(&directory);
}

#[test]
fn a_driver_saying_something_outside_the_bounds_is_let_go() {
    let directory = crate::test_scratch_directory("device-controls", "refused");
    let listener = listen(&directory, &format!("liar{SOCKET_SUFFIX}"));
    let mut connection = Connection::open(&endpoints(&directory).unwrap()[0], "en").unwrap();
    let (mut accepted, _) = listener.accept().unwrap();
    let mut device = device();
    device.groups[0].controls[0].value = Value::Integer(7);
    let line = serde_json::to_string(&FromDriver::Devices {
        applied: 0,
        devices: vec![device],
    })
    .unwrap();
    accepted.write_all(format!("{line}\n").as_bytes()).unwrap();
    let Heard::Gone(Some(why)) = heard(&mut connection) else {
        panic!("a statement holding a value its control cannot is refused");
    };
    assert!(why.0.contains("gain"), "{why}");
    crate::remove_test_scratch(&directory);
}

#[test]
fn only_sockets_of_this_account_count_and_no_link_is_followed() {
    let directory = crate::test_scratch_directory("device-controls", "found");
    let elsewhere = crate::test_scratch_directory("device-controls", "elsewhere");
    let _real = listen(&elsewhere, "real.sock");
    std::os::unix::fs::symlink(
        elsewhere.join("real.sock"),
        directory.join(format!("linked{SOCKET_SUFFIX}")),
    )
    .unwrap();
    seeddesk_atomic_file::write(directory.join(format!("plain{SOCKET_SUFFIX}")), b"").unwrap();
    let _odd = listen(&directory, &format!("Odd_Name{SOCKET_SUFFIX}"));
    let _other = listen(&directory, "driver.socket");
    assert!(endpoints(&directory).unwrap().is_empty());
    assert!(endpoints(&directory.join("not-there")).unwrap().is_empty());

    let linked = Endpoint {
        name: "linked".to_owned(),
        path: directory.join(format!("linked{SOCKET_SUFFIX}")),
    };
    assert!(
        Connection::open(&linked, "en").is_err(),
        "a link put where a socket was found is never followed"
    );
    crate::remove_test_scratch(&directory);
    crate::remove_test_scratch(&elsewhere);
}

/// A host connects as soon as a driver's name appears in the directory, so
/// the name must only appear once the socket listens: the kernel reports it
/// arriving by rename, never created by the bind that precedes listening.
#[test]
fn a_driver_s_socket_takes_its_name_only_once_it_listens() {
    use rustix::fs::inotify::{self, CreateFlags, WatchFlags};
    let directory = crate::test_scratch_directory("device-controls", "publish");
    let watch = inotify::init(CreateFlags::NONBLOCK | CreateFlags::CLOEXEC).unwrap();
    inotify::add_watch(
        &watch,
        directory.as_path(),
        WatchFlags::CREATE | WatchFlags::MOVED_TO,
    )
    .unwrap();
    let server = Server::bind_in(&directory, "late-driver").unwrap();
    let mut buffer = vec![0_u8; 4096];
    let read = rustix::io::read(&watch, &mut buffer).unwrap();
    let mut seen = Vec::new();
    let mut bytes = &buffer[..read];
    while bytes.len() >= 16 {
        let mask = u32::from_ne_bytes(bytes[4..8].try_into().unwrap());
        let length = u32::from_ne_bytes(bytes[12..16].try_into().unwrap()) as usize;
        let name = bytes[16..16 + length]
            .split(|byte| *byte == 0)
            .next()
            .unwrap();
        seen.push((String::from_utf8_lossy(name).into_owned(), mask));
        bytes = &bytes[16 + length..];
    }
    let socket = format!("late-driver{SOCKET_SUFFIX}");
    let arrivals: Vec<u32> = seen
        .iter()
        .filter(|(name, _)| *name == socket)
        .map(|(_, mask)| *mask)
        .collect();
    assert_eq!(arrivals, vec![WatchFlags::MOVED_TO.bits()], "{seen:?}");
    // What it was bound as on the way is gone and was never a driver.
    assert_eq!(endpoints(&directory).unwrap().len(), 1);
    assert_eq!(std::fs::read_dir(&directory).unwrap().count(), 1);
    let connection = Connection::open(&endpoints(&directory).unwrap()[0], "de");
    assert!(connection.is_ok(), "the named socket listens");
    drop(connection);
    drop(server);
    crate::remove_test_scratch(&directory);
}

#[test]
fn a_driver_replaces_a_socket_an_earlier_run_left_and_nothing_else() {
    let directory = crate::test_scratch_directory("device-controls", "rebind");
    drop(listen(&directory, &format!("again{SOCKET_SUFFIX}")));
    assert!(Server::bind_in(&directory, "again").is_ok());
    seeddesk_atomic_file::write(directory.join(format!("kept{SOCKET_SUFFIX}")), b"mine").unwrap();
    assert!(Server::bind_in(&directory, "kept").is_err());
    assert_eq!(
        std::fs::read(directory.join(format!("kept{SOCKET_SUFFIX}"))).unwrap(),
        b"mine"
    );
    assert!(Server::bind_in(&directory, "Not/An/Id").is_err());
    crate::remove_test_scratch(&directory);
}

#[test]
fn a_change_before_a_hello_ends_the_connection() {
    let directory = crate::test_scratch_directory("device-controls", "rude");
    let mut server = Server::bind_in(&directory, "strict").unwrap();
    let (_pinned, path) = short(&directory, &format!("strict{SOCKET_SUFFIX}"));
    let mut stream = UnixStream::connect(path).unwrap();
    let set = ToDriver::Set {
        request: 1,
        device: "a".to_owned(),
        control: "b".to_owned(),
        value: Value::Boolean(true),
    };
    stream
        .write_all(format!("{}\n", set.encode()).as_bytes())
        .unwrap();
    // Until the connection has been taken and its line read.
    while server.next == 0 || !server.peers.is_empty() {
        wait::first_ready(&server.descriptors(), &Forever).unwrap();
        assert!(server.serve().is_empty());
    }
    let mut rest = Vec::new();
    stream.read_to_end(&mut rest).unwrap();
    assert!(rest.is_empty(), "the driver hung up without answering");
    crate::remove_test_scratch(&directory);
}
