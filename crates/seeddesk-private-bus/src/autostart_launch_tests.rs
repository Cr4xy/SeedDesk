//! Real launch/activation boundaries, with each subprocess tree held by its owner.
use super::*;
use crate::dbus::{Connection, Message, MessageKind, Value, BUS_INTERFACE, BUS_PATH, BUS_SERVICE};
use seeddesk_test_seal::process::{Birth, OwnedProcess, ProcessSpec};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::net::UnixStream,
    },
    path::Path,
    time::Duration,
};

const GUARD: Duration = Duration::from_secs(30);
const SERVICE: &str = "a.seeddesk.AutostartComponent";
const OBJECT: &str = "/a/seeddesk/AutostartComponent";
pub const ANSWER_PEER: &str = "SEEDDESK_AUTOSTART_ANSWER_PEER";
const HELPER: &str = "autostart_launch::component_tests::launch_helper";

fn directory() -> tempfile::TempDir {
    let directory = tempfile::tempdir().unwrap();
    seeddesk_core::clock::harness::HarnessClock::install(directory.path());
    directory
}

fn stream_guard(stream: &UnixStream) {
    stream
        .set_read_timeout(Some(
            seeddesk_test_seal::hang_guard::deadline(GUARD)
                .saturating_duration_since(seeddesk_test_seal::hang_guard::now()),
        ))
        .unwrap();
}

/// A positive checkpoint from the production lifetime loop, after its exact
/// NameHasOwner reply. Only this component child has the private descriptor.
pub fn held_name_checkpoint() {
    let Ok(fd) = std::env::var("SEEDDESK_AUTOSTART_NAME_PEER") else {
        return;
    };
    checkpoint(&fd, b"H");
}

/// The launch has looked for the application's answer, found none and is about
/// to wait for it. Only a test that names its peer is asked.
pub fn awaited_answer_checkpoint() {
    let Ok(fd) = std::env::var(ANSWER_PEER) else {
        return;
    };
    checkpoint(&fd, b"A");
}

fn checkpoint(fd: &str, reached: &[u8; 1]) {
    let fd = fd.parse::<i32>().unwrap();
    // SAFETY: the owned component helper explicitly inherited this descriptor;
    // duplicate it so the checkpoint never consumes another caller's handle.
    let copy = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 3) };
    assert!(copy >= 0);
    // SAFETY: fcntl returned this new descriptor for the component's Unix stream.
    let mut stream = unsafe { UnixStream::from_raw_fd(copy) };
    stream_guard(&stream);
    stream.write_all(reached).unwrap();
    let mut release = [0];
    stream.read_exact(&mut release).unwrap();
    assert_eq!(&release, b"X");
}

/// Holds the launch at its next look for an answer it has not received.
pub fn require_awaited_answer(stream: &mut UnixStream) {
    let mut reached = [0];
    stream.read_exact(&mut reached).unwrap();
    assert_eq!(&reached, b"A", "the launch stopped waiting for its answer");
}

/// Lets the launch look as often as it wakes until it holds the name.
pub fn release_until_name_held(stream: &mut UnixStream) {
    loop {
        stream.write_all(b"X").unwrap();
        let mut reached = [0];
        stream.read_exact(&mut reached).unwrap();
        match &reached {
            b"A" => {}
            b"H" => return,
            other => panic!("the launch ended instead of holding its application: {other:?}"),
        }
    }
}

/// Wakes the caller of `call`, with nothing that answers it.
pub fn wake_caller(connection: &mut Connection, call: &Message) {
    let mut signal = Message::signal(OBJECT, "a.seeddesk.Unrelated", "Wake");
    signal.destination = call.sender.clone();
    connection.send(signal).unwrap();
    connection.flush().unwrap();
}

fn require_held_name(stream: &mut UnixStream) -> std::io::Result<()> {
    let mut checkpoint = [0];
    stream.read_exact(&mut checkpoint)?;
    if checkpoint != *b"H" {
        return Err(std::io::Error::other(
            "not the original helper's name-owner checkpoint",
        ));
    }
    Ok(())
}

fn await_value<T>(mut read: impl FnMut() -> Option<T>) -> T {
    let guard = seeddesk_test_seal::hang_guard::deadline(GUARD);
    loop {
        if let Some(value) = read() {
            return value;
        }
        assert!(
            !seeddesk_test_seal::hang_guard::passed(guard),
            "the original autostart operation did not complete"
        );
        std::thread::yield_now();
    }
}

