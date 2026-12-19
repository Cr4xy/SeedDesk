//! Tests the real location dispatcher against scripted broker and helper peers (no FUSE mount).
//! Helper descendant supervision is real; receipts are released explicitly and absence is asserted
//! only after joining the producing worker.

use super::*;
use seeddesk_core::{clock::harness::HarnessClock, desktop_service};
use std::{
    io::{BufRead, BufReader},
    os::{
        fd::{FromRawFd, OwnedFd},
        unix::net::UnixStream,
    },
    sync::{
        atomic::{AtomicBool, Ordering},
        PoisonError,
    },
};

/// A real-time bound catches a broken fixture, never decides service behaviour.
const STALL: Duration = Duration::from_secs(30);
const HELPER_ENV: &str = "SEEDDESK_NETWORK_TEST_HELPER";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Checkpoint {
    Probe,
    Turn,
    Question,
    QuestionWaiting,
}

#[derive(Default)]
struct Release {
    answer: Mutex<Option<bool>>,
    changed: Condvar,
}

impl Release {
    fn complete(&self, answer: bool) {
        let mut slot = self.answer.lock().unwrap_or_else(PoisonError::into_inner);
        // Cleanup can release an already completed barrier, but can never
        // replace its outcome with a second completion.
        if slot.is_none() {
            *slot = Some(answer);
            self.changed.notify_all();
        }
    }

    fn wait(&self) -> bool {
        let mut slot = self.answer.lock().unwrap_or_else(PoisonError::into_inner);
        while slot.is_none() {
            slot = self.changed.wait(slot).unwrap();
        }
        slot.unwrap()
    }
}

struct Reached {
    attempt: Attempt,
    checkpoint: Checkpoint,
    question: Option<u64>,
    release: Arc<Release>,
}

struct PeerHost {
    broker: PathBuf,
    helper: PathBuf,
    reached: mpsc::Sender<Reached>,
    releases: Mutex<Vec<Arc<Release>>>,
    workers: Mutex<Vec<thread::JoinHandle<()>>>,
    closing: AtomicBool,
}

impl PeerHost {
    fn checkpoint(&self, attempt: Attempt, checkpoint: Checkpoint, question: Option<u64>) -> bool {
        let release = Arc::new(Release::default());
        {
            let mut releases = self.releases.lock().unwrap();
            if self.closing.load(Ordering::Acquire) {
                return false;
            }
            releases.push(Arc::clone(&release));
        }
        if self
            .reached
            .send(Reached {
                attempt,
                checkpoint,
                question,
                release: Arc::clone(&release),
            })
            .is_err()
        {
            return false;
        }
        release.wait()
    }

    fn release_all(&self) {
        let releases = self.releases.lock().unwrap_or_else(PoisonError::into_inner);
        self.closing.store(true, Ordering::Release);
        for release in releases.iter() {
            release.complete(false);
        }
    }

    fn join(&self) -> Vec<String> {
        // The listener has already retired; no new request can add work.
        let deadline = seeddesk_test_seal::hang_guard::deadline(STALL);
        let mut errors = Vec::new();
        loop {
            let Some(worker) = self
                .workers
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .pop()
            else {
                return errors;
            };
            join_worker(worker, deadline, "location-service worker", &mut errors);
        }
    }
}

impl Host for PeerHost {
    fn broker_socket(&self) -> PathBuf {
        self.broker.clone()
    }

    fn helper_command<'a>(&self) -> Result<(ChildCommand<'a>, PathBuf)> {
        let mut command = ChildCommand::new(Program::path(&self.helper));
        command
            .envs(std::env::vars_os())
            .current_dir(std::env::current_dir()?)
            .env(HELPER_ENV, self.helper.with_extension("socket"));
        command.env(
            seeddesk_core::clock::HARNESS_CLOCK_VARIABLE,
            std::env::var_os(seeddesk_core::clock::HARNESS_CLOCK_VARIABLE).unwrap(),
        );
        Ok((command, self.helper.clone()))
    }

    fn login_agent(&self) -> Result<Option<PathBuf>> {
        Ok(None)
    }

    fn probe(&self, attempt: Attempt, _path: &Path, _pending: &mut Option<Child>) -> bool {
        self.checkpoint(attempt, Checkpoint::Probe, None)
    }

    fn wait(&self, attempt: Attempt) {
        self.checkpoint(attempt, Checkpoint::Turn, None);
    }

    fn question_published(&self, attempt: Attempt, serial: u64) {
        self.checkpoint(attempt, Checkpoint::Question, Some(serial));
    }

    fn question_waiting(&self, attempt: Attempt, serial: u64) {
        let release = Arc::new(Release::default());
        release.complete(true);
        let _ = self.reached.send(Reached {
            attempt,
            checkpoint: Checkpoint::QuestionWaiting,
            question: Some(serial),
            release,
        });
    }

    fn spawn(&self, work: Box<dyn FnOnce() + Send>) {
        self.workers.lock().unwrap().push(thread::spawn(work));
    }
}

type PendingCall = Arc<Mutex<Option<desktop_service::IncomingServiceCall>>>;

struct BrokerCall {
    operation: mounts::Operation,
    call: PendingCall,
    mounted: Arc<Mutex<Vec<mounts::Mounted>>>,
}

impl BrokerCall {
    fn answer(self, mounted: Vec<mounts::Mounted>, error: Option<&str>) {
        self.complete(mounted, error, false);
    }

