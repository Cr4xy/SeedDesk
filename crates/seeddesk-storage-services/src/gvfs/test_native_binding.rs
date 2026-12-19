//! Gated executable backend double on the real system session-bus implementation.
use super::*;
use crate::dbus::{Connection, Message, Value};
use seeddesk_core::spawner::{ChildCommand, ChildValue, Program, Slot, SlotRange};
use std::{
    io::{Read, Write},
    os::{
        fd::{AsFd, AsRawFd, FromRawFd},
        unix::net::UnixStream,
    },
    process::Stdio,
};
const MODE: &str = "SEEDDESK_GVFS_TUPLE_FIXTURE";
const CONTROL: &str = "SEEDDESK_GVFS_TUPLE_CONTROL";
const BUS: &str = "SEEDDESK_GVFS_TUPLE_BUS";
pub const ENTRY: &str = "sshfs_helper::tests::isolated_supervisor_child";
#[track_caller]
pub fn control_slot() -> Slot {
    SlotRange::TEST_DESCRIPTORS.slot(0).unwrap()
}
pub fn uid() -> u32 {
    // SAFETY: getuid only reads the isolated fixture account identity.
    unsafe { libc::getuid() }
}
#[track_caller]
pub fn connection(bus: &crate::SessionBus) -> Connection {
    Connection::open(bus.socket(), uid()).unwrap()
}
#[track_caller]
pub fn claim_daemon_name(connection: &mut Connection) -> bool {
    crate::bus_call(
        connection,
        "RequestName",
        vec![Value::Str(daemon_owner::NAME.into()), Value::Uint32(1)],
    )
    .unwrap()
    .body
        == [Value::Uint32(1)]
}
#[track_caller]
pub fn adopt_control_fd(env_var: &str) -> UnixStream {
    let fd: i32 = std::env::var(env_var).unwrap().parse().unwrap();
    assert_eq!(fd, control_slot().number());
    // SAFETY: the parent transfers exclusive ownership of this exact socket.
    let control = unsafe { UnixStream::from_raw_fd(fd) };
    // SAFETY: restore CLOEXEC before any further fixture thread/spawn.
    assert_eq!(
        unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) },
        0
    );
    control
}
#[track_caller]
pub fn isolated_child_command(mode_env: &str, mode: &str) -> ChildCommand<'static> {
    let mut command = ChildCommand::new(Program::path(std::env::current_exe().unwrap()));
    command
        .envs(std::env::vars_os())
        .current_dir(std::env::current_dir().unwrap())
        .args(["--exact", ENTRY, "--nocapture"])
        .env(mode_env, mode);
    command
}
pub fn spawn_isolated(command: &ChildCommand<'_>) -> std::io::Result<std::process::Child> {
    let mut prepared = command.prepare()?;
    prepared
        .command()
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit());
    prepared.spawn()
}
pub fn handle(epoch: u64) -> Handle {
    Handle {
        service: "11111111111111111111111111111111".into(),
        id: format!("{epoch:032x}"),
        epoch,
    }
}
pub fn record(owner: &str, path: &str, family: &str) -> tracker_protocol::Record {
    tracker_protocol::Record {
        key: tracker_protocol::Key {
            owner: owner.into(),
            path: path.into(),
        },
        advertised: "/advertised/gvfs/source".into(),
        prefix: "/".into(),
        family: family.into(),
    }
}
pub fn value(record: &tracker_protocol::Record) -> Value {
    Value::Struct(vec![
        Value::Str(record.key.owner.clone()),
        Value::ObjectPath(record.key.path.clone()),
        Value::Str("device".into()),
        Value::Str("stable".into()),
        Value::Str(String::new()),
        Value::Str(String::new()),
        Value::Str(String::new()),
        Value::Str("UTF-8".into()),
        Value::Bool(true),
        tracker_protocol::byte_string(&record.advertised),
        Value::Struct(vec![
            tracker_protocol::byte_string(&record.prefix),
            Value::Array {
                element: "{sv}".into(),
                items: vec![Value::DictEntry(
                    Box::new(Value::Str("type".into())),
                    Box::new(Value::Variant(Box::new(tracker_protocol::byte_string(
                        &record.family,
                    )))),
                )],
            },
        ]),
        tracker_protocol::byte_string(""),
    ])
}
pub fn info() -> Value {
    let attrs = [
        ("standard::name", tracker_protocol::byte_string("item.bin")),
        ("standard::display-name", Value::Str("Item".into())),
        ("standard::type", Value::Uint32(1)),
        ("standard::size", Value::Uint64(4096)),
    ];
    Value::Array {
        element: "(suv)".into(),
        items: attrs
            .into_iter()
            .map(|(k, v)| {
                Value::Struct(vec![
                    Value::Str(k.into()),
                    Value::Uint32(0),
                    Value::Variant(Box::new(v)),
                ])
            })
            .collect(),
    }
}
#[track_caller]
pub fn next(connection: &mut Connection) -> Vec<Message> {
    let deadline = seeddesk_test_seal::hang_guard::deadline(std::time::Duration::from_secs(120));
    loop {
        connection.flush().unwrap();
        let messages = connection.receive().unwrap();
        if !messages.is_empty() {
            return messages;
        }
        assert!(!connection.is_closed());
        assert!(
            !seeddesk_test_seal::hang_guard::passed(deadline),
            "fixture exchange stalled"
        );
        connection.wait(seeddesk_test_seal::hang_guard::remaining(deadline));
    }
}
pub struct Fixture {
    pub process: daemon_owner::Child,
    pub control: UnixStream,
    pub owner: String,
    pub daemon: String,
}
impl Fixture {
    #[track_caller]
    pub fn start(bus: &crate::SessionBus, mode: &str) -> Self {
        let (mut control, inherited) = UnixStream::pair().unwrap();
        let mut command = isolated_child_command(MODE, mode);
        command
            .env(CONTROL, ChildValue::number(control_slot()))
            .env(BUS, bus.socket())
            .inherit(inherited.as_fd(), control_slot());
        let process = daemon_owner::Child(spawn_isolated(&command).unwrap());
        drop(command);
        drop(inherited);
        let ((daemon, owner), _) = wire::read_frame_bounded::<(String, String)>(
            &mut control,
            std::time::Duration::from_secs(120),
            &wire::FRAME_CLOCK,
        )
        .unwrap();
        Self {
            process,
            control,
            owner,
            daemon,
        }
    }
    #[track_caller]
    pub fn witness(&mut self, expected: u8) {
        let mut byte = [0];
        self.control.read_exact(&mut byte).unwrap();
        assert_eq!(byte, [expected]);
    }
    #[track_caller]
    pub fn finish(mut self) {
        self.control.write_all(b"Q").unwrap();
        assert!(self.process.0.wait().unwrap().success());
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        seeddesk_core::socket_end::end_socket(&self.control);
    }
}
struct ReadHandle {
    _file: std::fs::File,
    live: Arc<std::sync::atomic::AtomicUsize>,
}
impl Drop for ReadHandle {
    fn drop(&mut self) {
        self.live.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}
pub fn isolated_child() -> bool {
    let Ok(mode) = std::env::var(MODE) else {
        return false;
    };
    let mut control = adopt_control_fd(CONTROL);
    let socket = std::env::var_os(BUS).unwrap();
    let mut tracker = Connection::open(std::path::Path::new(&socket), uid()).unwrap();
    assert!(claim_daemon_name(&mut tracker));
    let mut connection = Connection::open(std::path::Path::new(&socket), uid()).unwrap();
    let daemon = tracker.unique_name().to_owned();
    let owner = connection.unique_name().to_owned();
    wire::write_frame(
        &mut control,
        &(daemon.clone(), owner.clone()),
        None,
        &wire::FRAME_CLOCK,
    )
    .unwrap();
    let record = record(&owner, "/org/gtk/vfs/mount/1", "mtp");
    let mut unmount = None;
    let mut pull = None;
    let mut streams = Vec::new();
    loop {
        tracker.flush().unwrap();
        connection.flush().unwrap();
        for call in tracker.receive().unwrap() {
            if call.kind != crate::dbus::MessageKind::MethodCall {
                continue;
            }
            assert_eq!(call.destination.as_deref(), Some(daemon.as_str()));
            assert_ne!(call.flags & 2, 0);
            let response = match call.member.as_deref().unwrap() {
                "RegisterFuse" => {
                    if mode == "expire" {
                        control.write_all(b"F").unwrap();
                    }
                    Message::reply_to(&call, vec![])
                }
                "ListMounts2" => Message::reply_to(
                    &call,
                    vec![Value::Array {
                        element: tracker_protocol::RECORD.into(),
                        items: vec![value(&record)],
                    }],
                ),
                _ => panic!("unexpected tracker method"),
            };
            tracker.send(response).unwrap();
        }
        for call in connection.receive().unwrap() {
            if call.kind != crate::dbus::MessageKind::MethodCall {
                continue;
            }
            assert_eq!(call.destination.as_deref(), Some(owner.as_str()));
            assert_ne!(call.flags & 2, 0, "native calls must not activate a route");
            let response = match call.member.as_deref().unwrap() {
                "QueryInfo" => Message::reply_to(&call, vec![info()]),
                "Enumerate" => {
                    let Value::Str(path) = &call.body[1] else {
                        panic!("enumerator path")
                    };
                    for (member, body) in [
                        (
                            "GotInfo",
                            vec![Value::Array {
                                element: "a(suv)".into(),
                                items: vec![info()],
                            }],
                        ),
                        ("Done", vec![]),
                    ] {
                        connection
                            .send(
                                Message::call(
                                    call.sender.as_deref().unwrap(),
                                    path,
                                    "org.gtk.vfs.Enumerator",
                                    member,
                                )
                                .with_body(body),
                            )
                            .unwrap();
                    }
                    Message::reply_to(&call, vec![])
                }
                "OpenForRead" => {
                    let (stream, mut backend) = UnixStream::pair().unwrap();
                    let mut receipt = control.try_clone().unwrap();
                    let live = Arc::new(std::sync::atomic::AtomicUsize::new(1));
                    let read_handle = ReadHandle {
                        _file: std::fs::File::open("/dev/null").unwrap(),
                        live: Arc::clone(&live),
                    };
                    streams.push(std::thread::spawn(move || {
                        let mut request = [0; 20];
                        backend.read_exact(&mut request).unwrap();
                        let words = request
                            .as_chunks::<4>()
                            .0
                            .iter()
                            .map(|b| u32::from_be_bytes(*b))
                            .collect::<Vec<_>>();
                        assert_eq!(words, [2, 1, 0, 0, 0]);
                        assert_eq!(live.load(std::sync::atomic::Ordering::SeqCst), 1);
                        drop(read_handle);
                        assert_eq!(live.load(std::sync::atomic::Ordering::SeqCst), 0);
                        // The retained backend handle is released BEFORE CLOSED.
                        backend
                            .write_all(
                                &[4u32, 1, 0, 0]
                                    .into_iter()
                                    .flat_map(u32::to_be_bytes)
                                    .collect::<Vec<_>>(),
                            )
                            .unwrap();
                        receipt.write_all(b"R").unwrap();
                    }));
                    let mut reply = Message::reply_to(&call, vec![]);
                    let h = reply.attach_unix_fd(stream.into()).unwrap();
                    reply.body = vec![h, Value::Bool(false)];
                    reply
                }
                "Unmount" => {
                    tracker
                        .send(
                            Message::signal(
                                tracker_protocol::PATH,
                                tracker_protocol::INTERFACE,
                                "Unmounted",
                            )
                            .with_body(vec![value(&record)]),
                        )
                        .unwrap();
                    unmount = Some(call);
                    continue;
                }
                "Pull" => {
                    assert_eq!(call.body[3], Value::Uint32(0));
                    assert_eq!(call.body[5], Value::Bool(false));
                    let path = tracker_protocol::bytes(&call.body[1]).unwrap();
                    std::fs::OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(path)
                        .unwrap()
                        .write_all(&[b'x'; 4096])
                        .unwrap();
                    let Value::ObjectPath(progress) = &call.body[4] else {
                        panic!("progress path")
                    };
                    connection
                        .send(
                            Message::call(
                                call.sender.as_deref().unwrap(),
                                progress,
                                "org.gtk.vfs.Progress",
                                "Progress",
                            )
                            .with_body(vec![Value::Uint64(4096), Value::Uint64(4096)]),
                        )
                        .unwrap();
                    control.write_all(b"P").unwrap();
                    pull = Some(call);
                    continue;
                }
                "Cancel" => {
                    control.write_all(b"C").unwrap();
                    Message::reply_to(&call, vec![])
                }
                // Reverse callback ACKs arrive as method returns, not requests.
                _ => panic!("unexpected method"),
            };
            connection.send(response).unwrap();
        }
        if connection.has_buffered_message() || tracker.has_buffered_message() {
            continue;
        }
        use std::os::fd::AsFd;
        // SAFETY: both retained connections outlive this read-only poll.
        let tracker_fd = unsafe { std::os::fd::BorrowedFd::borrow_raw(tracker.as_raw_fd()) };
        let tracker_interest = if tracker.wants_write() {
            seeddesk_wait::Interest::Writable
        } else {
            seeddesk_wait::Interest::Readable
        };
        let mut inputs = vec![
            (control.as_fd(), seeddesk_wait::Interest::Readable),
            (tracker_fd, tracker_interest),
        ];
        if !connection.is_closed() {
            // SAFETY: the still-open backend connection stays live through poll.
            let fd = unsafe { std::os::fd::BorrowedFd::borrow_raw(connection.as_raw_fd()) };
            let interest = if connection.wants_write() {
                seeddesk_wait::Interest::Writable
            } else {
                seeddesk_wait::Interest::Readable
            };
            inputs.push((fd, interest));
        }
        if seeddesk_wait::first_ready(&inputs, &seeddesk_wait::Forever).unwrap() == Some(0) {
            let mut byte = [0];
            if control.read(&mut byte).unwrap() == 0 || byte == *b"Q" {
                break;
            }
            match byte[0] {
                b'T' => {
                    let call = pull.take().unwrap();
                    connection
                        .send(Message::error_to(
                            &call,
                            "org.gtk.GDBus.UnmappedGError.Quark._g_2dio_2derror_2dquark.Code19",
                            "cancelled native download",
                        ))
                        .unwrap();
                }
                b'U' => {
                    let call = unmount.take().unwrap();
                    let reply = if mode == "unmount-error" {
                        Message::error_to(
                            &call,
                            "org.gtk.GDBus.UnmappedGError.Quark._g_2dio_2derror_2dquark.Code14",
                            "private backend detail",
                        )
                    } else {
                        Message::reply_to(&call, vec![])
                    };
                    connection.send(reply).unwrap();
                }
                b'E' => {
                    seeddesk_core::socket_end::end_socket(&connection);
                    connection.close();
                    control.write_all(b"D").unwrap();
                }
                _ => panic!("unexpected fixture gate"),
            }
        }
    }
    for stream in streams {
        stream.join().unwrap();
    }
    true
}