fn receipt(plan: &Launch, expected: &str) {
    await_value(|| match fs::read_to_string(&plan.report) {
        Ok(value) if value == expected => Some(()),
        Ok(value) if matches!(value.as_str(), "starting" | "running") => None,
        Ok(value) => panic!("unexpected autostart receipt {value:?}, expected {expected:?}"),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => panic!("cannot read the autostart receipt: {error}"),
    });
}

fn helper(plan: &Launch, mode: &str) -> ProcessSpec {
    ProcessSpec::new(
        std::env::current_exe().unwrap(),
        plan.report.parent().unwrap(),
    )
    .arg("--exact")
    .arg(HELPER)
    .arg("--ignored")
    .arg("--nocapture")
    .env("SEEDDESK_AUTOSTART_COMPONENT", mode)
    .env(
        "SEEDDESK_AUTOSTART_PLAN",
        serde_json::to_string(plan).unwrap(),
    )
    .env(
        seeddesk_test_seal::SEALED_TEST_ENV,
        std::env::var_os(seeddesk_test_seal::SEALED_TEST_ENV).unwrap(),
    )
    .env("XDG_ACTIVATION_TOKEN", "unrelated-key")
    .env("DESKTOP_STARTUP_ID", "unrelated-startup")
    .env(
        seeddesk_core::clock::HARNESS_CLOCK_VARIABLE,
        seeddesk_core::clock::harness::HarnessClock::install(plan.report.parent().unwrap()).path(),
    )
}

const CHILD: &str = r#"
import json, os
from pathlib import Path
fd = int(os.environ['SEEDDESK_AUTOSTART_PEER'])
birth = int(Path('/proc/self/stat').read_text().rpartition(')')[2].split()[19])
value = dict(pid=os.getpid(), start_ticks=birth, cwd=os.getcwd(),
             activation=os.environ.get('XDG_ACTIVATION_TOKEN'),
             startup=os.environ.get('DESKTOP_STARTUP_ID'))
os.write(fd, (json.dumps(value) + '\n').encode())
assert os.read(fd, 1) == b'X'
raise SystemExit(7)
"#;

fn child_launch(directory: &Path) -> (Launch, OwnedProcess, UnixStream, Birth) {
    let plan = Launch {
        command: vec![
            "/usr/bin/python3".into(),
            "-I".into(),
            "-B".into(),
            "-c".into(),
            CHILD.into(),
        ],
        directory: Some(directory.to_owned()),
        dbus_name: None,
        report: directory.join("receipt"),
    };
    let (peer, child) = UnixStream::pair().unwrap();
    stream_guard(&peer);
    let mut owner = OwnedProcess::spawn_held(
        helper(&plan, "child")
            .env("SEEDDESK_AUTOSTART_PEER", child.as_raw_fd().to_string())
            .pass_fd(child.into()),
    )
    .unwrap();
    assert!(
        !plan.report.exists(),
        "held startup executed the launch helper"
    );
    owner.release().unwrap();
    let mut row = String::new();
    BufReader::new(peer.try_clone().unwrap())
        .read_line(&mut row)
        .unwrap();
    let value: serde_json::Value = serde_json::from_str(&row).unwrap();
    assert_eq!(value["cwd"], directory.to_str().unwrap());
    assert!(value["activation"].is_null());
    assert!(value["startup"].is_null());
    let birth = Birth {
        pid: value["pid"].as_u64().unwrap().try_into().unwrap(),
        start_ticks: value["start_ticks"].as_u64().unwrap(),
    };
    receipt(&plan, "running");
    assert!(!owner.snapshot().unwrap().complete);
    (plan, owner, peer, birth)
}

#[test]
fn running_receipt_waits_for_the_original_child_and_preserves_its_exit() {
    seeddesk_test_seal::seal_test!();
    let directory = directory();
    let (plan, mut owner, mut peer, birth) = child_launch(directory.path());
    let child = owner.pin_descendant(birth).unwrap();
    assert!(!child.exited().unwrap());
    assert_eq!(fs::read_to_string(&plan.report).unwrap(), "running");
    peer.write_all(b"X").unwrap();
    let terminal = owner.finish().unwrap();
    assert_eq!(terminal.exit_code, Some(0));
    assert_eq!(fs::read_to_string(&plan.report).unwrap(), "exit:7");
    child.wait_retired().unwrap();
}

