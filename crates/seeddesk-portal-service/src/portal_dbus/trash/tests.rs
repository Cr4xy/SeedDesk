//! Fixtures advance worker transitions explicitly, independent of schedules.
#[path = "relay_tests.rs"]
mod relay_tests;
#[path = "runtime_tests.rs"]
mod runtime_tests;
use super::*;
use crate::portal_trash::{Completion, FailureReason};
use std::{
    collections::VecDeque,
    fs::{File, OpenOptions},
    os::fd::{AsRawFd, OwnedFd},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Mutex,
    },
};
use worker::{Backend, Control, Input, Lease, Outcome, Prepared, Runner, Settlement};

struct PreparedFile {
    outcome: Outcome,
    puts: Arc<AtomicUsize>,
}
impl Prepared for PreparedFile {
    fn revalidate(&self) -> Result<(), FailureReason> {
        Ok(())
    }
    fn put(self: Box<Self>) -> Outcome {
        self.puts.fetch_add(1, Ordering::AcqRel);
        self.outcome
    }
}

struct FakeBackend {
    outcome: Outcome,
    prepares: Arc<AtomicUsize>,
    puts: Arc<AtomicUsize>,
    // A fixture may require a regular O_RDWR descriptor. This models the
    // typed adapter's refusal without inspecting any live user path.
    validate_fd: bool,
}
impl Backend for FakeBackend {
    fn prepare(&self, _pid: u32, descriptor: OwnedFd) -> Result<Box<dyn Prepared>, FailureReason> {
        self.prepares.fetch_add(1, Ordering::AcqRel);
        if self.validate_fd {
            // SAFETY: the fixture owns this descriptor; F_GETFL reads its mode.
            let flags = unsafe { libc::fcntl(descriptor.as_raw_fd(), libc::F_GETFL) };
            let file = File::from(descriptor);
            if flags < 0
                || flags & libc::O_ACCMODE != libc::O_RDWR
                || !file.metadata().map_err(|_| FailureReason::Io)?.is_file()
            {
                return Err(FailureReason::Unsupported);
            }
        }
        Ok(Box::new(PreparedFile {
            outcome: self.outcome.clone(),
            puts: self.puts.clone(),
        }))
    }
}

struct FakeLease<'a> {
    finished: &'a Mutex<Vec<Completion>>,
    allow: bool,
    cancel_at_commit: Option<&'a Control>,
    acknowledged: bool,
}
impl Lease for FakeLease<'_> {
    fn commit(&mut self, _pid: u32) -> bool {
        if let Some(control) = self.cancel_at_commit {
            control.cancel();
        }
        self.allow
    }
    fn finish(&mut self, outcome: &Outcome) -> bool {
        self.finished.lock().unwrap().push(outcome.completion());
        self.acknowledged
    }
}

struct FakeRunner {
    backend: FakeBackend,
    finished: Mutex<Vec<Completion>>,
    allow: bool,
    cancel_at_commit: bool,
    acknowledged: std::sync::atomic::AtomicBool,
}
impl Runner for FakeRunner {
    fn run(&self, input: Input, control: &Control) -> Settlement {
        let mut lease = FakeLease {
            finished: &self.finished,
            allow: self.allow,
            cancel_at_commit: self.cancel_at_commit.then_some(control),
            acknowledged: self.acknowledged.load(Ordering::Acquire),
        };
        worker::run_admitted(&self.backend, input, control, &mut lease)
    }
}

struct Fixture {
    state: State,
    queued: Arc<Mutex<VecDeque<Work>>>,
    workers: Arc<AtomicUsize>,
    runner: Arc<FakeRunner>,
}
impl Fixture {
    fn new(outcome: Outcome) -> Self {
        Self::configured(outcome, false, true, false)
    }
    fn configured(
        outcome: Outcome,
        validate_fd: bool,
        allow: bool,
        cancel_at_commit: bool,
    ) -> Self {
        let runner = Arc::new(FakeRunner {
            backend: FakeBackend {
                outcome,
                prepares: Arc::new(AtomicUsize::new(0)),
                puts: Arc::new(AtomicUsize::new(0)),
                validate_fd,
            },
            finished: Mutex::new(Vec::new()),
            allow,
            cancel_at_commit,
            acknowledged: std::sync::atomic::AtomicBool::new(true),
        });
        let queued = Arc::new(Mutex::new(VecDeque::new()));
        let mut state = State::new(runner.clone());
        state.manual = Some(queued.clone());
        Self {
            state,
            queued,
            workers: Arc::new(AtomicUsize::new(0)),
            runner,
        }
    }
    fn handle(&mut self, call: &Message) -> Vec<Message> {
        self.state
            .handle(call, Some(std::process::id()), &self.workers)
            .unwrap()
    }
    fn run(&self) {
        self.queued.lock().unwrap().pop_front().unwrap().run();
    }
    fn puts(&self) -> usize {
        self.runner.backend.puts.load(Ordering::Acquire)
    }
}

