//! Injected native outcomes through real supervisor processes and fd frames.
use super::*;
use crate::gvfs::{
    exit_receipt::{self, Reason},
    lifecycle as host, native, staging,
    test_native_binding::{isolated_child_command, spawn_isolated},
};
use seeddesk_core::spawner::Slot;
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom, Write},
    os::{
        fd::{AsFd, AsRawFd, OwnedFd},
        unix::{ffi::OsStrExt, net::UnixStream, process::ExitStatusExt},
    },
    process::Child,
    time::Duration,
};
const MODE: &str = "SEEDDESK_GVFS_LIFECYCLE_FIXTURE";

fn outcome() -> Failure {
    Failure {
        kind: FailureKind::Io,
        message: "Injected native startup failure.".into(),
        native: Some(NativeFailure {
            domain: "fixture-native-error".into(),
            code: 37,
        }),
    }
}

pub fn ready_event() -> Event {
    Event::Ready {
        owner: FuseOwner {
            pid: 123,
            start_ticks: 456,
            descriptor: Slot::FUSE_DEVICE.number(),
            device: 1,
            inode: 2,
            rdev: 3,
            argument: crate::sshfs_helper::fuse_mount_point()
                .render()
                .to_string_lossy()
                .into_owned(),
        },
    }
}

// The existing registered parent-only supervisor entry runs this isolated
// branch. Production has no fixture environment or alternate native backend.
pub fn isolated_child() -> bool {
    let Ok(mode) = std::env::var(MODE) else {
        return false;
    };
    if mode == "supervisor" {
        let parent = std::env::var("SEEDDESK_GVFS_PARENT")
            .unwrap()
            .parse()
            .unwrap();
        let (control, fuse) = host::take_descriptors().unwrap();
        let mut command = isolated_child_command(MODE, "native");
        let pull_root = std::env::var_os("SEEDDESK_GVFS_STAGE_PARENT_FIXTURE").map(|parent| {
            staging::SupervisorRoot::create_in(File::open(parent).unwrap(), |file| {
                staging::private_directory(file).map(|_| ())
            })
        });
        if let Some(root) = &pull_root {
            staging::SupervisorRoot::configure(&mut command, root);
        }
        let code = host::supervise(command, parent, control, fuse).unwrap();
        drop(pull_root);
        std::process::exit(code);
    }
    assert_eq!(mode, "native");
    let (mut control, fuse) = host::native_descriptors().unwrap();
    for fd in [control.as_raw_fd(), fuse.as_raw_fd()] {
        // SAFETY: this reads the flags of descriptors this isolated worker owns.
        assert_ne!(
            unsafe { libc::fcntl(fd, libc::F_GETFD) } & libc::FD_CLOEXEC,
            0
        );
    }
    let mut witness = Vec::new();
    File::from(fuse).read_to_end(&mut witness).unwrap();
    assert_eq!(witness, b"inherited native descriptor");
    host::phase(&mut control, host::Phase::Libraries).unwrap();
    if std::env::var_os("SEEDDESK_GVFS_STAGE_PARENT_FIXTURE").is_some() {
        let root = staging::test_inherited(&[control.as_raw_fd()]).unwrap();
        let stage = root.stage().unwrap();
        let path = stage.destination().unwrap();
        let path = std::path::Path::new(std::ffi::OsStr::from_bytes(path.to_bytes()));
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
            .unwrap()
            .write_all(b"private staged bytes")
            .unwrap();
        assert_eq!(native::stage_progress_for_test(20, 20), Some(20));
        wire::write_frame(&mut control, &ready_event(), None, &wire::FRAME_CLOCK).unwrap();
        // Actual abrupt worker exit bypasses both stage/root destructors.
        // Its supervisor must reap it, then remove only the private scratch.
        std::process::exit(7);
    }
    if std::env::var_os("SEEDDESK_GVFS_TERMINAL_FIXTURE").is_some() {
        let output = native::output_writer(control);
        if std::env::var_os("SEEDDESK_GVFS_READY_FIXTURE").is_some() {
            assert!(output.try_emit(ready_event()));
        }
        let component = host::Component::Projection;
        assert!(native::terminal_receipt(
            &output,
            component.failure(7 << 8),
            Some(component),
        ));
        // This models the real native child-watch callback: process exit
        // follows the terminal writer's delivery, not just queue admission.
        std::process::exit(7);
    }
    host::report(&mut control, outcome()).unwrap();
    true
}

struct OwnedChild(Child);
impl Drop for OwnedChild {
    fn drop(&mut self) {
        if matches!(self.0.try_wait(), Ok(Some(_))) {
            return;
        }
        // TERM asks the actual subreaper to retire and join its native worker.
        // SAFETY: this is the unreaped child this fixture owns.
        unsafe {
            libc::kill(self.0.id() as i32, libc::SIGTERM);
        }
        let _ = self.0.wait();
    }
}

