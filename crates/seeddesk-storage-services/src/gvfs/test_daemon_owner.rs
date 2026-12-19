//! Exercise the production launch barrier with a real bus and gated child.
use super::*;
use crate::{
    dbus::{Connection, Message, Value, BUS_INTERFACE, BUS_PATH, BUS_SERVICE},
    gvfs::{
        daemon_owner::{self as owner, Gate},
        test_native_binding::{
            adopt_control_fd, claim_daemon_name, connection, control_slot, isolated_child_command,
            spawn_isolated, uid,
        },
    },
};
use seeddesk_core::spawner::{ChildCommand, ChildValue};
use std::{
    cell::{Cell, RefCell},
    io::{Read, Write},
    os::{fd::AsFd, unix::net::UnixStream},
    process::Command as Launch,
    time::Duration,
};
const MODE: &str = "SEEDDESK_GVFS_OWNER_FIXTURE";

pub fn isolated_child() -> bool {
    let Ok(mode) = std::env::var(MODE) else {
        return false;
    };
    if mode == "exit" {
        std::process::exit(7);
    }
    let mut control = adopt_control_fd("SEEDDESK_GVFS_OWNER_CONTROL");
    control
        .write_all(&std::process::id().to_le_bytes())
        .unwrap();
    let mut command = [0];
    control.read_exact(&mut command).unwrap();
    assert_eq!(command, [b'A']);
    let mut connection = Connection::open(
        std::path::Path::new(&std::env::var_os("SEEDDESK_GVFS_OWNER_BUS").unwrap()),
        uid(),
    )
    .unwrap();
    if !claim_daemon_name(&mut connection) {
        std::process::exit(1);
    }
    control.write_all(b"O").unwrap();
    control.read_exact(&mut command).unwrap();
    true
}
#[track_caller]
fn claim(connection: &mut Connection) {
    assert!(claim_daemon_name(connection));
}
fn child<'a>(mode: &str, bus: &std::path::Path, inherited: &'a UnixStream) -> ChildCommand<'a> {
    let mut command = isolated_child_command(MODE, mode);
    command
        .env(
            "SEEDDESK_GVFS_OWNER_CONTROL",
            ChildValue::number(control_slot()),
        )
        .env("SEEDDESK_GVFS_OWNER_BUS", bus)
        .inherit(inherited.as_fd(), control_slot());
    command
}
fn read<const N: usize>(control: &mut UnixStream) -> [u8; N] {
    let mut bytes = [0; N];
    let guard = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(90));
    let bound = || seeddesk_test_seal::hang_guard::remaining(guard);
    assert!(seeddesk_wait::ready(&*control, seeddesk_wait::Interest::Readable, &bound).unwrap());
    control.read_exact(&mut bytes).unwrap();
    bytes
}

#[test]
fn delayed_daemon_ownership_gates_the_actual_dependent_launch() {
    let bus = crate::SessionBus::start(None, None).unwrap();
    let gate = Gate::prepare(connection(&bus), &seeddesk_wait::Forever).unwrap();
    let (control, inherited) = UnixStream::pair().unwrap();
    let command = child("own", bus.socket(), &inherited);
    let control = RefCell::new(control);
    let steps = Cell::new(0);
    let launched = Cell::new(false);
    let child_pid = Cell::new(0);
    let budget = || {
        let step = steps.get() + 1;
        steps.set(step);
        if step == 2 {
            // Positive handshake: the actual child exists but cannot request
            // its name until this fixture explicitly releases it.
            child_pid.set(u32::from_le_bytes(read::<4>(&mut control.borrow_mut())));
            assert!(!launched.get());
        } else if step == 3 {
            // The first nonblocking receive found no owner; allow acquisition.
            assert!(!launched.get());
            control.borrow_mut().write_all(b"A").unwrap();
        }
        Some(Duration::from_secs(5))
    };
    let (daemon, result) = gate
        .launch(
            || spawn_isolated(&command),
            &budget,
            || {
                assert!(steps.get() >= 3);
                assert_eq!(read::<1>(&mut control.borrow_mut()), *b"O");
                let mut verifier = connection(&bus);
                let unique = crate::bus_call(
                    &mut verifier,
                    "GetNameOwner",
                    vec![Value::Str(owner::NAME.into())],
                )
                .unwrap()
                .body[0]
                    .as_str()
                    .unwrap()
                    .to_owned();
                assert_eq!(
                    crate::bus_call(
                        &mut verifier,
                        "GetConnectionUnixProcessID",
                        vec![Value::Str(unique)]
                    )
                    .unwrap()
                    .body,
                    [Value::Uint32(child_pid.get())]
                );
                launched.set(true);
                Ok(42)
            },
        )
        .unwrap();
    assert_eq!(daemon.0.id(), child_pid.get());
    assert_eq!(result, 42);
    assert!(launched.get());
}