fn method(serial: u32, owner: &str, fd: OwnedFd) -> Message {
    let mut call = Message::call(
        "org.freedesktop.portal.Desktop",
        PORTAL_PATH,
        INTERFACE,
        "TrashFile",
    );
    call.serial = serial;
    call.sender = Some(owner.to_owned());
    let value = call.attach_unix_fd(fd).unwrap();
    call.body = vec![value];
    call
}
fn file_call(serial: u32, owner: &str) -> Message {
    method(serial, owner, tempfile::tempfile().unwrap().into())
}
fn result(reply: &Message, value: u32, serial: u32, owner: &str) {
    assert_eq!(reply.kind, MessageKind::MethodReturn);
    assert_eq!(reply.body, vec![Value::Uint32(value)]);
    assert_eq!(reply.reply_serial, Some(serial));
    assert_eq!(reply.destination.as_deref(), Some(owner));
    assert_eq!(reply.path, None);
    assert_eq!(reply.member, None);
    assert_eq!(reply.interface, None);
}

use crate::portal_dbus::contract_test_support::{
    assert_error_reply, assert_introspection, assert_single_error,
};

#[test]
fn trash_direct_reply_validation_fd_selection_and_outcomes() {
    // Direct deferred reply without request object, and worker slot lifecycle.
    let mut f = Fixture::new(Outcome::Moved(None));
    assert!(f.handle(&file_call(37, ":1.11")).is_empty());
    assert_eq!(f.runner.backend.prepares.load(Ordering::Acquire), 0);
    assert!(f.state.poll().is_empty());
    assert!(f.state.has_pending());
    assert_eq!(f.state.wait_duration(), Some(PENDING_POLL));
    f.run();
    assert_eq!(f.puts(), 1);
    assert_eq!(f.workers.load(Ordering::Acquire), 1);
    let replies = f.state.poll();
    assert_eq!(replies.len(), 1);
    result(&replies[0], 1, 37, ":1.11");
    assert_eq!(f.workers.load(Ordering::Acquire), 0);
    assert!(!f.state.has_pending());
    assert_eq!(f.state.wait_duration(), None);
    assert!(f.state.poll().is_empty());

    // Malformed signature / fd index / missing authenticated identity never dispatch.
    let call = file_call(1, ":1.11");
    for body in [
        vec![],
        vec![Value::Uint32(0)],
        vec![Value::Variant(Box::new(Value::UnixFd(0)))],
        vec![Value::UnixFd(0), Value::Str(String::new())],
        vec![Value::UnixFd(1)],
        vec![Value::UnixFd(u32::MAX)],
    ] {
        let mut malformed = call.clone();
        malformed.body = body;
        assert_error_reply(&f.handle(&malformed), INVALID_ARGS);
    }
    for pid in [None, Some(0)] {
        result(
            &f.state.handle(&call, pid, &f.workers).unwrap()[0],
            0,
            1,
            ":1.11",
        );
    }
    let mut untrusted = call;
    untrusted.sender = Some("org.example.Untrusted".into());
    assert_error_reply(&f.handle(&untrusted), INVALID_ARGS);
    assert!(f.queued.lock().unwrap().is_empty());
    assert_eq!(f.workers.load(Ordering::Acquire), 0);

    // Worker refuses non-O_RDWR / non-regular descriptors and selects referenced fd index.
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("synthetic-file");
    OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&path)
        .unwrap();
    let mut f = Fixture::configured(Outcome::Moved(None), true, true, false);
    let (pipe, _peer) = std::os::unix::net::UnixStream::pair().unwrap();
    let bad_fds: Vec<OwnedFd> = vec![
        File::open(&path).unwrap().into(),
        OpenOptions::new().write(true).open(&path).unwrap().into(),
        File::open(directory.path()).unwrap().into(),
        pipe.into(),
    ];
    for (index, fd) in bad_fds.into_iter().enumerate() {
        let serial = index as u32 + 1;
        assert!(f.handle(&method(serial, ":1.11", fd)).is_empty());
        f.run();
        result(&f.state.poll()[0], 0, serial, ":1.11");
    }
    assert_eq!(f.puts(), 0);
    let rw_fd = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
        .unwrap();
    assert!(f.handle(&method(20, ":1.11", rw_fd.into())).is_empty());
    f.run();
    result(&f.state.poll()[0], 1, 20, ":1.11");
    assert_eq!(f.puts(), 1);
    assert!(path.exists());

    let mut multi = method(21, ":1.11", File::open(directory.path()).unwrap().into());
    let regular = multi
        .attach_unix_fd(tempfile::tempfile().unwrap().into())
        .unwrap();
    multi.body = vec![regular];
    assert!(f.handle(&multi).is_empty());
    f.run();
    result(&f.state.poll()[0], 1, 21, ":1.11");

    // Only verified Moved returns 1; operational failures never retry the backend.
    for (outcome, completion) in [
        (Outcome::NotMoved(None), Completion::NotMoved),
        (Outcome::Restored(None), Completion::Restored),
        (
            Outcome::RecoveryRequired(None),
            Completion::RecoveryRequired,
        ),
    ] {
        let mut f = Fixture::new(outcome);
        assert!(f.handle(&file_call(1, ":1.11")).is_empty());
        f.run();
        result(&f.state.poll()[0], 0, 1, ":1.11");
        assert_eq!(*f.runner.finished.lock().unwrap(), vec![completion]);
        assert_eq!(f.puts(), 1);
    }
}