fn check_process(terminal: bool, ready: bool, staged_death: bool) {
    let (mut service_control, inherited) = UnixStream::pair().unwrap();
    let mut file = tempfile::tempfile().unwrap();
    file.write_all(b"inherited native descriptor").unwrap();
    file.seek(SeekFrom::Start(0)).unwrap();
    let fuse: OwnedFd = file.into();
    let mut command = isolated_child_command(MODE, "supervisor");
    if terminal {
        command.env("SEEDDESK_GVFS_TERMINAL_FIXTURE", "1");
    }
    if ready {
        command.env("SEEDDESK_GVFS_READY_FIXTURE", "1");
    }
    let staging_parent = tempfile::tempdir().unwrap();
    if staged_death {
        command.env("SEEDDESK_GVFS_STAGE_PARENT_FIXTURE", staging_parent.path());
    }
    let service = shared();
    // Establish the active import before either child can stage any bytes.
    let import = if staged_death {
        let mount = mounted(&service);
        let directory = tempfile::tempdir().unwrap();
        let started = start_import_at(
            &service,
            &mount,
            "object",
            &directory,
            directory.path().join("import"),
        );
        Some((started, directory))
    } else {
        service.lock().unwrap().readiness = Readiness::Starting;
        None
    };
    host::inherit(&mut command, inherited.as_fd(), fuse.as_fd());
    let mut child = OwnedChild(spawn_isolated(&command).unwrap());
    drop(command);
    drop(inherited);
    drop(fuse);
    let guard = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(90));
    let bound = || seeddesk_test_seal::hang_guard::remaining(guard);
    let mut seen = Vec::new();
    loop {
        assert!(
            seeddesk_wait::ready(&service_control, seeddesk_wait::Interest::Readable, &bound)
                .unwrap()
        );
        let Ok((event, capability)) = wire::read_frame_bounded::<Event>(
            &mut service_control,
            bound().expect("fixture frame must arrive within its existing guard"),
            &wire::FRAME_CLOCK,
        ) else {
            break;
        };
        assert!(capability.is_none());
        if let Event::Starting { phase } = &event {
            seen.push(*phase);
        }
        assert!(
            !matches!(event, Event::Progress { .. }),
            "native staged bytes must stay private"
        );
        inject(&service, event);
    }
    service.lock().unwrap().control_ended();
    let status = seeddesk_wait::child_exit(&mut child.0, &bound)
        .unwrap()
        .unwrap();
    service.lock().unwrap().helper_ended(status);
    assert!(matches!(
        seen.as_slice(),
        [
            host::Phase::Supervisor,
            host::Phase::Native,
            host::Phase::Libraries
        ]
    ));
    assert_eq!(
        status.code(),
        Some(if terminal || staged_death { 7 } else { 0 })
    );
    if staged_death {
        let (import, _directory) = import.unwrap();
        let model = service.lock().unwrap();
        assert_eq!(model.imports[&import.handle].bytes, 0);
        assert_eq!(std::fs::metadata(&import.partial).unwrap().len(), 0);
        assert!(!import.destination.exists());
        assert!(matches!(
            model.imports[&import.handle].state,
            ImportState::Failed { .. }
        ));
        assert_eq!(std::fs::read_dir(staging_parent.path()).unwrap().count(), 0);
        return;
    }
    let original = if terminal {
        host::Component::Projection.failure(7 << 8)
    } else {
        outcome()
    };
    let expected = if ready {
        original
    } else {
        let receipt = host::Receipt {
            phase: host::Phase::Libraries,
            ..host::Receipt::default()
        };
        receipt.context(original)
    };
    let model = service.lock().unwrap();
    let snapshot = model.snapshot();
    assert_eq!(
        snapshot.readiness,
        Readiness::Failed {
            failure: expected.clone()
        }
    );
    assert_eq!(
        snapshot.discovery,
        Completeness::Failed { failure: expected }
    );
    assert!(snapshot.bridge.is_none());
    let receipt: serde_json::Value =
        serde_json::from_str(&exit_receipt::encode(&model, Reason::SupervisorExited).unwrap())
            .unwrap();
    assert_eq!(receipt["ever_ready"], ready);
    assert_eq!(receipt["readiness"], "failed");
    assert_eq!(receipt["supervisor_status"], status.into_raw());
    assert_eq!(receipt["failure"]["specific"], true);
    if terminal {
        assert_eq!(receipt["component"], "projection");
        assert_eq!(receipt["failure"]["native"]["domain"], "linux_wait_status");
        assert_eq!(receipt["failure"]["native"]["code"], 7 << 8);
    } else {
        assert!(receipt["component"].is_null());
        assert_eq!(receipt["failure"]["native"]["domain"], "other");
        assert_eq!(receipt["failure"]["native"]["code"], 37);
    }
}

#[test]
fn native_failure_survives_real_supervisor_fd_handoff_and_eof() {
    check_process(false, false, false);
}