    fn lost_reply(self, mounted: Vec<mounts::Mounted>) {
        self.complete(mounted, None, true);
    }

    fn complete(self, mounted: Vec<mounts::Mounted>, error: Option<&str>, lost: bool) {
        *self.mounted.lock().unwrap() = mounted.clone();
        let call = self.call.lock().unwrap().take().expect("one broker reply");
        if !lost {
            let body = serde_json::to_vec(&mounts::Answer {
                mounts: mounted,
                error: error.map(str::to_owned),
                shared_socket: None,
            })
            .unwrap();
            if error.is_none() && matches!(self.operation, mounts::Operation::Mount { .. }) {
                // Deliberately not a FUSE device: only the scripted helper
                // receives what the broker hands over.
                let device: OwnedFd = fs::File::open("/dev/null").unwrap().into();
                desktop_service::answer_call_with_descriptor(&call.connection, &body, &device)
                    .unwrap();
            } else {
                desktop_service::answer_call(&call.connection, &body).unwrap();
            }
        }
    }
}

struct BrokerPeer {
    path: PathBuf,
    worker: Option<thread::JoinHandle<()>>,
    received: mpsc::Receiver<BrokerCall>,
    pending: Arc<Mutex<Vec<PendingCall>>>,
    log: Arc<Mutex<Vec<mounts::Operation>>>,
    closing: Arc<AtomicBool>,
    control: UnixStream,
}

impl BrokerPeer {
    fn start(path: PathBuf, initial: Vec<mounts::Mounted>) -> Self {
        let listener = desktop_service::bind_listener(&path, unsafe { libc::getuid() }).unwrap();
        let mounted = Arc::new(Mutex::new(initial));
        let pending = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::new(Mutex::new(Vec::new()));
        let closing = Arc::new(AtomicBool::new(false));
        let (send, received) = mpsc::channel();
        let kept = Arc::clone(&pending);
        let calls = Arc::clone(&log);
        let ending = Arc::clone(&closing);
        let (control, mut stop) = UnixStream::pair().unwrap();
        let worker = thread::spawn(move || loop {
            let mut ready = [
                libc::pollfd {
                    fd: listener.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: stop.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                },
            ];
            let ready_count =
                unsafe { libc::poll(ready.as_mut_ptr(), ready.len() as libc::nfds_t, -1) };
            if ready_count < 0
                && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted
            {
                continue;
            }
            assert!(ready_count > 0, "broker peer readiness failed");
            if ready[1].revents != 0 {
                let mut byte = [0];
                let _ = stop.read(&mut byte);
                break;
            }
            let call = desktop_service::accept_call(&listener, unsafe { libc::getuid() }).unwrap();
            let value: serde_json::Value = serde_json::from_slice(&call.body).unwrap();
            if value.get("fixture_control").is_some() {
                desktop_service::answer_call(&call.connection, b"{}").unwrap();
                continue;
            }
            assert_eq!(value["service"], "session_filesystem");
            let operation: mounts::Operation =
                serde_json::from_value(value["operation"].clone()).unwrap();
            // The broker mounts with its own FUSE device; nothing is offered.
            assert!(call.descriptor.is_none());
            calls.lock().unwrap().push(operation.clone());
            if matches!(operation, mounts::Operation::List) || ending.load(Ordering::Acquire) {
                desktop_service::answer_call(
                    &call.connection,
                    &serde_json::to_vec(&mounts::Answer {
                        mounts: mounted.lock().unwrap().clone(),
                        error: ending
                            .load(Ordering::Acquire)
                            .then(|| "fixture retiring".into()),
                        shared_socket: None,
                    })
                    .unwrap(),
                )
                .unwrap();
            } else {
                let call = Arc::new(Mutex::new(Some(call)));
                let mut pending = kept.lock().unwrap();
                if ending.load(Ordering::Acquire) {
                    // Cancellation and admission use the same lock. A call
                    // cannot enter the held set just after cleanup drained it.
                    call.lock().unwrap().take();
                    continue;
                }
                pending.push(Arc::clone(&call));
                drop(pending);
                send.send(BrokerCall {
                    operation,
                    call,
                    mounted: Arc::clone(&mounted),
                })
                .unwrap();
            }
        });
        Self {
            path,
            worker: Some(worker),
            received,
            pending,
            log,
            closing,
            control,
        }
    }

    fn next(&self) -> BrokerCall {
        self.received
            .recv_timeout(STALL)
            .expect("service never dispatched its broker request")
    }

    fn barrier(&self) -> Vec<mounts::Operation> {
        desktop_service::call(&self.path, b"{\"fixture_control\":true}", None, None, STALL)
            .unwrap();
        self.log.lock().unwrap().clone()
    }

    #[track_caller]
    fn count_ops(&self) -> (usize, usize) {
        let calls = self.barrier();
        let mounts = calls
            .iter()
            .filter(|op| matches!(op, mounts::Operation::Mount { .. }))
            .count();
        let unmounts = calls
            .iter()
            .filter(|op| matches!(op, mounts::Operation::Unmount { .. }))
            .count();
        (mounts, unmounts)
    }

    fn cancel_pending(&self) {
        let pending = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
        self.closing.store(true, Ordering::Release);
        for call in pending.iter() {
            call.lock().unwrap_or_else(PoisonError::into_inner).take();
        }
    }
}