#[test]
fn trash_cancellation_commit_boundaries_and_owner_loss() {
    // Owner loss before commit cancels without freeing worker early; other owner succeeds.
    let mut f = Fixture::new(Outcome::Moved(None));
    assert!(f.handle(&file_call(1, ":1.11")).is_empty());
    assert!(f.handle(&file_call(1, ":1.12")).is_empty());
    f.state.sender_disconnected(":1.11");
    assert_eq!(f.workers.load(Ordering::Acquire), 2);
    assert!(f.state.has_pending());
    f.run();
    assert_eq!(f.puts(), 0);
    assert!(f.state.poll().is_empty());
    assert_eq!(f.workers.load(Ordering::Acquire), 1);
    f.run();
    result(&f.state.poll()[0], 1, 1, ":1.12");
    assert_eq!(f.puts(), 1);

    // Owner loss after commit settles without rollback or reply.
    let mut f = Fixture::new(Outcome::Moved(None));
    assert!(f.handle(&file_call(1, ":1.11")).is_empty());
    let control = f.state.pending.values().next().unwrap().control.clone();
    assert!(control.commit());
    f.state.sender_disconnected(":1.11");
    assert!(control.committing());
    assert!(!control.cancelled());
    let work = f.queued.lock().unwrap().pop_front().unwrap();
    let _ = work.answers.send(Answer {
        operation: work.operation,
        settlement: Settlement {
            outcome: Outcome::Moved(None),
            accounted: true,
        },
        _permit: work.permit,
    });
    assert_eq!(f.workers.load(Ordering::Acquire), 1);
    assert!(f.state.poll().is_empty());
    assert_eq!(f.workers.load(Ordering::Acquire), 0);
    assert_eq!(f.puts(), 0);

    // Cancellation at commit or refused commit both prevent the move and report NotMoved once.
    for (allow, cancel_at_commit) in [(true, true), (false, false)] {
        let mut f = Fixture::configured(Outcome::Moved(None), false, allow, cancel_at_commit);
        assert!(f.handle(&file_call(1, ":1.11")).is_empty());
        f.run();
        result(&f.state.poll()[0], 0, 1, ":1.11");
        assert_eq!(f.puts(), 0);
        assert_eq!(
            *f.runner.finished.lock().unwrap(),
            vec![Completion::NotMoved]
        );
    }

    // Committing work ignores late cancellation and attempts backend once.
    struct CancelsDuringPut<'a> {
        control: &'a Control,
        puts: &'a AtomicUsize,
    }
    impl Prepared for CancelsDuringPut<'_> {
        fn revalidate(&self) -> Result<(), FailureReason> {
            Ok(())
        }
        fn put(self: Box<Self>) -> Outcome {
            assert!(self.control.committing());
            self.control.cancel();
            assert!(self.control.committing());
            assert!(!self.control.cancelled());
            self.puts.fetch_add(1, Ordering::AcqRel);
            Outcome::Moved(None)
        }
    }
    let control = Control::new();
    let puts = AtomicUsize::new(0);
    let prepared = Box::new(CancelsDuringPut {
        control: &control,
        puts: &puts,
    });
    assert!(control.commit());
    assert_eq!(prepared.put().result(), 1);
    assert_eq!(puts.load(Ordering::Acquire), 1);
}