#[test]
fn terminal_callback_delivers_its_frame_before_native_process_exit() {
    for ready in [false, true] {
        check_process(true, ready, false);
    }
}

#[test]
fn worker_loss_after_stage_download_keeps_import_bytes_zero() {
    check_process(false, true, true);
}

#[test]
fn startup_control_loss_reports_observed_stage_and_wait_status() {
    let service = shared();
    inject(
        &service,
        Event::Starting {
            phase: host::Phase::PrivateBus,
        },
    );
    service.lock().unwrap().control_ended();
    service
        .lock()
        .unwrap()
        .helper_ended(std::process::ExitStatus::from_raw(9));
    let snapshot = service.lock().unwrap().snapshot();
    let Readiness::Failed { failure } = snapshot.readiness else {
        panic!("owner death must fail readiness");
    };
    assert!(failure.message.contains("private device bus"));
    assert_eq!(
        failure.native,
        Some(NativeFailure {
            domain: "linux-wait-status".into(),
            code: 9
        })
    );
    assert_eq!(failure.kind, FailureKind::Disconnected);
}

fn full_output() -> (native::Output, native::OutputReceiver) {
    let (output, receiver) = native::output_channel(1);
    assert!(output.try_emit(Event::Starting {
        phase: host::Phase::Libraries,
    }));
    (output, receiver)
}

#[test]
fn terminal_delivery_retains_the_original_failure_when_a_full_queue_gets_room() {
    let (output, receiver) = full_output();
    let (writer, mut reader) = UnixStream::pair().unwrap();
    let writer = std::cell::RefCell::new(writer);
    let observations = std::cell::Cell::new(0);
    // Inject consumer progress exactly when admission and acknowledgement
    // wait. No thread scheduling or passage of real time drives this test.
    let budget = || {
        let observation = observations.get() + 1;
        observations.set(observation);
        match observation {
            1 => Some(Duration::from_secs(5)),
            2 => {
                drop(receiver.recv().unwrap());
                Some(Duration::from_secs(3))
            }
            3 => Some(Duration::from_secs(3)),
            4 => {
                receiver
                    .recv()
                    .unwrap()
                    .write(&mut writer.borrow_mut())
                    .unwrap();
                Some(Duration::from_secs(1))
            }
            _ => panic!("unexpected wait after terminal delivery"),
        }
    };
    assert!(output.terminal_within(outcome(), None, &budget));
    assert_eq!(observations.get(), 4);
    let (event, capability) = wire::read_frame::<Event>(&mut reader).unwrap();
    assert!(capability.is_none());
    let Event::Failed(failure) = event else {
        panic!("terminal frame must retain failure")
    };
    assert_eq!(failure, outcome());
}

#[test]
fn terminal_admission_stops_when_the_shared_budget_expires() {
    let (output, receiver) = full_output();
    let observations = std::cell::Cell::new(0);
    let budget = || {
        let observation = observations.get() + 1;
        observations.set(observation);
        if observation == 1 {
            return Some(Duration::from_secs(5));
        }
        if observation == 2 {
            drop(receiver.recv().unwrap());
        }
        None
    };
    assert!(!output.terminal_within(outcome(), None, &budget));
    drop(output);
    assert!(
        receiver.recv().is_err(),
        "expired admission must not enqueue a failure"
    );
}

#[test]
fn terminal_acknowledgement_uses_only_the_remaining_admission_budget() {
    let (output, receiver) = full_output();
    let observations = std::cell::Cell::new(0);
    let retained_packet = std::cell::RefCell::new(None);
    let budget = || {
        let observation = observations.get() + 1;
        observations.set(observation);
        match observation {
            1 => Some(Duration::from_secs(5)),
            2 => {
                drop(receiver.recv().unwrap());
                Some(Duration::from_secs(1))
            }
            3 => Some(Duration::from_secs(1)),
            4 => {
                *retained_packet.borrow_mut() = Some(receiver.recv().unwrap());
                None
            }
            _ => None,
        }
    };
    assert!(!output.terminal_within(outcome(), None, &budget));
    assert!(
        retained_packet.borrow().is_some(),
        "admission alone is not delivery"
    );
    assert_eq!(observations.get(), 4);
}

#[test]
fn terminal_delivery_reports_a_disconnected_or_failed_writer() {
    let (output, receiver) = native::output_channel(1);
    drop(receiver);
    assert!(!output.terminal_within(outcome(), None, &seeddesk_wait::Forever));

    let (output, receiver) = native::output_channel(1);
    let observations = std::cell::Cell::new(0);
    let budget = || {
        let observation = observations.get() + 1;
        observations.set(observation);
        if observation == 2 {
            drop(receiver.recv().unwrap());
        }
        Some(Duration::from_secs(5))
    };
    assert!(!output.terminal_within(outcome(), None, &budget));
    assert_eq!(observations.get(), 2);
}