impl Drop for BrokerPeer {
    fn drop(&mut self) {
        self.cancel_pending();
        let mut errors = Vec::new();
        if let Err(error) = self.control.write_all(&[1]) {
            errors.push(format!("broker peer stop: {error}"));
        }
        if let Some(worker) = self.worker.take() {
            join_worker(
                worker,
                seeddesk_test_seal::hang_guard::deadline(STALL),
                "broker peer",
                &mut errors,
            );
        }
        report_cleanup(errors);
    }
}

fn join_worker(
    worker: thread::JoinHandle<()>,
    deadline: Instant,
    name: &str,
    errors: &mut Vec<String>,
) {
    while !worker.is_finished() && !seeddesk_test_seal::hang_guard::passed(deadline) {
        thread::yield_now();
    }
    if !worker.is_finished() {
        errors.push(format!(
            "{name} did not retire; the enclosing seal retains final custody"
        ));
    } else if worker.join().is_err() {
        errors.push(format!("{name} panicked"));
    }
}

fn report_cleanup(errors: Vec<String>) {
    if !errors.is_empty() {
        let errors = errors.join("; ");
        if thread::panicking() {
            eprintln!("network service fixture cleanup: {errors}");
        } else {
            panic!("network service fixture cleanup: {errors}");
        }
    }
}

struct PendingReply(UnixStream);

impl PendingReply {
    fn finish(mut self) -> Reply {
        self.0.set_read_timeout(Some(STALL)).unwrap();
        wire::read_packet(&mut self.0).expect("service did not complete the admitted request")
    }
}

struct HelperPeer {
    stream: BufReader<UnixStream>,
    pid: u32,
    supervisor: u32,
    identities: Vec<ProcessIdentity>,
    write_admitted: bool,
}

impl HelperPeer {
    fn receive(&mut self) -> serde_json::Value {
        let mut line = String::new();
        assert_ne!(
            self.stream.read_line(&mut line).unwrap(),
            0,
            "helper closed before its receipt"
        );
        serde_json::from_str(&line).unwrap()
    }

    fn send(&mut self, command: &str) {
        writeln!(self.stream.get_mut(), "{command}").unwrap();
    }

    fn retired(&mut self) {
        let mut line = String::new();
        assert_eq!(
            self.stream.read_line(&mut line).unwrap(),
            0,
            "helper produced work after retirement"
        );
        let deadline = seeddesk_test_seal::hang_guard::deadline(STALL);
        for identity in &self.identities {
            loop {
                let mut poll = libc::pollfd {
                    fd: identity.fd.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                };
                let exited = unsafe { libc::poll(&raw mut poll, 1, 0) } == 1;
                let reaped = process_identity(identity.pid)
                    .unwrap()
                    .is_none_or(|(_, birth)| birth != identity.birth);
                if exited && reaped {
                    break;
                }
                assert!(
                    !seeddesk_test_seal::hang_guard::passed(deadline),
                    "the exact helper identity has not exited and been reaped"
                );
                thread::yield_now();
            }
        }
    }
}

struct ProcessIdentity {
    pid: u32,
    birth: u64,
    fd: OwnedFd,
}

fn process_identity(pid: u32) -> std::io::Result<Option<(u32, u64)>> {
    let stat = match fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(stat) => stat,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let fields = stat
        .rsplit_once(')')
        .map(|(_, rest)| rest.split_whitespace().collect::<Vec<_>>())
        .ok_or_else(|| std::io::Error::other("invalid process identity"))?;
    let parent = fields.get(1).and_then(|field| field.parse().ok());
    let birth = fields.get(19).and_then(|field| field.parse().ok());
    match (parent, birth) {
        (Some(parent), Some(birth)) => Ok(Some((parent, birth))),
        _ => Err(std::io::Error::other("incomplete process identity")),
    }
}

struct Harness {
    shared: Shared,
    host: Arc<PeerHost>,
    broker: BrokerPeer,
    reached: mpsc::Receiver<Reached>,
    listener: Option<thread::JoinHandle<()>>,
    helper_listener: UnixListener,
    clock: &'static HarnessClock,
    home: tempfile::TempDir,
    listener_closed: Arc<AtomicBool>,
}

impl Harness {
    fn new() -> Self {
        assert!(
            !Path::new("/dev/fuse").exists(),
            "the service-peer fixture must not gain a FUSE device"
        );
        // tempfile's default directory mode follows the process umask. Create
        // the broker's parent private from birth, as bind_listener requires.
        let home = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        let clock = HarnessClock::install(home.path());
        // Subprocesses join this exact clock; production ignores it without
        // its explicit harness-clock feature.
        std::env::set_var(seeddesk_core::clock::HARNESS_CLOCK_VARIABLE, clock.path());
        let broker = BrokerPeer::start(home.path().join("broker"), Vec::new());
        let helper = home.path().join("helper");
        let executable = std::env::current_exe().unwrap();
        let quoted = executable.to_string_lossy().replace('\'', "'\\''");
        seeddesk_atomic_file::write(&helper, format!("#!/bin/sh\nexec '{quoted}' --exact network_locations::harness::owned_helper_process --nocapture\n")).unwrap();
        fs::set_permissions(&helper, fs::Permissions::from_mode(0o700)).unwrap();
        let helper_listener = UnixListener::bind(helper.with_extension("socket")).unwrap();
        let (send, reached) = mpsc::channel();
        let host = Arc::new(PeerHost {
            broker: broker.path.clone(),
            helper,
            reached: send,
            releases: Mutex::new(Vec::new()),
            workers: Mutex::new(Vec::new()),
            closing: AtomicBool::new(false),
        });
        let shared = start(home.path().to_owned(), host.clone()).unwrap();
        let listener = wire::listen().unwrap();
        let listener_closed = Arc::new(AtomicBool::new(false));
        let closing = Arc::clone(&listener_closed);
        let service = Arc::clone(&shared);
        let owned = Arc::clone(&host);
        let listener = thread::spawn(move || loop {
            let (mut stream, _) = listener.accept().unwrap();
            if closing.load(Ordering::Acquire) {
                break;
            }
            let service = Arc::clone(&service);
            owned.spawn(Box::new(move || serve_request(&service, &mut stream)));
        });
        Self {
            shared,
            host,
            broker,
            reached,
            listener: Some(listener),
            helper_listener,
            clock,
            home,
            listener_closed,
        }
    }

