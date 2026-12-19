use super::*;
use crate::vm_controller::guest::test_support::keyboard_guest;
use crate::workspace::vm_lab_sandbox_fixture::LabFixture;

fn start(fixture: &LabFixture, images: &VmLabImages, script: &str) -> LabEmulator {
    let program = ["/usr/bin/sh", "-c", script].map(str::to_owned);
    spawn_lab_emulator(&program, &fixture.places(true), images, &[]).unwrap()
}

fn wait_for_end(child: &Child) {
    assert!(seeddesk_wait::Process::of_child(child)
        .unwrap()
        .wait(&seeddesk_wait::Forever)
        .unwrap());
}

fn registered(pid: libc::pid_t) -> bool {
    crate::supervised_sandbox_children()
        .lock()
        .unwrap()
        .contains(&pid)
}

fn ended(fixture: &LabFixture, emulator: LabEmulator) -> (Guest, ExitStatus) {
    let mut guest = keyboard_guest(
        &fixture.work,
        fixture.qmp_folder.join(QMP_SOCKET_NAME),
        VmAuthority {
            epoch: 1,
            incarnation: 1,
        },
    );
    guest.process.kill().unwrap();
    guest.process.wait().unwrap();
    guest.process = emulator.process;
    guest.emulator_stderr = Some(emulator.stderr);
    wait_for_end(&guest.process);
    let status = crate::try_wait_observed_child(&mut guest.process)
        .unwrap()
        .expect("the ended sandbox is reaped");
    (guest, status)
}

#[test]
fn a_killed_emulator_sandbox_is_reaped_by_its_owner_and_no_longer_registered() {
    use crate::tests_prelude::{test_deadline, TEST_LOADED_PROCESS_DEADLINE};
    use seeddesk_core::socket_end::EndOnDrop;
    use seeddesk_wait::{Interest::Readable, Process};
    use std::os::{
        fd::AsFd,
        unix::{net::UnixListener, process::ExitStatusExt},
    };

    let fixture = LabFixture::new();
    let images = fixture.images();
    // Wait for child to connect before killing; killing before Bubblewrap arms --die-with-parent
    // strands it with stderr open.
    let socket = fixture.qmp_folder.join("ready.sock");
    let listener = EndOnDrop::new(UnixListener::bind(&socket).unwrap());
    let program = [
        "/usr/bin/python3",
        "-I",
        "-c",
        "import socket, sys\ns = socket.socket(socket.AF_UNIX)\ns.connect(sys.argv[1])\ns.recv(1)",
        socket.to_str().unwrap(),
    ]
    .map(str::to_owned);
    let mut emulator = spawn_lab_emulator(&program, &fixture.places(true), &images, &[]).unwrap();
    drop(images);
    let pid = libc::pid_t::try_from(emulator.process.id()).unwrap();
    let monitor = Process::of_child(&emulator.process).unwrap();
    let deadline = test_deadline(TEST_LOADED_PROCESS_DEADLINE);
    let guard = || seeddesk_test_seal::hang_guard::remaining(deadline);
    let peer = seeddesk_wait::first_ready(
        &[(listener.as_fd(), Readable), (monitor.as_fd(), Readable)],
        &guard,
    )
    .and_then(|ready| match ready {
        Some(0) => listener
            .accept()
            .map(|(stream, _)| Some(EndOnDrop::new(stream))),
        _ => Ok(None),
    });
    let was_registered = registered(pid);
    emulator.process.kill().unwrap();
    wait_for_end(&emulator.process);
    let status = crate::try_wait_observed_child(&mut emulator.process)
        .unwrap()
        .expect("the owner reaps the killed sandbox");
    assert!(was_registered);
    assert!(!registered(pid));
    let mut peer = peer
        .unwrap()
        .unwrap_or_else(|| panic!("emulator did not start ({status})"));
    assert_eq!(status.signal(), Some(libc::SIGKILL));
    assert!(
        seeddesk_wait::ready(&*peer, Readable, &guard).unwrap(),
        "the emulator survived its sandbox"
    );
    assert_eq!(peer.read(&mut [0]).unwrap(), 0);
    emulator.stderr.join().unwrap();
}

#[test]
fn an_emulator_that_ends_early_is_reported_with_its_last_line() {
    let fixture = LabFixture::new();
    let images = fixture.images();
    let emulator = start(
        &fixture,
        &images,
        "printf 'first\\n' >&2; printf 'a missing file\\n' >&2; exit 1",
    );
    drop(images);
    let (mut guest, status) = ended(&fixture, emulator);
    let error = emulator_ended(&mut guest, status);
    assert!(
        error
            .to_string()
            .ends_with("exit status: 1: a missing file"),
        "{error:#}"
    );
    let written = error
        .chain()
        .find_map(|cause| cause.downcast_ref::<EmulatorStderr>())
        .expect("the error carries what the emulator wrote");
    assert_eq!(written.0, "first\na missing file\n");
    assert_eq!(
        fs::read_to_string(fixture.work.join(EMULATOR_STDERR_LOG)).unwrap(),
        "first\na missing file\n"
    );
}

#[test]
fn a_chatty_emulator_is_kept_drained_and_its_file_bounded() {
    let fixture = LabFixture::new();
    let images = fixture.images();
    let emulator = start(
        &fixture,
        &images,
        "head -c 1572864 /dev/zero | tr '\\0' x >&2; printf '\\nlast line\\n' >&2; exit 3",
    );
    drop(images);
    let (mut guest, status) = ended(&fixture, emulator);
    let error = emulator_ended(&mut guest, status);
    assert!(
        error.to_string().ends_with("exit status: 3: last line"),
        "{error:#}"
    );
    let kept = fs::read(fixture.work.join(EMULATOR_STDERR_LOG)).unwrap();
    assert!(
        kept.len() as u64 <= crate::MAX_QUARANTINE_STDERR_BYTES,
        "{}",
        kept.len()
    );
    assert!(kept.ends_with(b"x\nlast line\n"));
}

#[test]
fn an_image_changed_before_the_emulator_started_is_reported_plainly() {
    let fixture = LabFixture::new();
    let images = fixture
        .images()
        .with_identity_of(1, File::open(&fixture.third).unwrap());
    let emulator = start(&fixture, &images, "echo started > started"); // atomic-write: exempt read only after the sandbox has ended
    drop(images);
    let (mut guest, status) = ended(&fixture, emulator);
    assert!(seeddesk_tool_sandbox::changed(status), "{status}");
    assert_eq!(
        emulator_ended(&mut guest, status).to_string(),
        VM_IMAGE_CHANGED
    );
    assert!(!fixture.work.join("started").exists());
}