#[test]
fn preexisting_or_competing_daemon_never_reaches_the_dependent_launch() {
    let bus = crate::SessionBus::start(None, None).unwrap();
    let mut other = connection(&bus);
    claim(&mut other);
    let error = owner::start(
        bus.socket(),
        &mut Launch::new("/no-such-gvfs-fixture"),
        |_, _, _| -> Result<(), Failure> { panic!("preexisting owner started a consumer") },
    )
    .err()
    .unwrap();
    assert_eq!(error.failure.kind, FailureKind::Busy);
    assert_eq!(
        crate::bus_call(
            &mut other,
            "ReleaseName",
            vec![Value::Str(owner::NAME.into())]
        )
        .unwrap()
        .body,
        [Value::Uint32(1)]
    );
    drop(other);
    let gate = Gate::prepare(connection(&bus), &seeddesk_wait::Forever).unwrap();
    let (control, inherited) = UnixStream::pair().unwrap();
    let command = child("hold", bus.socket(), &inherited);
    let control = RefCell::new(control);
    let steps = Cell::new(0);
    let other = RefCell::new(connection(&bus));
    let budget = || {
        steps.set(steps.get() + 1);
        if steps.get() == 2 {
            let _pid = read::<4>(&mut control.borrow_mut());
            claim(&mut other.borrow_mut());
        }
        Some(Duration::from_secs(5))
    };
    let error = gate
        .launch(
            || spawn_isolated(&command),
            &budget,
            || -> Result<(), Failure> { panic!("foreign owner started a consumer") },
        )
        .err()
        .unwrap();
    assert_eq!(error.failure.kind, FailureKind::Busy);
}

#[test]
fn early_daemon_exit_retains_raw_status_and_component_without_ready() {
    let bus = crate::SessionBus::start(None, None).unwrap();
    let gate = Gate::prepare(connection(&bus), &seeddesk_wait::Forever).unwrap();
    let (_control, inherited) = UnixStream::pair().unwrap();
    let command = child("exit", bus.socket(), &inherited);
    let error = gate
        .launch(
            || spawn_isolated(&command),
            &seeddesk_wait::Forever,
            || -> Result<(), Failure> { panic!("dead daemon started a consumer") },
        )
        .err()
        .unwrap();
    assert_eq!(
        error.component,
        Some(crate::gvfs::lifecycle::Component::GvfsDaemon)
    );
    assert_eq!(error.failure.native.as_ref().unwrap().code, 7 << 8);
    let service = shared();
    service.lock().unwrap().readiness = Readiness::Starting;
    inject(
        &service,
        Event::Starting {
            phase: crate::gvfs::lifecycle::Phase::Daemon,
        },
    );
    inject(&service, Event::failed(error.failure, error.component));
    let text = crate::gvfs::exit_receipt::encode(
        &service.lock().unwrap(),
        crate::gvfs::exit_receipt::Reason::NativeFailed,
    )
    .unwrap();
    let receipt: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(receipt["component"], "gvfs_daemon");
    assert_eq!(receipt["failure"]["native"]["code"], 7 << 8);
    assert_eq!(receipt["ever_ready"], false);
}

fn signal(old: &str, new: &str) -> Message {
    let mut signal = Message::signal(BUS_PATH, BUS_INTERFACE, "NameOwnerChanged").with_body(vec![
        Value::Str(owner::NAME.into()),
        Value::Str(old.into()),
        Value::Str(new.into()),
    ]);
    signal.sender = Some(BUS_SERVICE.into());
    signal
}
struct Driver {
    peer: Connection,
    writer: UnixStream,
    serial: u32,
    name_queries: usize,
    pid_queries: usize,
    pid: u32,
    case: &'static str,
    expired: bool,
}
impl Driver {
    fn send(&mut self, message: Message) {
        // The client encoder intentionally omits Sender: a real bus inserts
        // that authenticated header. This peer fixture must supply it too.
        let mut packet = message.encode(self.serial).unwrap();
        self.serial += 1;
        let fields = u32::from_le_bytes(packet[12..16].try_into().unwrap()) as usize;
        let body = packet.split_off((16 + fields).next_multiple_of(8));
        packet.truncate(16 + fields);
        packet.resize(packet.len().next_multiple_of(8), 0);
        packet.extend([7, 1, b's', 0]); // Sender field, variant containing a string.
        packet.extend((BUS_SERVICE.len() as u32).to_le_bytes());
        packet.extend(BUS_SERVICE.as_bytes());
        packet.push(0);
        let fields = (packet.len() - 16) as u32;
        packet[12..16].copy_from_slice(&fields.to_le_bytes());
        packet.resize(packet.len().next_multiple_of(8), 0);
        packet.extend(body);
        self.writer.write_all(&packet).unwrap();
    }
    fn drive(&mut self) {
        for call in self.peer.receive().unwrap() {
            assert_eq!(call.destination.as_deref(), Some(BUS_SERVICE));
            assert_ne!(
                call.flags & 2,
                0,
                "readiness queries must never activate a service"
            );
            let mut reply = match call.member.as_deref().unwrap() {
                "AddMatch" => Message::reply_to(&call, vec![]),
                "GetNameOwner" => {
                    self.name_queries += 1;
                    if self.name_queries == 1 || (self.case == "vanished" && self.name_queries == 2)
                    {
                        Message::error_to(
                            &call,
                            "org.freedesktop.DBus.Error.NameHasNoOwner",
                            "absent",
                        )
                    } else {
                        if self.case == "replaced" && self.name_queries == 3 {
                            self.send(signal(":1.42", ":1.43"));
                        }
                        Message::reply_to(
                            &call,
                            vec![Value::Str(
                                if self.case == "replaced" && self.name_queries == 3 {
                                    ":1.43"
                                } else {
                                    ":1.42"
                                }
                                .into(),
                            )],
                        )
                    }
                }
                "GetConnectionUnixProcessID" => {
                    self.pid_queries += 1;
                    if self.case == "expired" {
                        self.expired = true;
                    }
                    Message::reply_to(&call, vec![Value::Uint32(self.pid)])
                }
                other => panic!("unexpected bus-driver operation {other}"),
            };
            reply.sender = Some(BUS_SERVICE.into());
            self.send(reply);
        }
    }
}