#[test]
fn trash_stale_answers_bus_loss_quota_and_lost_drain_ack() {
    // Late answer cannot apply to a new owner or reused serial.
    let mut f = Fixture::new(Outcome::Moved(None));
    let old = file_call(5, ":1.11");
    assert!(f.handle(&old).is_empty());
    let old_operation = *f.state.pending.keys().next().unwrap();
    f.state.sender_disconnected(":1.11");
    assert_error_reply(&f.handle(&old), INVALID_ARGS);
    assert!(f.handle(&file_call(5, ":1.12")).is_empty());
    f.run();
    assert!(f.state.poll().is_empty());
    f.run();
    result(&f.state.poll()[0], 1, 5, ":1.12");
    assert!(f.handle(&old).is_empty());
    let new_operation = *f.state.pending.keys().next().unwrap();
    assert_ne!(old_operation, new_operation);
    let count = Arc::new(AtomicUsize::new(0));
    f.state
        .answers
        .send(Answer {
            operation: old_operation,
            settlement: Settlement {
                outcome: Outcome::Moved(None),
                accounted: true,
            },
            _permit: CounterPermit::acquire(&count, 1).unwrap(),
        })
        .unwrap();
    assert!(f.state.poll().is_empty());
    assert!(f.state.pending.contains_key(&new_operation));
    f.run();
    result(&f.state.poll()[0], 1, 5, ":1.11");

    // Bus loss retains pending slots until workers are drained and refuses later calls.
    let mut f = Fixture::new(Outcome::Moved(None));
    assert!(f.handle(&file_call(1, ":1.11")).is_empty());
    f.state.disconnect();
    assert_eq!(f.workers.load(Ordering::Acquire), 1);
    assert!(f.state.has_pending());
    f.run();
    assert_eq!(f.puts(), 0);
    assert!(f.state.poll().is_empty());
    assert!(!f.state.has_pending());
    result(&f.handle(&file_call(2, ":1.12"))[0], 0, 2, ":1.12");

    // Shared helper bound and no-reply draining.
    let mut f = Fixture::new(Outcome::Moved(None));
    let other = CounterPermit::acquire(&f.workers, WORKERS).unwrap();
    for serial in 1..WORKERS as u32 {
        assert!(f.handle(&file_call(serial, ":1.11")).is_empty());
    }
    result(&f.handle(&file_call(99, ":1.11"))[0], 0, 99, ":1.11");
    assert_eq!(f.workers.load(Ordering::Acquire), WORKERS);
    for _ in 1..WORKERS {
        f.run();
    }
    assert_eq!(f.state.poll().len(), WORKERS - 1);
    drop(other);
    let mut call = file_call(100, ":1.11").without_reply();
    assert!(f.handle(&call).is_empty());
    f.run();
    assert!(f.state.poll().is_empty());
    assert_eq!(f.workers.load(Ordering::Acquire), 0);
    call.body.clear();
    assert!(f.handle(&call).is_empty());

    // Lost drain ack retains quota and true result without replaying.
    let mut f = Fixture::new(Outcome::Moved(None));
    f.runner.acknowledged.store(false, Ordering::Release);
    let call = file_call(1, ":1.11");
    assert!(f.handle(&call).is_empty());
    f.run();
    result(&f.state.poll()[0], 1, 1, ":1.11");
    assert_eq!(f.puts(), 1);
    assert_eq!(f.workers.load(Ordering::Acquire), 1);
    assert_eq!(f.state.retained_count(), 1);
    assert!(f.state.has_pending());
    assert_eq!(f.state.wait_duration(), None);
    assert!(f.state.poll().is_empty());
    assert_error_reply(&f.handle(&call), INVALID_ARGS);
    f.state.sender_disconnected(":1.11");
    assert!(f.state.poll().is_empty());
    assert_eq!(f.workers.load(Ordering::Acquire), 1);
    let retained = f
        .state
        .pending
        .values()
        .next()
        .unwrap()
        .retained
        .as_ref()
        .unwrap();
    assert_eq!(retained.settlement.outcome.completion(), Completion::Moved);
    assert_eq!(f.puts(), 1);
}