#[test]
fn cancelling_a_launch_retires_the_still_blocked_real_child() {
    seeddesk_test_seal::seal_test!();
    let directory = directory();
    let (plan, mut owner, _peer, birth) = child_launch(directory.path());
    let child = owner.pin_descendant(birth).unwrap();
    owner.cancel().unwrap();
    assert!(owner.finish().unwrap().cancelled);
    child.wait_retired().unwrap();
    assert_eq!(
        fs::read_to_string(plan.report).unwrap(),
        "running",
        "cancellation must not forge child completion"
    );
}

struct Bus {
    owner: OwnedProcess,
    connection: Connection,
    address: String,
}

impl Bus {
    fn start(directory: &Path) -> Self {
        Self::start_named(directory, "seeddesk-autostart-component-bus")
    }

    fn start_named(directory: &Path, name: &str) -> Self {
        let socket = directory.join(name);
        let (reader, writer) = UnixStream::pair().unwrap();
        stream_guard(&reader);
        let mut owner = OwnedProcess::spawn_held(
            ProcessSpec::new("/usr/bin/dbus-daemon", directory)
                .arg("--session")
                .arg("--nofork")
                .arg("--nopidfile")
                .arg(format!("--address=unix:path={}", socket.display()))
                .arg("--print-address=1")
                .stdout(writer.into()),
        )
        .unwrap();
        owner.release().unwrap();
        let mut address = String::new();
        BufReader::new(reader).read_line(&mut address).unwrap();
        assert!(address.starts_with(&format!("unix:path={}", socket.display())));
        // SAFETY: getuid has no preconditions.
        let connection = Connection::open(&socket, unsafe { libc::getuid() }).unwrap();
        Self {
            owner,
            connection,
            address: address.trim().to_owned(),
        }
    }

    fn name(&mut self, member: &str) {
        let mut body = vec![Value::Str(SERVICE.into())];
        if member == "RequestName" {
            body.push(Value::Uint32(0));
        }
        let serial = self
            .connection
            .send(Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, member).with_body(body))
            .unwrap();
        assert_eq!(
            self.connection.await_reply(serial).unwrap().body,
            vec![Value::Uint32(1)]
        );
    }

    fn activation(&mut self) -> Message {
        await_value(|| {
            let calls = self
                .connection
                .receive()
                .unwrap()
                .into_iter()
                .filter(|message| message.kind == MessageKind::MethodCall)
                .collect::<Vec<_>>();
            if calls.is_empty() {
                return None;
            }
            assert_eq!(calls.len(), 1, "autostart repeated the activation");
            let call = calls.into_iter().next().unwrap();
            assert_eq!(call.path.as_deref(), Some(OBJECT));
            assert_eq!(
                call.interface.as_deref(),
                Some("org.freedesktop.Application")
            );
            assert_eq!(call.member.as_deref(), Some("Activate"));
            assert_eq!(call.body, vec![crate::activation_platform_data(None, None)]);
            Some(call)
        })
    }

    fn finish(mut self) {
        drop(self.connection);
        self.owner.cancel().unwrap();
        assert!(self.owner.finish().unwrap().complete);
    }
}

fn activate(directory: &Path, bus: &Bus, mode: &str) -> (Launch, OwnedProcess, UnixStream) {
    activate_with(directory, bus, mode, |spec, _| spec)
}

fn activate_with(
    directory: &Path,
    bus: &Bus,
    mode: &str,
    configure: impl FnOnce(ProcessSpec, i32) -> ProcessSpec,
) -> (Launch, OwnedProcess, UnixStream) {
    let plan = Launch {
        command: vec!["/bin/false".into()],
        directory: None,
        dbus_name: Some(SERVICE.into()),
        report: directory.join("receipt"),
    };
    let (peer, child) = UnixStream::pair().unwrap();
    stream_guard(&peer);
    let spec = helper(&plan, mode)
        .env("DBUS_SESSION_BUS_ADDRESS", &bus.address)
        .env(
            "SEEDDESK_AUTOSTART_NAME_PEER",
            child.as_raw_fd().to_string(),
        );
    let mut owner =
        OwnedProcess::spawn_held(configure(spec, child.as_raw_fd()).pass_fd(child.into())).unwrap();
    owner.release().unwrap();
    (plan, owner, peer)
}