#[test]
fn changed_malformed_owners_and_a_spent_cumulative_budget_fail_closed() {
    for case in ["vanished", "replaced", "malformed", "expired"] {
        let (client, peer) = UnixStream::pair().unwrap();
        let driver = RefCell::new(Driver {
            writer: peer.try_clone().unwrap(),
            serial: 1,
            peer: Connection::from_peer(peer).unwrap(),
            name_queries: 0,
            pid_queries: 0,
            pid: 0,
            case,
            expired: false,
        });
        let budget = || {
            driver.borrow_mut().drive();
            if driver.borrow().expired {
                None
            } else {
                Some(Duration::from_secs(5))
            }
        };
        let gate = Gate::prepare(Connection::from_peer(client).unwrap(), &budget).unwrap();
        let (control, inherited) = UnixStream::pair().unwrap();
        let command = child("hold", std::path::Path::new("/unused"), &inherited);
        let control = RefCell::new(control);
        let steps = Cell::new(0);
        let same_budget = || {
            steps.set(steps.get() + 1);
            if steps.get() == 2 {
                let mut driver = driver.borrow_mut();
                driver.pid = u32::from_le_bytes(read::<4>(&mut control.borrow_mut()));
                driver.send(signal(
                    "",
                    if case == "malformed" {
                        ":invalid"
                    } else {
                        ":1.42"
                    },
                ));
            }
            budget()
        };
        let error = gate
            .launch(
                || spawn_isolated(&command),
                &same_budget,
                || -> Result<(), Failure> { panic!("unverified owner started a consumer") },
            )
            .err()
            .unwrap();
        assert!(matches!(
            error.failure.kind,
            FailureKind::Busy | FailureKind::Io | FailureKind::Disconnected
        ));
        if case == "expired" {
            assert!(driver.borrow().expired);
            assert_eq!(
                driver.borrow().name_queries,
                2,
                "exhausted PID verification must not reset the budget for recheck"
            );
            assert_eq!(driver.borrow().pid_queries, 1);
        }
    }
}

#[test]
fn supervised_exit_during_bootstrap_retains_actual_child_status() {
    let bus = crate::SessionBus::start(None, None).unwrap();
    let gate = Gate::prepare(connection(&bus), &seeddesk_wait::Forever).unwrap();
    let (control, inherited) = UnixStream::pair().unwrap();
    let command = child("hold", bus.socket(), &inherited);
    let control = std::cell::RefCell::new(control);
    let child_pid = std::cell::Cell::new(0);
    let steps = Cell::new(0);
    let launch = || {
        steps.set(steps.get() + 1);
        if steps.get() == 2 {
            let pid = u32::from_le_bytes(read::<4>(&mut control.borrow_mut()));
            child_pid.set(pid);
            control.borrow_mut().write_all(b"A").unwrap();
        }
        Some(Duration::from_secs(5))
    };
    let error = gate
        .launch(
            || spawn_isolated(&command),
            &launch,
            || -> Result<(), Failure> {
                let process = seeddesk_wait::Process::pin(child_pid.get())
                    .unwrap()
                    .unwrap();
                // The child has acquired its name but is deliberately kept in startup.
                control.borrow_mut().write_all(b"Q").unwrap();
                assert!(process.wait(&seeddesk_wait::Forever).unwrap());
                Err(Failure::new(
                    FailureKind::Io,
                    "Injected tracker bootstrap failure.",
                ))
            },
        )
        .err()
        .unwrap();
    assert_eq!(
        error.component,
        Some(crate::gvfs::lifecycle::Component::GvfsDaemon)
    );
    assert_eq!(error.failure.native.unwrap().code, 0);
}