    fn request(&self, request: Request) -> PendingReply {
        let mut stream = UnixStream::connect_addr(&wire::socket_address().unwrap()).unwrap();
        wire::write_packet(&mut stream, &request).unwrap();
        PendingReply(stream)
    }

    fn call(&self, request: Request) -> Reply {
        self.request(request).finish()
    }

    fn checkpoint(&self, checkpoint: Checkpoint) -> Reached {
        let reached = self
            .reached
            .recv_timeout(STALL)
            .expect("service did not reach the controlled boundary");
        assert_eq!(reached.checkpoint, checkpoint);
        reached
    }

    fn advance(&self, duration: Duration) {
        let service = self.shared.lock().unwrap();
        self.clock.advance(duration);
        service.changed.notify_all();
    }

    fn wait_for(&self, predicate: impl Fn(&Connection) -> bool) -> Connection {
        let deadline = seeddesk_test_seal::hang_guard::deadline(STALL);
        let service = self.shared.lock().unwrap();
        let changed = Arc::clone(&service.changed);
        let (service, met) = seeddesk_wait::wait_condvar_until(
            &changed,
            service,
            &|| seeddesk_test_seal::hang_guard::remaining(deadline),
            |service| {
                service
                    .locations
                    .values()
                    .any(|running| predicate(&running.view))
            },
        );
        assert!(met, "location state never completed");
        drop(service);
        self.call(Request::List)
            .connections
            .into_iter()
            .find(&predicate)
            .expect("the completed state disappeared before its wire observation")
    }

    fn helper(&self) -> HelperPeer {
        let mut ready = libc::pollfd {
            fd: self.helper_listener.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        assert_eq!(
            unsafe { libc::poll(&raw mut ready, 1, STALL.as_millis() as i32) },
            1,
            "helper did not become ready"
        );
        let (stream, _) = self.helper_listener.accept().unwrap();
        stream.set_read_timeout(Some(STALL)).unwrap();
        let mut peer = HelperPeer {
            stream: BufReader::new(stream),
            pid: 0,
            supervisor: 0,
            identities: Vec::new(),
            write_admitted: false,
        };
        let ready = peer.receive();
        peer.pid = ready["pid"].as_u64().unwrap() as u32;
        peer.supervisor = ready["supervisor"].as_u64().unwrap() as u32;
        peer.write_admitted = ready["write_admitted"] == true;
        assert!(ready["ready"].as_bool().unwrap());
        let mut credentials: libc::ucred = unsafe { std::mem::zeroed() };
        let mut size = std::mem::size_of_val(&credentials) as libc::socklen_t;
        assert_eq!(
            unsafe {
                libc::getsockopt(
                    peer.stream.get_ref().as_raw_fd(),
                    libc::SOL_SOCKET,
                    libc::SO_PEERCRED,
                    (&raw mut credentials).cast(),
                    &raw mut size,
                )
            },
            0
        );
        assert_eq!(
            credentials.pid as u32, peer.pid,
            "ready receipt named a different process"
        );
        assert_eq!(credentials.uid, unsafe { libc::getuid() });
        for (pid, field) in [(peer.pid, "birth"), (peer.supervisor, "supervisor_birth")] {
            let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) } as i32;
            assert!(fd >= 0, "ready receipt named a dead helper");
            let fd = unsafe { OwnedFd::from_raw_fd(fd) };
            let (parent, birth) = process_identity(pid)
                .unwrap()
                .expect("ready helper disappeared");
            assert_eq!(
                ready[field].as_u64(),
                Some(birth),
                "ready receipt named a different process birth"
            );
            if pid == peer.pid {
                assert_eq!(parent, peer.supervisor);
            }
            peer.identities.push(ProcessIdentity { pid, birth, fd });
        }
        peer
    }

    #[track_caller]
    fn save_connect(&self, location: &Location) -> Reply {
        self.call(Request::Save {
            location: location.clone(),
            connect: true,
        })
    }

    #[track_caller]
    fn expect_unmount(&self, id: &str, identity: u64) -> BrokerCall {
        let unmount = self.broker.next();
        assert_eq!(
            unmount.operation,
            mounts::Operation::Unmount {
                name: id.to_owned(),
                identity,
            }
        );
        unmount
    }

    #[track_caller]
    fn answer(&self, id: &str, serial: u64, text: &str) -> Reply {
        self.call(Request::Answer {
            id: id.to_owned(),
            serial,
            answer: Some(text.to_owned()),
        })
    }

    #[track_caller]
    fn ask_question(&self, helper: &mut HelperPeer) -> (Reached, u64) {
        helper.send("ask");
        let waiter = self.checkpoint(Checkpoint::Question);
        let serial = self
            .wait_for(|r| r.question.is_some())
            .question
            .unwrap()
            .serial;
        (waiter, serial)
    }

    fn mount(&self) -> (Location, mounts::Mounted, HelperPeer, Reached) {
        let location = location();
        assert!(self.save_connect(&location).error.is_none());
        let call = self.broker.next();
        assert_eq!(
            call.operation,
            mounts::Operation::Mount {
                name: location.id.clone(),
                subtype: "sshfs".into(),
                read_only: false
            }
        );
        let mounted = mount(&location, 101);
        call.answer(vec![mounted.clone()], None);
        let helper = self.helper();
        let probe = self.checkpoint(Checkpoint::Probe);
        (location, mounted, helper, probe)
    }

    fn cleanup(&mut self) -> Vec<String> {
        let mut errors = Vec::new();
        if let Some(listener) = self.listener.take() {
            self.listener_closed.store(true, Ordering::Release);
            if let Err(error) =
                wire::socket_address().and_then(|address| UnixStream::connect_addr(&address))
            {
                errors.push(format!("location listener stop: {error}"));
            }
            join_worker(
                listener,
                seeddesk_test_seal::hang_guard::deadline(STALL),
                "location listener",
                &mut errors,
            );
        }
        {
            let mut service = self.shared.lock().unwrap_or_else(PoisonError::into_inner);
            for running in service.locations.values_mut() {
                running.cancel = true;
                if let Some(answer) = running.answer.take() {
                    let _ = answer.try_send(None);
                }
            }
            service.changed.notify_all();
        }
        self.host.release_all();
        self.broker.cancel_pending();
        errors.extend(self.host.join());
        errors
    }

    fn retire(&mut self) {
        let errors = self.cleanup();
        report_cleanup(errors);
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let errors = self.cleanup();
        report_cleanup(errors);
    }
}