#[test]
fn original_activation_reply_then_name_release_are_separate_completion_barriers() {
    seeddesk_test_seal::seal_test!();
    let directory = directory();
    let mut bus = Bus::start(directory.path());
    // The exact service dispatcher is in place before name ownership releases calls.
    bus.name("RequestName");
    let (plan, mut launch, mut peer) = activate(directory.path(), &bus, "activation");
    let call = bus.activation();
    assert_eq!(fs::read_to_string(&plan.report).unwrap(), "starting");
    assert!(!launch.snapshot().unwrap().complete);
    bus.connection
        .send(Message::reply_to(&call, Vec::new()))
        .unwrap();
    bus.connection.flush().unwrap();
    receipt(&plan, "running");
    require_held_name(&mut peer).unwrap();
    assert!(
        !launch.snapshot().unwrap().complete,
        "an activation reply ended service lifetime"
    );
    bus.name("ReleaseName");
    peer.write_all(b"X").unwrap();
    assert_eq!(launch.finish().unwrap().exit_code, Some(0));
    assert_eq!(fs::read_to_string(plan.report).unwrap(), "success");
    bus.finish();
}

#[test]
fn refusing_the_original_activation_reports_failure_without_success() {
    seeddesk_test_seal::seal_test!();
    let directory = directory();
    let mut bus = Bus::start(directory.path());
    bus.name("RequestName");
    let (plan, mut launch, _peer) = activate(directory.path(), &bus, "activation-error");
    let call = bus.activation();
    bus.connection
        .send(Message::error_to(
            &call,
            "a.seeddesk.Refused",
            "held fixture refused",
        ))
        .unwrap();
    bus.connection.flush().unwrap();
    assert_eq!(launch.finish().unwrap().exit_code, Some(0));
    assert_eq!(fs::read_to_string(plan.report).unwrap(), "failed");
    bus.name("ReleaseName");
    bus.finish();
}

#[test]
fn an_application_answering_after_the_call_bound_is_a_started_application() {
    seeddesk_test_seal::seal_test!();
    let directory = directory();
    let clock = seeddesk_core::clock::harness::HarnessClock::install(directory.path());
    clock.opt_in_watchdog(seeddesk_core::clock::Watchdog::named("dbus.reply"));
    let mut bus = Bus::start(directory.path());
    bus.name("RequestName");
    let (plan, mut launch, mut peer) =
        activate_with(directory.path(), &bus, "activation", |spec, fd| {
            spec.env(ANSWER_PEER, fd.to_string())
        });
    let call = bus.activation();
    require_awaited_answer(&mut peer);
    clock.advance(Duration::from_secs(3600));
    wake_caller(&mut bus.connection, &call);
    peer.write_all(b"X").unwrap();
    // It looked again, an hour on, and waits.
    require_awaited_answer(&mut peer);
    assert!(!launch.snapshot().unwrap().complete);
    assert_eq!(fs::read_to_string(&plan.report).unwrap(), "starting");
    bus.connection
        .send(Message::reply_to(&call, Vec::new()))
        .unwrap();
    bus.connection.flush().unwrap();
    release_until_name_held(&mut peer);
    assert_eq!(fs::read_to_string(&plan.report).unwrap(), "running");
    bus.name("ReleaseName");
    peer.write_all(b"X").unwrap();
    assert_eq!(launch.finish().unwrap().exit_code, Some(0));
    assert_eq!(fs::read_to_string(plan.report).unwrap(), "success");
    bus.finish();
}

#[test]
fn an_application_ending_unanswered_ends_its_launch() {
    seeddesk_test_seal::seal_test!();
    let directory = directory();
    let mut bus = Bus::start(directory.path());
    bus.name("RequestName");
    let (plan, mut launch, _peer) = activate(directory.path(), &bus, "activation-error");
    let _unanswered = bus.activation();
    bus.connection.close();
    let Bus {
        mut owner,
        connection,
        ..
    } = bus;
    drop(connection);
    assert_eq!(launch.finish().unwrap().exit_code, Some(0));
    assert_eq!(fs::read_to_string(plan.report).unwrap(), "failed");
    owner.cancel().unwrap();
    assert!(owner.finish().unwrap().complete);
}