#[track_caller]
fn bus_message(
    connection: &mut crate::dbus::Connection,
    matches: impl Fn(&Message) -> bool,
) -> Message {
    crate::test_dbus::wait_for_message(
        connection,
        Duration::from_secs(60),
        "the private bus did not deliver its next message",
        matches,
    )
}

#[test]
fn private_bus_transports_fd_and_direct_integer_reply_without_request_signals() {
    use crate::dbus::{BUS_INTERFACE, INTROSPECTABLE_INTERFACE, PROPERTIES_INTERFACE};
    let bus = crate::test_dbus::TestDbusDaemon::start();
    let mut service = bus.open();
    let portal_name = "org.freedesktop.portal.Desktop";
    assert_eq!(
        crate::test_dbus::request_name(&mut service, portal_name, 0).body,
        vec![Value::Uint32(1)]
    );
    let mut client = bus.open();
    let mut f = Fixture::configured(Outcome::Moved(None), true, true, false);
    let roundtrip = |client: &mut crate::dbus::Connection,
                     service: &mut crate::dbus::Connection,
                     call: Message,
                     iface: &str,
                     member: &str,
                     respond: &mut dyn FnMut(&Message) -> Message|
     -> Message {
        let serial = client.send(call).unwrap();
        client.flush().unwrap();
        let incoming = bus_message(service, |m| m.is(iface, member));
        let reply = respond(&incoming);
        service.send(reply).unwrap();
        service.flush().unwrap();
        bus_message(client, |m| m.reply_serial == Some(serial))
    };

    // SCM_RIGHTS selects the referenced second fd; daemon authenticates caller PID.
    let mut call = Message::call(portal_name, PORTAL_PATH, INTERFACE, "TrashFile");
    call.attach_unix_fd(File::open(bus.directory()).unwrap().into())
        .unwrap();
    let fd = call
        .attach_unix_fd(tempfile::tempfile().unwrap().into())
        .unwrap();
    call.body = vec![fd];
    let serial = client.send(call).unwrap();
    client.flush().unwrap();
    let incoming = bus_message(&mut service, |m| m.is(INTERFACE, "TrashFile"));
    assert_eq!(incoming.serial, serial);
    assert_eq!(incoming.sender.as_deref(), Some(client.unique_name()));
    let pid = crate::test_dbus::query_sender_pid(&mut service, client.unique_name());
    assert_eq!(pid, std::process::id());
    assert!(f
        .state
        .handle(&incoming, Some(pid), &f.workers)
        .unwrap()
        .is_empty());
    assert!(f.state.poll().is_empty());
    f.run();
    let replies = f.state.poll();
    assert_eq!(replies.len(), 1);
    result(&replies[0], 1, serial, client.unique_name());
    service.send(replies.into_iter().next().unwrap()).unwrap();
    service.flush().unwrap();
    let reply = bus_message(&mut client, |m| m.reply_serial == Some(serial));
    assert_eq!(
        (reply.kind, &reply.body),
        (MessageKind::MethodReturn, &vec![Value::Uint32(1)])
    );
    assert!(f.state.poll().is_empty());

    // Wrong signature yields method error without pending work.
    let refused = roundtrip(
        &mut client,
        &mut service,
        Message::call(portal_name, PORTAL_PATH, INTERFACE, "TrashFile")
            .with_body(vec![Value::Uint32(0)]),
        INTERFACE,
        "TrashFile",
        &mut |incoming| {
            let mut replies = f.handle(incoming);
            assert_eq!(replies.len(), 1);
            replies.pop().unwrap()
        },
    );
    assert_single_error(&refused, INVALID_ARGS);
    assert_eq!(f.puts(), 1);
    assert!(f.state.pending.is_empty());

    let introspect = roundtrip(
        &mut client,
        &mut service,
        Message::call(
            portal_name,
            PORTAL_PATH,
            INTROSPECTABLE_INTERFACE,
            "Introspect",
        ),
        INTROSPECTABLE_INTERFACE,
        "Introspect",
        &mut |incoming| {
            Message::reply_to(
                incoming,
                vec![Value::Str(format!("<node>{INTROSPECTION}</node>"))],
            )
        },
    );
    assert_introspection(
        introspect.body[0].as_str().unwrap(),
        &[
            "name=\"TrashFile\"",
            "type=\"h\" direction=\"in\"",
            "type=\"u\" direction=\"out\"",
        ],
        &["org.freedesktop.portal.Request", "name=\"Close\""],
        None,
    );
    let version = roundtrip(
        &mut client,
        &mut service,
        Message::call(portal_name, PORTAL_PATH, PROPERTIES_INTERFACE, "Get").with_body(vec![
            Value::Str(INTERFACE.into()),
            Value::Str("version".into()),
        ]),
        PROPERTIES_INTERFACE,
        "Get",
        &mut |incoming| {
            assert_eq!(
                incoming.body,
                vec![Value::Str(INTERFACE.into()), Value::Str("version".into())]
            );
            Message::reply_to(
                incoming,
                vec![Value::Variant(Box::new(Value::Uint32(VERSION)))],
            )
        },
    );
    assert_eq!(
        version.body,
        vec![Value::Variant(Box::new(Value::Uint32(1)))]
    );

    // Forged PID vs missing daemon PID without dispatching work.
    for forged_pid in [true, false] {
        let mut call = Message::call(portal_name, PORTAL_PATH, INTERFACE, "TrashFile");
        let fd = call
            .attach_unix_fd(tempfile::tempfile().unwrap().into())
            .unwrap();
        call.body = if forged_pid {
            vec![fd, Value::Uint32(1)]
        } else {
            vec![fd]
        };
        let reply = roundtrip(
            &mut client,
            &mut service,
            call,
            INTERFACE,
            "TrashFile",
            &mut |inc| {
                let mut replies = f.state.handle(inc, None, &f.workers).unwrap();
                assert_eq!(replies.len(), 1);
                replies.pop().unwrap()
            },
        );
        if forged_pid {
            assert_single_error(&reply, INVALID_ARGS);
        } else {
            assert_eq!(reply.body, vec![Value::Uint32(0)]);
        }
    }
    assert_eq!(f.puts(), 1);

    // Real NameOwnerChanged disappearance cancels pending worker before execution.
    let owner = client.unique_name().to_owned();
    crate::test_dbus::add_match(
        &mut service,
        &format!(
            "type='signal',interface='org.freedesktop.DBus',member='NameOwnerChanged',arg0='{owner}'"
        ),
    );
    let mut call = Message::call(portal_name, PORTAL_PATH, INTERFACE, "TrashFile");
    let fd = call
        .attach_unix_fd(tempfile::tempfile().unwrap().into())
        .unwrap();
    call.body = vec![fd];
    client.send(call).unwrap();
    client.flush().unwrap();
    let incoming = bus_message(&mut service, |m| m.is(INTERFACE, "TrashFile"));
    assert!(f.handle(&incoming).is_empty());
    // SAFETY: client owns this connected socket. End it before drop so a
    // concurrent fork cannot retain the bus ownership until its next exec.
    unsafe {
        libc::shutdown(client.fd(), libc::SHUT_RDWR);
    }
    client.close();
    drop(client);
    let gone = bus_message(&mut service, |m| {
        m.is(BUS_INTERFACE, "NameOwnerChanged")
            && m.body.first().and_then(Value::as_str) == Some(owner.as_str())
    });
    assert_eq!(gone.body.last().and_then(Value::as_str), Some(""));
    f.state.sender_disconnected(&owner);
    assert_eq!(f.workers.load(Ordering::Acquire), 1);
    f.run();
    assert!(f.state.poll().is_empty());
    assert_eq!(f.workers.load(Ordering::Acquire), 0);
    assert_eq!(f.puts(), 1);
    // SAFETY: service also owns a connected socket, now with no queued work.
    unsafe {
        libc::shutdown(service.fd(), libc::SHUT_RDWR);
    }
    service.close();
}
