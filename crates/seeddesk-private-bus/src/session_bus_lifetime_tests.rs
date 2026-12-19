//! The production holder with real process, bus and explicitly held scan edges.

use super::*;
use seeddesk_core::clock::harness::HarnessClock;
use seeddesk_test_seal::process::{Birth, OwnedProcess, ProcessSpec};
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::atomic::{AtomicU64, Ordering};

const CONTROL: &str = "SEEDDESK_TEST_LIFETIME_CONTROL";
const MODE: &str = "SEEDDESK_TEST_LIFETIME_ROLE";
const CONFIG: &str = "SEEDDESK_TEST_LIFETIME_CONFIGURATION";
const STALL: Duration = Duration::from_secs(45);

fn watch_socket(stream: &UnixStream) {
    let end = seeddesk_test_seal::hang_guard::deadline(STALL);
    let remaining = end.saturating_duration_since(seeddesk_test_seal::hang_guard::now());
    stream.set_read_timeout(Some(remaining)).unwrap();
    stream.set_write_timeout(Some(remaining)).unwrap();
}

#[derive(Debug, Serialize, Deserialize)]
struct Reached {
    stage: String,
    sequence: u64,
    sender_pid: u32,
    sender_start: u64,
    subject: Option<(u32, u64)>,
    challenge: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
enum Action {
    Continue,
    Roundtrip(String),
    Exit,
}

#[derive(Serialize, Deserialize)]
struct Released {
    sequence: u64,
    action: Action,
}

fn read_record<T: serde::de::DeserializeOwned>(stream: &mut UnixStream) -> T {
    let mut row = Vec::new();
    BufReader::new(stream)
        .take(4097)
        .read_until(b'\n', &mut row)
        .unwrap();
    assert!(row.len() <= 4096 && row.last() == Some(&b'\n'));
    serde_json::from_slice(&row).unwrap()
}

fn write_record(stream: &mut UnixStream, value: &impl Serialize) -> io::Result<()> {
    let mut row = serde_json::to_vec(value).unwrap();
    assert!(row.len() < 4096);
    row.push(b'\n');
    stream.write_all(&row)
}

fn exchange(stage: &str, subject: Option<u32>, challenge: Option<String>) -> Action {
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let path = env::var_os(CONTROL).expect("the owned lifetime control endpoint");
    let mut stream = UnixStream::connect(path).unwrap();
    watch_socket(&stream);
    let sender = Birth::read(std::process::id()).unwrap();
    let reached = Reached {
        stage: stage.to_owned(),
        sequence: SEQUENCE.fetch_add(1, Ordering::Relaxed) + 1,
        sender_pid: sender.pid,
        sender_start: sender.start_ticks,
        subject: subject.map(|pid| {
            let birth = Birth::read(pid).unwrap();
            (birth.pid, birth.start_ticks)
        }),
        challenge,
    };
    write_record(&mut stream, &reached)
        .unwrap_or_else(|error| panic!("publish {stage} sequence {}: {error}", reached.sequence));
    let reply: Released = read_record(&mut stream);
    assert_eq!(reply.sequence, reached.sequence);
    reply.action
}

/// Fault-free ordinary tests never enter a checkpoint. This private endpoint
/// exists only in the ignored child whose parent owns its entire namespace.
pub fn checkpoint(stage: &str, subject: Option<u32>) {
    if env::var_os(CONTROL).is_some() {
        assert!(matches!(exchange(stage, subject, None), Action::Continue));
    }
}

struct Pending {
    reached: Reached,
    stream: UnixStream,
}

impl Pending {
    fn release(mut self, action: Action) {
        write_record(
            &mut self.stream,
            &Released {
                sequence: self.reached.sequence,
                action,
            },
        )
        .unwrap_or_else(|error| {
            panic!(
                "release {} sequence {}: {error}",
                self.reached.stage, self.reached.sequence
            )
        });
    }

    fn subject(&self) -> Birth {
        let (pid, start_ticks) = self.reached.subject.unwrap();
        Birth { pid, start_ticks }
    }