/// Opening an application that is already running and not answering delivers
/// the call once and ends well, so opening it again and again leaves nothing
/// waiting, whether it runs on an earlier launch's bus or on this one.
#[test]
fn a_running_application_that_never_answers_keeps_no_launch_waiting() {
    seeddesk_test_seal::seal_test!();
    let directory = directory();
    let clock = seeddesk_core::clock::harness::HarnessClock::install(directory.path());
    let mut application = Bus::start(directory.path());
    let fresh = Bus::start_named(directory.path(), "a-later-launch-bus");
    application.name("RequestName");
    for own_bus in [false, true] {
        let bus = if own_bus { &application } else { &fresh };
        let (plan, mut launch, _peer) = activate(directory.path(), bus, "reuse");
        let call = application.activation();
        clock.advance(crate::APPLICATION_ANSWER_WAIT - Duration::from_millis(1));
        let guard = seeddesk_test_seal::hang_guard::deadline(GUARD);
        assert!(
            clock.still_waiting_on(crate::APPLICATION_ANSWER, &|| {
                seeddesk_test_seal::hang_guard::remaining(guard)
            }),
            "the launch stopped listening before its bound"
        );
        clock.advance(Duration::from_millis(1));
        assert_eq!(launch.finish().unwrap().exit_code, Some(0));
        assert_eq!(fs::read_to_string(&plan.report).unwrap(), "success");
        // The application still has the call, and its name, and can answer.
        application
            .connection
            .send(Message::reply_to(&call, Vec::new()))
            .unwrap();
        application.name("ReleaseName");
        application.name("RequestName");
        fs::remove_file(plan.report).unwrap();
    }
    fresh.finish();
    application.finish();
}

#[test]
fn premature_activation_completion_cannot_satisfy_the_name_owner_checkpoint() {
    seeddesk_test_seal::seal_test!();
    let directory = directory();
    let mut bus = Bus::start(directory.path());
    bus.name("RequestName");
    let (plan, mut launch, mut peer) = activate(directory.path(), &bus, "premature-activation");
    let call = bus.activation();
    bus.connection
        .send(Message::reply_to(&call, Vec::new()))
        .unwrap();
    bus.connection.flush().unwrap();
    assert!(
        require_held_name(&mut peer).is_err(),
        "a premature return passed the lifetime oracle"
    );
    assert_eq!(launch.finish().unwrap().exit_code, Some(0));
    assert_eq!(fs::read_to_string(plan.report).unwrap(), "success");
    bus.name("ReleaseName");
    bus.finish();
}

#[test]
#[ignore = "owned subprocess entry for autostart component tests"]
fn launch_helper() {
    let Ok(mode) = std::env::var("SEEDDESK_AUTOSTART_COMPONENT") else {
        return;
    };
    let plan: Launch =
        serde_json::from_str(&std::env::var("SEEDDESK_AUTOSTART_PLAN").unwrap()).unwrap();
    let result = run(&plan, |name| {
        if mode == "premature-activation" {
            // Deliberately broken substitute: it receives the real method reply
            // but omits the production service-lifetime wait. The parent must
            // reject it even though its final receipt looks successful.
            let address = std::env::var("DBUS_SESSION_BUS_ADDRESS").unwrap();
            // SAFETY: getuid has no preconditions.
            let mut connection =
                Connection::open(&crate::unix_socket_from_bus_address(&address)?, unsafe {
                    libc::getuid()
                })?;
            let serial = connection.send(
                Message::call(name, OBJECT, "org.freedesktop.Application", "Activate")
                    .with_body(vec![crate::activation_platform_data(None, None)]),
            )?;
            connection.await_reply(serial)?;
            return Ok(());
        }
        crate::deliver_dbus_application_call_on_bus(
            name,
            &crate::dbus_application_object_path(name),
            "Activate",
            vec![crate::activation_platform_data(None, None)],
            mode == "reuse",
            Some(&plan.report),
        )
    });
    assert_eq!(result.is_err(), mode == "activation-error", "{result:?}");
}