fn location() -> Location {
    Location {
        id: "a".repeat(32),
        name: "Owned peer".into(),
        server: "owned.test".into(),
        folder: "/fixture".into(),
        read_only: false,
        on_session_start: false,
    }
}

fn mount(location: &Location, identity: u64) -> mounts::Mounted {
    mounts::Mounted {
        name: location.id.clone(),
        identity,
        path: mounts::root(unsafe { libc::getuid() }).join(format!("mount-{identity}")),
        read_only: location.read_only,
    }
}

/// The real dedicated subreaper starts this protocol peer. Its optional
/// detached writer has no environment and no process-group relation to retain.
#[test]
fn owned_helper_process() {
    let Some(socket) = std::env::var_os(HELPER_ENV) else {
        return;
    };
    let mut command = Command::new("/usr/bin/python3");
    command.args(["-u", "-c", r#"
import json, os, socket, struct, subprocess, sys
s = socket.socket(socket.AF_UNIX); s.connect(sys.argv[1]); f = s.makefile('rwb', buffering=0)
def send(value): f.write(json.dumps(value).encode() + b'\n')
def birth(pid): return int(open('/proc/%d/stat' % pid).read().rsplit(')', 1)[1].split()[19])
send({'ready': True, 'pid': os.getpid(), 'supervisor': os.getppid(), 'birth':birth(os.getpid()), 'supervisor_birth':birth(os.getppid())})
for line in f:
    command = line.decode().strip()
    if command == 'ask':
        q = socket.socket(socket.AF_UNIX); q.connect('/run/user/%d/seeddesk-network-locations' % os.getuid())
        body = json.dumps({'operation':'askpass', 'id':os.environ['SEEDDESK_SSH_LOCATION'],
            'token':os.environ['SEEDDESK_SSH_TOKEN'], 'text':'Owned password:', 'confirmation':False}).encode()
        q.sendall(struct.pack('<I', len(body)) + body)
        def exact(size):
            data = b''
            while len(data) < size:
                more = q.recv(size - len(data))
                if not more: raise RuntimeError('askpass reply closed')
                data += more
            return data
        reply = json.loads(exact(struct.unpack('<I', exact(4))[0]))
        send({'answered': True, 'answer': reply['answer']})
    elif command.startswith('writer '):
        destination = command[7:]
        subprocess.Popen([sys.executable, '-u', '-c', '''
import json, os, socket, sys
s=socket.socket(socket.AF_UNIX); s.connect(sys.argv[1]); f=s.makefile('rwb', buffering=0)
def birth(pid): return int(open('/proc/%d/stat' % pid).read().rsplit(')', 1)[1].split()[19])
f.write(json.dumps({'ready':True,'write_admitted':True,'pid':os.getpid(),'supervisor':os.getppid(),'birth':birth(os.getpid()),'supervisor_birth':birth(os.getppid())}).encode()+b'\\n')
for line in f:
    if line == b'release\\n':
        with open(sys.argv[2], 'wb') as output: output.write(b'late write')  # atomic-write: exempt the file's existence is the evidence: a cancelled writer must never create it, and the released one's is read after its reply
        f.write(b'{"written":true}\\n')
''', sys.argv[1], destination], env={}, start_new_session=True)
    elif command == 'barrier': send({'barrier': True})
    elif command == 'exit': sys.exit(7)
    else: raise RuntimeError('unknown helper command')
"#]).arg(socket);
    let parent = std::env::var("SEEDDESK_SSH_PARENT_PID")
        .unwrap()
        .parse()
        .unwrap();
    let descriptor = std::env::var("SEEDDESK_SSH_FUSE_FD")
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(descriptor, Slot::FUSE_DEVICE.number());
    let inherited = unsafe { OwnedFd::from_raw_fd(descriptor) };
    let code = crate::sshfs_helper::supervise(parent, move || {
        let started = command.spawn();
        drop(inherited);
        started
    })
    .unwrap();
    assert!(matches!(code, 1 | 7));
}

#[test]
fn connection_publishes_the_returned_mount_path_instead_of_guessing_from_its_label() {
    seeddesk_test_seal::seal_test!();
    let mut harness = Harness::new();
    let (location, mounted, mut helper, probe) = harness.mount();
    assert_ne!(
        mounted.path,
        mounts::root(unsafe { libc::getuid() }).join(&location.id)
    );
    probe.release.complete(true);
    let connected = harness.wait_for(|r| r.state == State::Connected);
    assert_eq!(connected.local_path, mounted.path);
    assert_eq!(connected.mount_identity, Some(mounted.identity));
    assert_eq!(connected.location, location);
    harness.retire();
    helper.retired();
}

#[test]
fn lost_mount_reply_reconciles_the_returned_path_with_its_identity() {
    seeddesk_test_seal::seal_test!();
    let mut harness = Harness::new();
    let location = location();
    harness.save_connect(&location);
    let mounted = mount(&location, 101);
    harness.broker.next().lost_reply(vec![mounted.clone()]);
    let failed =
        harness.wait_for(|r| r.state == State::Unavailable && r.mount_identity == Some(101));
    assert_eq!(failed.local_path, mounted.path);
    assert_eq!(failed.location, location);
    harness.call(Request::Disconnect {
        id: location.id.clone(),
    });
    harness
        .expect_unmount(&location.id, mounted.identity)
        .answer(Vec::new(), None);
    harness.wait_for(|r| r.state == State::Disconnected && r.mount_identity.is_none());
    harness.retire();
    assert!(harness.reached.try_recv().is_err());
}

#[test]
fn held_mount_cancel_reconciles_once_without_starting_a_helper() {
    seeddesk_test_seal::seal_test!();
    let mut harness = Harness::new();
    let location = location();
    assert!(harness.save_connect(&location).error.is_none());
    let pending = harness.broker.next();
    assert!(matches!(pending.operation, mounts::Operation::Mount { .. }));
    let cancelled = harness.call(Request::Disconnect {
        id: location.id.clone(),
    });
    assert_eq!(cancelled.connections[0].state, State::Disconnected);
    // Admission is not completion: the old Mount is still owned, and reconnect
    // must not dispatch another mutation while its eventual reply is held.
    assert!(harness
        .call(Request::Connect {
            id: location.id.clone()
        })
        .error
        .is_none());
    pending.answer(vec![mount(&location, 101)], None);
    harness
        .expect_unmount(&location.id, 101)
        .lost_reply(Vec::new());
    harness.wait_for(|r| r.state == State::Disconnected && r.mount_identity.is_none());
    harness.retire();
    assert_eq!(harness.broker.count_ops(), (1, 1));
    assert!(
        harness.reached.try_recv().is_err(),
        "a cancelled pre-helper attempt reached the helper loop"
    );
}

#[test]
fn wrong_mount_identity_never_reaches_a_helper() {
    seeddesk_test_seal::seal_test!();
    let mut harness = Harness::new();
    let location = location();
    harness.save_connect(&location);
    let pending = harness.broker.next();
    let mut wrong = mount(&location, 101);
    wrong.name = "b".repeat(32);
    pending.answer(vec![wrong], None);
    harness
        .wait_for(|r| r.state == State::Unavailable && r.detail.contains("mount was not recorded"));
    harness.retire();
    assert!(harness.reached.try_recv().is_err());
    assert_eq!(harness.broker.count_ops().0, 1);
}

#[test]
fn old_mount_completion_is_retired_without_changing_a_replacement_attempt() {
    seeddesk_test_seal::seal_test!();
    let mut harness = Harness::new();
    let location = location();
    harness.save_connect(&location);
    let old = harness.broker.next();
    // Deliberately inject a replacement identity while an old peer reply is
    // held. Normal admission forbids this overlap; the negative control makes
    // removing the asynchronous identity check observably wrong.
    let replacement = {
        let mut service = harness.shared.lock().unwrap();
        let running = service.locations.get_mut(&location.id).unwrap();
        let prior = running.attempt.unwrap();
        let replacement = Attempt {
            service: uuid::Uuid::new_v4(),
            sequence: prior.sequence,
        };
        running.attempt = Some(replacement);
        running.token = "replacement-secret".into();
        running.view.detail = "replacement remains untouched".into();
        replacement
    };
    old.answer(vec![mount(&location, 101)], None);
    harness
        .expect_unmount(&location.id, 101)
        .answer(Vec::new(), None);
    harness.retire();
    let service = harness.shared.lock().unwrap();
    let running = &service.locations[&location.id];
    assert_eq!(running.attempt, Some(replacement));
    assert_eq!(running.token, "replacement-secret");
    assert_eq!(running.view.detail, "replacement remains untouched");
    assert!(running.view.mount_identity.is_none());
    assert!(harness.reached.try_recv().is_err());
}

#[test]
fn restarted_service_retains_saved_preferences_and_does_not_adopt_an_old_mount() {
    seeddesk_test_seal::seal_test!();
    let mut harness = Harness::new();
    let mut location = location();
    location.on_session_start = true;
    harness.save_connect(&location);
    let pending = harness.broker.next();
    pending.answer(vec![mount(&location, 101)], None);
    let mut helper = harness.helper();
    let probe = harness.checkpoint(Checkpoint::Probe);
    probe.release.complete(true);
    harness.checkpoint(Checkpoint::Turn);
    let (waiter, serial) = harness.ask_question(&mut helper);
    let replacement = start(harness.home.path().to_owned(), harness.host.clone()).unwrap();
    let reply = snapshot(&replacement);
    assert_eq!(reply.connections[0].location, location);
    assert_eq!(reply.connections[0].state, State::Unavailable);
    assert_eq!(reply.connections[0].mount_identity, Some(101));
    assert!(reply.connections[0].question.is_none());
    assert_ne!(
        harness.shared.lock().unwrap().incarnation,
        replacement.lock().unwrap().incarnation
    );
    assert!(handle(
        &replacement,
        Request::Answer {
            id: location.id.clone(),
            serial,
            answer: Some("old-window".into())
        }
    )
    .error
    .is_some());
    assert!(harness
        .answer(&location.id, serial, "current-window")
        .error
        .is_none());
    waiter.release.complete(true);
    assert_eq!(helper.receive()["answer"], "current-window");
    harness.retire();
    helper.retired();
    assert_eq!(harness.broker.count_ops().0, 1);
}

#[test]
fn health_reply_after_unmount_cannot_resurrect_the_retired_connection() {
    seeddesk_test_seal::seal_test!();
    let mut harness = Harness::new();
    let (location, mounted, mut helper, probe) = harness.mount();
    harness.call(Request::Disconnect {
        id: location.id.clone(),
    });
    harness
        .expect_unmount(&location.id, mounted.identity)
        .answer(Vec::new(), None);
    harness.wait_for(|r| r.mount_identity.is_none());
    // The probe was admitted before Unmount and returns success afterwards.
    // Only the matching live attempt may adopt it.
    probe.release.complete(true);
    harness.wait_for(|r| r.state == State::Disconnected);
    harness.retire();
    helper.retired();
    assert!(harness.reached.try_recv().is_err());
    assert!(snapshot(&harness.shared).connections[0]
        .mount_identity
        .is_none());
}

#[test]
fn manual_questions_reject_wrong_tokens_stale_answers_and_expire_without_sleeping() {
    seeddesk_test_seal::seal_test!();
    let mut harness = Harness::new();
    let (location, _mounted, mut helper, probe) = harness.mount();
    probe.release.complete(true);
    let turn = harness.checkpoint(Checkpoint::Turn);
    assert_eq!(turn.attempt, probe.attempt);
    let (first_waiter, serial) = harness.ask_question(&mut helper);
    assert_eq!(first_waiter.attempt, probe.attempt);
    assert_eq!(first_waiter.question, Some(serial));
    let wrong = harness.call(Request::Askpass {
        id: location.id.clone(),
        token: "wrong-attempt".into(),
        text: "intruder".into(),
        confirmation: false,
    });
    assert!(wrong.answer.is_none());
    assert_eq!(
        harness.call(Request::List).connections[0]
            .question
            .as_ref()
            .unwrap()
            .serial,
        serial
    );
    assert!(harness
        .answer(&location.id, serial.wrapping_sub(1), "stale")
        .error
        .is_some());
    harness.advance(Duration::from_secs(119));
    assert!(harness
        .answer(&location.id, serial, "accepted")
        .error
        .is_none());
    // The answer was accepted in time, but its consumer is deliberately held
    // past expiry. The queued answer must retain its original acceptance.
    harness.advance(Duration::from_secs(1));
    first_waiter.release.complete(true);
    assert_eq!(helper.receive()["answer"], "accepted");
    let (second_waiter, newer) = harness.ask_question(&mut helper);
    assert_ne!(serial, newer);
    assert!(harness.answer(&location.id, serial, "late").error.is_some());
    harness.advance(Duration::from_secs(120));
    // The answer handler wins the lock while the waiter is still held. The
    // exact-expiry answer is rejected at admission, independently of that race.
    assert!(harness
        .answer(&location.id, newer, "expired")
        .error
        .is_some());
    second_waiter.release.complete(true);
    assert!(helper.receive()["answer"].is_null());
    let (third_waiter, third) = harness.ask_question(&mut helper);
    harness.advance(Duration::from_secs(121));
    assert!(harness.answer(&location.id, third, "late").error.is_some());
    third_waiter.release.complete(true);
    assert!(helper.receive()["answer"].is_null());
    helper.send("ask");
    let fourth_waiter = harness.checkpoint(Checkpoint::Question);
    fourth_waiter.release.complete(true);
    let parked = harness.checkpoint(Checkpoint::QuestionWaiting);
    assert_eq!(parked.question, fourth_waiter.question);
    // This acknowledgment is published while holding the model lock. Acquiring
    // that lock in advance therefore follows the actual condition wait.
    harness.advance(Duration::from_secs(120));
    assert!(helper.receive()["answer"].is_null());
    helper.send("barrier");
    assert_eq!(helper.receive()["barrier"], true);
    assert!(harness.call(Request::List).connections[0]
        .question
        .is_none());
    harness.retire();
    helper.retired();
}

#[test]
fn disconnect_joins_the_helper_tree_before_asserting_no_late_write_or_replay() {
    seeddesk_test_seal::seal_test!();
    let mut harness = Harness::new();
    let (location, mounted, mut helper, probe) = harness.mount();
    probe.release.complete(true);
    let turn = harness.checkpoint(Checkpoint::Turn);
    assert_eq!(
        harness.call(Request::List).connections[0].state,
        State::Connected
    );
    // Positive control: the same admitted writer does commit when explicitly
    // released. The second writer's absence below is meaningful only with its
    // accepted work and subsequent retirement established as well.
    let completed = harness.home.path().join("completed-write");
    helper.send(&format!("writer {}", completed.display()));
    let mut committed = harness.helper();
    assert!(committed.write_admitted);
    committed.send("release");
    assert_eq!(committed.receive()["written"], true);
    assert_eq!(fs::read(completed).unwrap(), b"late write");
    let late = harness.home.path().join("late-write");
    helper.send(&format!("writer {}", late.display()));
    let mut writer = harness.helper();
    assert!(writer.write_admitted);
    harness.call(Request::Disconnect {
        id: location.id.clone(),
    });
    harness
        .expect_unmount(&location.id, mounted.identity)
        .answer(vec![mounted.clone()], Some("This folder is busy."));
    harness.wait_for(|r| r.state == State::Unavailable && r.detail.contains("busy"));
    // Require a new completed successful health probe before inspecting the
    // retained guidance; rereading the earlier BUSY snapshot proves nothing.
    harness.advance(Duration::from_secs(5));
    turn.release.complete(true);
    let healthy = harness.checkpoint(Checkpoint::Probe);
    assert_eq!(healthy.attempt, probe.attempt);
    healthy.release.complete(true);
    let turn = harness.checkpoint(Checkpoint::Turn);
    let connected = harness.call(Request::List);
    assert_eq!(connected.connections[0].state, State::Connected);
    assert!(connected.connections[0].detail.contains("busy"));
    harness.call(Request::Disconnect { id: location.id });
    let unmount = harness.broker.next();
    unmount.lost_reply(Vec::new());
    harness.wait_for(|r| r.mount_identity.is_none());
    turn.release.complete(true);
    harness.wait_for(|r| r.state == State::Disconnected);
    harness.retire();
    helper.retired();
    committed.retired();
    writer.retired();
    assert!(
        !late.exists(),
        "a cancelled detached writer wrote after retirement"
    );
    assert_eq!(harness.broker.count_ops(), (1, 2));
}

#[test]
fn cancelling_a_stderr_wait_clears_the_connection_while_its_writer_stays_open() {
    seeddesk_test_seal::seal_test!();
    // Signal from inside first_ready's bound evaluation, after the reader
    // entered its descriptor wait. Cancellation on either side of poll must
    // wake it; EOF is deliberately withheld until cleanup has finished.
    struct EnteredWait(Mutex<Option<mpsc::Sender<()>>>);
    impl seeddesk_wait::Bound for EnteredWait {
        fn remaining(&self) -> Option<Duration> {
            if let Some(sender) = self.0.lock().unwrap().take() {
                let _ = sender.send(());
            }
            Some(Duration::MAX)
        }
    }
    let harness = Harness::new();
    let shared = Arc::clone(&harness.shared);
    let location = location();
    let attempt = Attempt {
        service: shared.lock().unwrap().incarnation,
        sequence: 1,
    };
    {
        let mut running = entry(location.clone(), unsafe { libc::getuid() });
        running.attempt = Some(attempt);
        running.token = "retained-attempt".to_owned();
        running.cancel = true;
        running.view.state = State::Disconnecting;
        shared
            .lock()
            .unwrap()
            .locations
            .insert(location.id.clone(), running);
    }
    let mut pipe = [-1; 2];
    assert_eq!(
        unsafe { libc::pipe2(pipe.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) },
        0
    );
    let stderr = unsafe { fs::File::from_raw_fd(pipe[0]) };
    let writer = unsafe { fs::File::from_raw_fd(pipe[1]) };
    let draining = Arc::new(seeddesk_wait::Flag::new().unwrap());
    let drain = Arc::clone(&draining);
    let (sender, entered) = mpsc::channel();
    let reader = thread::spawn(move || {
        drain_connection_errors(
            stderr,
            &drain,
            &Mutex::new(Vec::new()),
            &EnteredWait(Mutex::new(Some(sender))),
        );
    });
    let deadline = seeddesk_test_seal::hang_guard::deadline(STALL);
    let reached = entered
        .recv_timeout(deadline.saturating_duration_since(seeddesk_test_seal::hang_guard::now()))
        .is_ok();
    let service = Arc::clone(&shared);
    let cleanup = seeddesk_wait::spawn(thread::Builder::new(), move || {
        finish_cancelled_connection(&service, &location.id, attempt, false, &draining, reader);
    })
    .unwrap();
    let finished = cleanup
        .wait(&|| {
            let remaining =
                deadline.saturating_duration_since(seeddesk_test_seal::hang_guard::now());
            (!remaining.is_zero()).then_some(remaining)
        })
        .unwrap();
    // On a broken candidate, release EOF before joining so the fixture still
    // owns and reaps the reader; the recorded failure remains cancellation.
    drop(writer);
    cleanup.join().unwrap();
    assert!(reached, "the reader entered its wait");
    assert!(
        finished,
        "cancellation finished without waiting for a live writer to close"
    );
    let service = shared.lock().unwrap();
    let running = service.locations.values().next().unwrap();
    assert!(running.token.is_empty());
    assert_eq!(running.view.state, State::Disconnected);
    assert!(running.view.question.is_none() && running.answer.is_none());
}