    fn sender(&self) -> Birth {
        Birth {
            pid: self.reached.sender_pid,
            start_ticks: self.reached.sender_start,
        }
    }
}

fn receive(listener: &UnixListener) -> Pending {
    let guard = seeddesk_test_seal::hang_guard::deadline(STALL);
    loop {
        match listener.accept() {
            Ok((mut stream, _)) => {
                watch_socket(&stream);
                return Pending {
                    reached: read_record(&mut stream),
                    stream,
                };
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                assert!(
                    seeddesk_wait::ready(listener, seeddesk_wait::Interest::Readable, &|| {
                        seeddesk_test_seal::hang_guard::remaining(guard)
                    })
                    .unwrap(),
                    "the real holder did not reach its checkpoint"
                );
            }
            Err(error) => panic!("the lifetime control endpoint failed: {error}"),
        }
    }
}

fn expect(listener: &UnixListener, stage: &str) -> Pending {
    let pending = receive(listener);
    assert_eq!(pending.reached.stage, stage);
    pending
}

struct FailureLog(PathBuf);

impl Drop for FailureLog {
    fn drop(&mut self) {
        if thread::panicking() {
            let mut bytes = Vec::new();
            if fs::File::open(&self.0)
                .and_then(|file| file.take(65536).read_to_end(&mut bytes))
                .is_ok()
            {
                // Only this fixed synthetic helper writes the file. Preserve
                // its cause before TempDir removes it during panic cleanup.
                let _ = writeln!(
                    io::stderr(),
                    "owned holder helper output: {}",
                    String::from_utf8_lossy(&bytes)
                );
            }
        }
    }
}

#[test]
fn a_detached_client_answers_after_shell_reap_then_retires_the_real_holder() {
    seeddesk_test_seal::seal_test!();
    let directory = tests::bus_test_directory();
    let configuration = tests::bus_configuration(directory.path());
    let _failure_log = FailureLog(directory.path().join("holder.log"));
    let control = directory.path().join("lifetime-control");
    let listener = UnixListener::bind(&control).unwrap();
    listener.set_nonblocking(true).unwrap();
    let clock = HarnessClock::install(directory.path());
    let (mut shell_release, shell_input) = UnixStream::pair().unwrap();
    watch_socket(&shell_release);
    #[allow(clippy::disallowed_methods)]
    // atomic-write: exempt captures a child's output, read after it exits
    let log = fs::File::create(directory.path().join("holder.log")).unwrap();
    let spec = ProcessSpec::new(env::current_exe().unwrap(), directory.path())
        .arg("--exact")
        .arg("session_bus_lifetime_tests::lifetime_helper")
        .arg("--ignored")
        .arg("--nocapture")
        .env(MODE, "holder")
        .env(CONTROL, &control)
        .env(CONFIG, &configuration)
        .env(
            TEST_BUS_ADDRESS_OVERRIDE_ENVIRONMENT,
            directory.path().join("bus"),
        )
        .env(seeddesk_core::clock::HARNESS_CLOCK_VARIABLE, clock.path())
        .env("HOME", directory.path())
        .env("PATH", "/usr/bin:/bin")
        .stdin(shell_input.into())
        .stdout(log.try_clone().unwrap().into())
        .stderr(log.into());
    let mut owner = OwnedProcess::spawn_held(spec).unwrap();
    owner.release().unwrap();
    let bus_started = expect(&listener, "bus-started");
    let daemon = owner.pin_descendant(bus_started.subject()).unwrap();
    let holder = owner.pin_descendant(bus_started.sender()).unwrap();
    // This connected guard is not an application/address holder. EOF must be
    // delivered by the real daemon's retirement, not by dropping a fake bus.
    let mut socket_guard = UnixStream::connect(directory.path().join("bus")).unwrap();
    watch_socket(&socket_guard);
    bus_started.release(Action::Continue);

    // The shell and its background child can publish in either order. Both
    // stay held until their exact births are pinned by the allocation owner.
    let first = receive(&listener);
    let second = receive(&listener);
    let (program, client_ready) = if first.reached.stage == "program-started" {
        (first, second)
    } else {
        (second, first)
    };
    assert_eq!(program.reached.stage, "program-started");
    assert_eq!(client_ready.reached.stage, "client-ready");
    let shell = owner.pin_descendant(program.subject()).unwrap();
    let client_birth = client_ready.sender();
    let client = owner.pin_descendant(client_birth).unwrap();
    program.release(Action::Continue);
    shell_release.write_all(b"exit\n").unwrap();
    let reaped = expect(&listener, "program-reaped");
    shell.wait_retired().unwrap();
    assert!(!client.exited().unwrap());
    assert!(!daemon.exited().unwrap());
    reaped.release(Action::Continue);

    // Long behaviour time with a real detached holder cannot consume an
    // absence/failure budget. Observe both scans on either side of the jump.
    let held = expect(&listener, "address-held");
    clock.advance(Duration::from_secs(3600));
    held.release(Action::Continue);
    let held = expect(&listener, "address-held");
    assert!(!holder.exited().unwrap());
    let challenge = uuid::Uuid::new_v4().to_string();
    client_ready.release(Action::Roundtrip(challenge.clone()));
    let before_call = expect(&listener, "roundtrip-held");
    assert_eq!(before_call.sender(), client_birth);
    assert_eq!(before_call.reached.challenge.as_ref(), Some(&challenge));
    before_call.release(Action::Continue);
    let answered = expect(&listener, "roundtrip-completed");
    assert_eq!(answered.sender(), client_birth);
    assert_eq!(answered.reached.challenge.as_ref(), Some(&challenge));
    assert!(!daemon.exited().unwrap());
    answered.release(Action::Exit);
    client.wait_retired().unwrap();
    held.release(Action::Continue);

    // The absence timer starts only at this acknowledged real scan. A scan
    // one millisecond before grace expires is still not retirement.
    let absent = expect(&listener, "address-absent");
    clock.advance(ADDRESS_ABSENCE_GRACE - Duration::from_millis(1));
    absent.release(Action::Continue);
    let absent = expect(&listener, "address-absent");
    assert!(!holder.exited().unwrap());
    clock.advance(Duration::from_millis(1));
    absent.release(Action::Continue);
    let completed = expect(&listener, "holder-completed");
    daemon.wait_retired().unwrap();
    let mut byte = [0];
    assert_eq!(socket_guard.read(&mut byte).unwrap(), 0);
    // Prove daemon/client retirement before namespace finish can perform any
    // backstop cleanup. The production holder has returned success itself.
    completed.release(Action::Continue);
    let finished = owner.finish().unwrap();
    assert_eq!(finished.exit_code, Some(0));
    assert!(!finished.cancelled && finished.complete);
    holder.wait_retired().unwrap();
}

pub fn cleanup_checkpoint(stage: &str, subject: Option<u32>) {
    if env::var(MODE).as_deref() == Ok("cleanup") {
        checkpoint(stage, subject);
    }
}

#[test]
fn a_directly_activated_application_outlives_its_caller_but_an_ordinary_helper_does_not() {
    seeddesk_test_seal::seal_test!();
    let clock_directory = tests::bus_test_directory();
    let clock = HarnessClock::install(clock_directory.path());
    for application_first in [true, false] {
        let directory = tests::bus_test_directory();
        let _failure_log = FailureLog(directory.path().join("holder.log"));
        let configuration = tests::bus_configuration(directory.path());
        let services = directory.path().join("services");
        let applications = directory.path().join("applications");
        fs::create_dir(&services).unwrap();
        fs::create_dir(&applications).unwrap();
        for (name, role) in [
            ("org.seeddesk.Viewer", "viewer"),
            ("org.seeddesk.Helper", "helper"),
        ] {
            seeddesk_atomic_file::write(services.join(format!("{name}.service")), format!(
                "[D-BUS Service]\nName={name}\nExec=/usr/bin/env {MODE}={role} {} --exact session_bus_lifetime_tests::lifetime_helper --ignored --nocapture\n", env::current_exe().unwrap().display())).unwrap();
        }
        seeddesk_atomic_file::write(
            applications.join("org.seeddesk.Viewer.desktop"),
            b"[Desktop Entry]\nType=Application\nName=Viewer\nDBusActivatable=true\n",
        )
        .unwrap();
        seeddesk_atomic_file::write(
            &configuration,
            fs::read_to_string(&configuration).unwrap().replace(
                "</busconfig>",
                &format!(
                    "<servicedir>{}</servicedir></busconfig>",
                    services.display()
                ),
            ),
        )
        .unwrap();
        let control = directory.path().join("control");
        let listener = UnixListener::bind(&control).unwrap();
        listener.set_nonblocking(true).unwrap();
        #[allow(clippy::disallowed_methods)]
        // atomic-write: exempt child output retained after completion
        let log = fs::File::create(directory.path().join("holder.log")).unwrap();
        let spec = ProcessSpec::new(env::current_exe().unwrap(), directory.path())
            .arg("--exact")
            .arg("session_bus_lifetime_tests::lifetime_helper")
            .arg("--ignored")
            .arg("--nocapture")
            .env(MODE, "direct-holder")
            .env(CONTROL, &control)
            .env(CONFIG, &configuration)
            .env(
                TEST_BUS_ADDRESS_OVERRIDE_ENVIRONMENT,
                directory.path().join("bus"),
            )
            .env(seeddesk_core::clock::HARNESS_CLOCK_VARIABLE, clock.path())
            .env("XDG_DATA_HOME", directory.path())
            .env("XDG_DATA_DIRS", directory.path())
            .env("PATH", "/usr/bin:/bin")
            .stdout(log.try_clone().unwrap().into())
            .stderr(log.into());
        let mut owner = OwnedProcess::spawn_held(spec).unwrap();
        owner.release().unwrap();
        let started = expect(&listener, "bus-started");
        let daemon = owner.pin_descendant(started.subject()).unwrap();
        started.release(Action::Continue);
        let mut program = None;
        let mut application = None;
        let mut caller = None;
        let mut helper = None;
        // RequestName and StartServiceByName replies can complete in either
        // order. Hold each participant at its own acknowledged boundary.
        for _ in 0..4 {
            let event = receive(&listener);
            match event.reached.stage.as_str() {
                "program-started" => program = Some(event),
                "viewer-registered" => application = Some(event),
                "direct-caller-ready" => caller = Some(event),
                "helper-registered" => helper = Some(event),
                stage => panic!("unexpected activation stage: {stage}"),
            }
        }
        let program = program.unwrap();
        let caller_process = owner.pin_descendant(program.subject()).unwrap();
        let application = application.unwrap();
        let viewer = owner.pin_descendant(application.sender()).unwrap();
        let helper = helper.unwrap();
        let helper_process = owner.pin_descendant(helper.sender()).unwrap();
        assert_eq!(
            process_identity(viewer.birth().pid).unwrap().process_group,
            daemon.birth().pid as i32
        );
        program.release(Action::Continue);
        let caller = caller.unwrap();
        let ready = if application_first {
            application.release(Action::Continue);
            let ready = expect(&listener, "client-ready");
            caller.release(Action::Exit);
            let reaped = expect(&listener, "program-reaped");
            caller_process.wait_retired().unwrap();
            reaped.release(Action::Continue);
            ready
        } else {
            caller.release(Action::Exit);
            let reaped = expect(&listener, "program-reaped");
            caller_process.wait_retired().unwrap();
            application.release(Action::Continue);
            let ready = expect(&listener, "client-ready");
            reaped.release(Action::Continue);
            ready
        };
        let held = expect(&listener, "address-held");
        clock.advance(Duration::from_secs(3600));
        held.release(Action::Continue);
        let held = expect(&listener, "address-held");
        ready.release(Action::Roundtrip("after-caller-reap".into()));
        expect(&listener, "roundtrip-held").release(Action::Continue);
        expect(&listener, "roundtrip-completed").release(Action::Exit);
        viewer.wait_retired().unwrap();
        held.release(Action::Continue);
        let absent = expect(&listener, "address-absent");
        assert!(!helper_process.exited().unwrap());
        clock.advance(ADDRESS_ABSENCE_GRACE);
        absent.release(Action::Continue);
        let completed = expect(&listener, "holder-completed");
        daemon.wait_retired().unwrap();
        helper_process.wait_retired().unwrap();
        drop(helper);
        completed.release(Action::Continue);
        assert_eq!(owner.finish().unwrap().exit_code, Some(0));
    }
}

#[test]
fn an_exited_real_daemon_retires_its_activated_helper_without_killing_a_client() {
    seeddesk_test_seal::seal_test!();
    // HarnessClock keeps its first installed path process-wide, so keep clock_directory alive
    // across both iterations.
    let clock_directory = tests::bus_test_directory();
    let clock = HarnessClock::install(clock_directory.path());
    clock.opt_in_watchdog(BUS_STOP);
    for activated_first in [true, false] {
        let directory = tests::bus_test_directory();
        let configuration = tests::bus_configuration(directory.path());
        let services = directory.path().join("services");
        fs::create_dir(&services).unwrap();
        seeddesk_atomic_file::write(services.join("org.seeddesk.Cleanup.service"), format!(
        "[D-BUS Service]\nName=org.seeddesk.Cleanup\nExec=/usr/bin/env {MODE}=activated {} --exact session_bus_lifetime_tests::lifetime_helper --ignored --nocapture\n", env::current_exe().unwrap().display())).unwrap();
        let config = fs::read_to_string(&configuration).unwrap().replace(
            "</busconfig>",
            &format!(
                "<servicedir>{}</servicedir></busconfig>",
                services.display()
            ),
        );
        seeddesk_atomic_file::write(&configuration, config).unwrap();
        let control = directory.path().join("control");
        let listener = UnixListener::bind(&control).unwrap();
        listener.set_nonblocking(true).unwrap();
        let spec = ProcessSpec::new(env::current_exe().unwrap(), directory.path())
            .arg("--exact")
            .arg("session_bus_lifetime_tests::lifetime_helper")
            .arg("--ignored")
            .arg("--nocapture")
            .env(MODE, "cleanup")
            .env(CONTROL, &control)
            .env(CONFIG, &configuration)
            .env(
                TEST_BUS_ADDRESS_OVERRIDE_ENVIRONMENT,
                directory.path().join("bus"),
            )
            .env(seeddesk_core::clock::HARNESS_CLOCK_VARIABLE, clock.path())
            .env("PATH", "/usr/bin:/bin");
        let mut owner = OwnedProcess::spawn_held(spec).unwrap();
        owner.release().unwrap();
        let started = expect(&listener, "bus-started");
        let daemon = owner.pin_descendant(started.subject()).unwrap();
        started.release(Action::Continue);
        // StartServiceByName can answer once RequestName succeeds, then activated process and
        // holder publish in arbitrary order. Hold both before publication and exercise each
        // ordering explicitly.
        let first_gate = receive(&listener);
        let second_gate = receive(&listener);
        let (activated_gate, outside_gate) = if first_gate.reached.stage == "activation-registered"
        {
            (first_gate, second_gate)
        } else {
            (second_gate, first_gate)
        };
        assert_eq!(activated_gate.reached.stage, "activation-registered");
        assert_eq!(outside_gate.reached.stage, "activation-returned");
        let (first_gate, second_gate, first_stage, second_stage) = if activated_first {
            (
                activated_gate,
                outside_gate,
                "activated-ready",
                "outside-client",
            )
        } else {
            (
                outside_gate,
                activated_gate,
                "outside-client",
                "activated-ready",
            )
        };
        first_gate.release(Action::Continue);
        let first = expect(&listener, first_stage);
        second_gate.release(Action::Continue);
        let second = expect(&listener, second_stage);
        let (activated, outside) = if first.reached.stage == "activated-ready" {
            (first, second)
        } else {
            (second, first)
        };
        assert_eq!(activated.reached.stage, "activated-ready");
        assert_eq!(outside.reached.stage, "outside-client");
        let helper = owner.pin_descendant(activated.sender()).unwrap();
        // Hold activated until production cleanup kills the exact pinned helper.
        let client = owner.pin_descendant(outside.subject()).unwrap();
        outside.release(Action::Continue);
        let exited = expect(&listener, "daemon-exited-unreaped");
        assert!(daemon.exited().unwrap());
        assert!(!helper.exited().unwrap());
        exited.release(Action::Continue);
        let waiting = expect(&listener, "group-stop-wait");
        assert!(!helper.exited().unwrap());
        clock.advance(BUS_STOP_TIMEOUT);
        waiting.release(Action::Continue);
        let completed = expect(&listener, "cleanup-completed");
        helper.wait_retired().unwrap();
        drop(activated);
        assert!(!client.exited().unwrap());
        assert!(!directory.path().join("bus").exists());
        completed.release(Action::Continue);
        assert_eq!(owner.finish().unwrap().exit_code, Some(0));
    }
}

#[test]
fn session_names_are_authenticated_before_the_program_starts_and_a_wrong_helper_aborts_it() {
    seeddesk_test_seal::seal_test!();
    let clock_directory = tests::bus_test_directory();
    let clock = HarnessClock::install(clock_directory.path());
    for refuse in [false, true] {
        let directory = tests::bus_test_directory();
        let configuration = tests::bus_configuration(directory.path());
        let services = directory.path().join("services");
        fs::create_dir(&services).unwrap();
        for (name, executable) in [
            ("org.gnome.SessionManager", "session-manager"),
            ("org.freedesktop.ScreenSaver", "portal"),
        ] {
            std::os::unix::fs::symlink(
                if refuse && executable == "portal" {
                    PathBuf::from("/bin/sh")
                } else {
                    env::current_exe().unwrap()
                },
                directory.path().join(executable),
            )
            .unwrap();
            seeddesk_atomic_file::write(services.join(format!("{name}.service")), format!(
                "[D-BUS Service]\nName={name}\nExec=/usr/bin/env {MODE}=integration-service SEEDDESK_TEST_LIFETIME_NAME={name} {} --exact session_bus_lifetime_tests::lifetime_helper --ignored --nocapture\n", env::current_exe().unwrap().display())).unwrap();
        }
        seeddesk_atomic_file::write(
            &configuration,
            fs::read_to_string(&configuration).unwrap().replace(
                "</busconfig>",
                &format!(
                    "<servicedir>{}</servicedir></busconfig>",
                    services.display()
                ),
            ),
        )
        .unwrap();
        let listener_path = directory.path().join("control");
        let listener = UnixListener::bind(&listener_path).unwrap();
        listener.set_nonblocking(true).unwrap();
        let _failure_log = FailureLog(directory.path().join("holder.log"));
        #[allow(clippy::disallowed_methods)]
        // atomic-write: exempt child output retained after completion
        let log = fs::File::create(directory.path().join("holder.log")).unwrap();
        let spec = ProcessSpec::new(env::current_exe().unwrap(), directory.path())
            .arg("--exact")
            .arg("session_bus_lifetime_tests::lifetime_helper")
            .arg("--ignored")
            .arg("--nocapture")
            .env(MODE, "integration-holder")
            .env(CONTROL, &listener_path)
            .env(CONFIG, &configuration)
            .env(
                "SEEDDESK_TEST_LIFETIME_REFUSE",
                if refuse { "yes" } else { "no" },
            )
            .env(
                TEST_BUS_ADDRESS_OVERRIDE_ENVIRONMENT,
                directory.path().join("bus"),
            )
            .env(seeddesk_core::clock::HARNESS_CLOCK_VARIABLE, clock.path())
            .env("PATH", "/usr/bin:/bin")
            .stdout(log.try_clone().unwrap().into())
            .stderr(log.into());
        let mut owner = OwnedProcess::spawn_held(spec).unwrap();
        owner.release().unwrap();
        let started = expect(&listener, "bus-started");
        let daemon = owner.pin_descendant(started.subject()).unwrap();
        started.release(Action::Continue);
        let mut helpers = Vec::new();
        for _ in 0..2 {
            let before_own = expect(&listener, "integration-before-own");
            helpers.push(owner.pin_descendant(before_own.sender()).unwrap());
            before_own.release(Action::Continue);
        }
        if refuse {
            // No program-started checkpoint may precede this refusal.
            expect(&listener, "integration-refused").release(Action::Continue);
        } else {
            let first = receive(&listener);
            let second = receive(&listener);
            let (started, checked) = if first.reached.stage == "program-started" {
                (first, second)
            } else {
                (second, first)
            };
            assert_eq!(started.reached.stage, "program-started");
            assert_eq!(checked.reached.stage, "integration-client-checked");
            let client = owner.pin_descendant(started.subject()).unwrap();
            started.release(Action::Continue);
            checked.release(Action::Continue);
            expect(&listener, "program-reaped").release(Action::Continue);
            client.wait_retired().unwrap();
            let absent = expect(&listener, "address-absent");
            clock.advance(ADDRESS_ABSENCE_GRACE);
            absent.release(Action::Continue);
        }
        let completed = expect(&listener, "holder-completed");
        daemon.wait_retired().unwrap();
        for helper in helpers {
            helper.wait_retired().unwrap();
        }
        completed.release(Action::Continue);
        assert_eq!(owner.finish().unwrap().exit_code, Some(0));
    }
}

#[test]
#[ignore = "invoked only within the owned lifetime-test namespace"]
fn lifetime_helper() {
    match env::var(MODE).as_deref() {
        Ok("integration-holder") => {
            let program = vec![
                OsString::from("/usr/bin/env"),
                OsString::from(format!("{MODE}=integration-client")),
                env::current_exe().unwrap().into_os_string(),
                OsString::from("--exact"),
                OsString::from("session_bus_lifetime_tests::lifetime_helper"),
                OsString::from("--ignored"),
                OsString::from("--nocapture"),
            ];
            let configuration = PathBuf::from(env::var_os(CONFIG).unwrap());
            let result = hold_session_bus(
                Some(&configuration),
                None,
                false,
                true,
                &program,
                LaunchActivation::default(),
            );
            if env::var("SEEDDESK_TEST_LIFETIME_REFUSE").unwrap() == "yes" {
                assert!(format!("{:#}", result.unwrap_err()).contains("not the declared helper"));
                checkpoint("integration-refused", None);
            } else {
                assert!(result.unwrap().success());
            }
            checkpoint("holder-completed", None);
        }
        Ok("integration-service") => {
            let name = env::var("SEEDDESK_TEST_LIFETIME_NAME").unwrap();
            let address = env::var("DBUS_STARTER_ADDRESS").unwrap();
            let mut bus =
                Connection::open(&unix_socket_from_bus_address(&address).unwrap(), unsafe {
                    libc::getuid()
                })
                .unwrap();
            checkpoint("integration-before-own", None);
            bus_call(
                &mut bus,
                "RequestName",
                vec![Value::Str(name), Value::Uint32(0)],
            )
            .unwrap();
            while bus.receive().is_ok() {
                if bus.is_closed() {
                    break;
                }
                bus.wait(None);
            }
        }
        Ok("integration-client") => {
            let address = env::var(SESSION_BUS_ADDRESS_ENVIRONMENT).unwrap();
            let mut bus =
                Connection::open(&unix_socket_from_bus_address(&address).unwrap(), unsafe {
                    libc::getuid()
                })
                .unwrap();
            for name in ["org.gnome.SessionManager", "org.freedesktop.ScreenSaver"] {
                assert!(dbus_name_has_owner(&mut bus, name).unwrap());
            }
            checkpoint("integration-client-checked", None);
        }
        Ok("direct-holder") => {
            let program = vec![
                OsString::from("/usr/bin/env"),
                OsString::from(format!("{MODE}=direct-caller")),
                env::current_exe().unwrap().into_os_string(),
                OsString::from("--exact"),
                OsString::from("session_bus_lifetime_tests::lifetime_helper"),
                OsString::from("--ignored"),
                OsString::from("--nocapture"),
            ];
            let configuration = PathBuf::from(env::var_os(CONFIG).unwrap());
            assert!(hold_session_bus(
                Some(&configuration),
                None,
                false,
                false,
                &program,
                LaunchActivation::default()
            )
            .unwrap()
            .success());
            checkpoint("holder-completed", None);
        }
        Ok("direct-caller") => {
            let address = env::var(SESSION_BUS_ADDRESS_ENVIRONMENT).unwrap();
            let mut bus =
                Connection::open(&unix_socket_from_bus_address(&address).unwrap(), unsafe {
                    libc::getuid()
                })
                .unwrap();
            for name in ["org.seeddesk.Viewer", "org.seeddesk.Helper"] {
                bus_call(
                    &mut bus,
                    "StartServiceByName",
                    vec![Value::Str(name.into()), Value::Uint32(0)],
                )
                .unwrap();
            }
            assert!(matches!(
                exchange("direct-caller-ready", None, None),
                Action::Exit
            ));
        }
        Ok("viewer" | "helper") => {
            let viewer = env::var(MODE).unwrap() == "viewer";
            let address = env::var(SESSION_BUS_ADDRESS_ENVIRONMENT).unwrap();
            let mut bus =
                Connection::open(&unix_socket_from_bus_address(&address).unwrap(), unsafe {
                    libc::getuid()
                })
                .unwrap();
            bus_call(
                &mut bus,
                "RequestName",
                vec![
                    Value::Str(
                        if viewer {
                            "org.seeddesk.Viewer"
                        } else {
                            "org.seeddesk.Helper"
                        }
                        .into(),
                    ),
                    Value::Uint32(0),
                ],
            )
            .unwrap();
            checkpoint(
                if viewer {
                    "viewer-registered"
                } else {
                    "helper-registered"
                },
                None,
            );
            assert!(viewer, "the ordinary activated helper escaped cleanup");
            client_roundtrip(&mut bus);
        }
        Ok("activated") => {
            // SAFETY: this disposable helper alone ignores graceful retirement.
            unsafe {
                libc::signal(libc::SIGTERM, libc::SIG_IGN);
            }
            let address = env::var(SESSION_BUS_ADDRESS_ENVIRONMENT).unwrap();
            let mut connection =
                Connection::open(&unix_socket_from_bus_address(&address).unwrap(), unsafe {
                    libc::getuid()
                })
                .unwrap();
            bus_call(
                &mut connection,
                "RequestName",
                vec![Value::Str("org.seeddesk.Cleanup".into()), Value::Uint32(0)],
            )
            .unwrap();
            checkpoint("activation-registered", None);
            checkpoint("activated-ready", None);
            panic!("the activated helper escaped cleanup");
        }
        Ok("cleanup") => {
            let config = PathBuf::from(env::var_os(CONFIG).unwrap());
            let mut bus = SessionBus::start(Some(&config), None).unwrap();
            let mut connection = Connection::open(&bus.socket, unsafe { libc::getuid() }).unwrap();
            bus_call(
                &mut connection,
                "StartServiceByName",
                vec![Value::Str("org.seeddesk.Cleanup".into()), Value::Uint32(0)],
            )
            .unwrap();
            checkpoint("activation-returned", None);
            let mut client = Command::new("/bin/sleep")
                .arg("infinity")
                .env(SESSION_BUS_ADDRESS_ENVIRONMENT, &bus.address)
                .spawn()
                .unwrap();
            checkpoint("outside-client", Some(client.id()));
            bus.child.kill().unwrap();
            assert!(
                seeddesk_wait::ready(&bus.end, seeddesk_wait::Interest::Readable, &|| Some(STALL))
                    .unwrap()
            );
            assert!(bus.end.ended().unwrap());
            checkpoint("daemon-exited-unreaped", Some(bus.child.id()));
            bus.stop();
            assert!(client.try_wait().unwrap().is_none());
            bus.stop();
            checkpoint("cleanup-completed", None);
            drop(bus);
            assert!(client.try_wait().unwrap().is_none());
            client.kill().unwrap();
            client.wait().unwrap();
        }
        Ok("holder") => {
            let program = vec![
                OsString::from("/bin/sh"),
                OsString::from("-c"),
                OsString::from(format!(
                    "{MODE}=client \"$1\" --exact session_bus_lifetime_tests::lifetime_helper --ignored --nocapture </dev/null &\nIFS= read -r release\n"
                )),
                OsString::from("lifetime-shell"),
                env::current_exe().unwrap().into_os_string(),
            ];
            let configuration = PathBuf::from(env::var_os(CONFIG).unwrap());
            let status = hold_session_bus(
                Some(&configuration),
                None,
                false,
                false,
                &program,
                LaunchActivation::default(),
            )
            .unwrap();
            assert!(status.success());
            checkpoint("holder-completed", None);
        }
        Ok("client") => {
            // A real detached session, with a persistent authenticated bus
            // connection and inherited address outside the daemon's group.
            // SAFETY: the disposable child changes only its own session.
            assert!(unsafe { libc::setsid() } > 0);
            let address = env::var_os(SESSION_BUS_ADDRESS_ENVIRONMENT).unwrap();
            let socket = unix_socket_from_bus_address(address.to_str().unwrap()).unwrap();
            // SAFETY: getuid only reads this process's identity.
            let mut bus = Connection::open(&socket, unsafe { libc::getuid() }).unwrap();
            client_roundtrip(&mut bus);
        }
        _ => panic!("lifetime helper has no explicit owned role"),
    }
}

fn client_roundtrip(bus: &mut Connection) {
    let Action::Roundtrip(challenge) = exchange("client-ready", None, None) else {
        panic!("a live client received no new roundtrip request")
    };
    assert!(matches!(
        exchange("roundtrip-held", None, Some(challenge.clone())),
        Action::Continue
    ));
    let reply = bus_call(bus, "ListNames", vec![]).unwrap();
    assert!(matches!(reply.body.as_slice(), [Value::Array { items, .. }]
                if items.iter().any(|value| value.as_str() == Some(BUS_SERVICE))));
    assert!(matches!(
        exchange("roundtrip-completed", None, Some(challenge)),
        Action::Exit
    ));
}
