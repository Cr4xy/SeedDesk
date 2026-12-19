//! Pipe custody and bounded observation controls. The native recording cases
//! separately qualify that real FFmpeg and its H.264 encoder supply these packet notices.

use super::*;
use seeddesk_test_seal::media::{wait_for, Wake};

struct HeldChild(Option<Child>);

impl Drop for HeldChild {
    fn drop(&mut self) {
        if let Some(child) = self.0.as_mut() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn new_pending(directory: &Path) -> (File, Pending) {
    let video = create_exclusive_draft(&directory.join("video.mp4")).unwrap();
    let receipt = CaptureScratch(
        seeddesk::recording_store::Scratch::new_in(directory, "encoded.json").unwrap(),
    );
    let pending = Pending::prepare(&video, receipt).unwrap();
    (video, pending)
}

fn assert_retired(birth: ProcessReference) {
    match fs::read_to_string(format!("/proc/{}/stat", birth.pid)) {
        Err(error)
            if error.kind() == io::ErrorKind::NotFound
                || error.raw_os_error() == Some(libc::ESRCH) => {}
        Err(error) => panic!("the original child birth could not be observed: {error}"),
        Ok(stat) => {
            let (_, fields) = stat
                .rsplit_once(')')
                .expect("a complete process stat boundary");
            let current = fields
                .split_whitespace()
                .nth(19)
                .expect("a complete process birth field")
                .parse::<u64>()
                .expect("numeric process birth ticks");
            // The same zombie still has this birth: it is not disappearance
            // and must not be accepted as proof that Child.wait reaped it.
            assert_ne!(
                current, birth.start_ticks,
                "the original child birth remains present"
            );
        }
    }
}

fn video_slot() -> Slot {
    SlotRange::RECORDING_FILES.slot(0).unwrap()
}

fn writer<'a>(
    pending: &'a Pending,
    video: Option<&'a File>,
    directory: &Path,
    payload: &str,
) -> ChildCommand<'a> {
    let mut command = ChildCommand::new(Program::path("/usr/bin/python3"));
    command
        .envs(env::vars_os())
        .args([
            "-c",
            "import os, sys\nfd = int(sys.argv[1])\nassert sys.stdin.buffer.read(1) == b'R'\nexec(sys.argv[3])\nopen(sys.argv[2], 'xb').close()\nsys.stdin.buffer.read(1)\n",
        ])
        .arg(ChildValue::number(Slot::ENCODER_STATISTICS))
        .arg(directory.join("drained"))
        .arg(payload);
    pending.inherit_writer(&mut command);
    if let Some(video) = video {
        command.inherit(video.as_fd(), video_slot());
    }
    command
}

fn spawn(command: &ChildCommand<'_>) -> Child {
    let mut command = command.prepare().unwrap();
    command
        .command()
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command.spawn().unwrap()
}

fn release(encoder: &mut Encoder) {
    encoder.stdin.as_mut().unwrap().write_all(b"R").unwrap();
}

fn finish(encoder: &mut Encoder, directory: &Path) -> Result<()> {
    wait_for(
        "the exact packet writer completing its finite output",
        &[Wake::files(directory)],
        || directory.join("drained").is_file().then_some(()),
    );
    drop(encoder.stdin.take());
    let exit = seeddesk_wait::Process::pin(encoder.id())
        .unwrap()
        .expect("the packet writer is not reaped yet");
    let status = wait_for("the exact packet writer exit", &[Wake::read(&exit)], || {
        encoder.try_wait().unwrap()
    });
    assert!(status.success());
    encoder.finish_observation()
}

#[test]
fn held_writer_publishes_once_then_drains_beyond_pipe_capacity() {
    seeddesk_test_seal::seal_test!();
    let directory = tempfile::tempdir().unwrap();
    let (video, pending) = new_pending(directory.path());
    let receipt = pending.receipt.path.clone();
    let child = spawn(&writer(
        &pending,
        Some(&video),
        directory.path(),
        "os.write(fd, b'0 0 700\\n')\nfor _ in range(1024): os.write(fd, b'1 33 800\\n' * 64)",
    ));
    let mut encoder = pending.attach(child, video_slot()).unwrap();
    let birth = live_reference(encoder.id()).unwrap();
    assert_eq!(fs::metadata(&receipt).unwrap().len(), 0);
    release(&mut encoder);
    wait_for(
        "the retained first complete packet receipt",
        &[Wake::files(directory.path())],
        || {
            fs::read(&receipt)
                .ok()
                .filter(|bytes| bytes.last() == Some(&b'\n'))
        },
    );
    let first = fs::read(&receipt).unwrap();
    let value: serde_json::Value = serde_json::from_slice(&first).unwrap();
    assert_eq!(value["recorder"]["pid"], std::process::id());
    assert_eq!(value["encoder"]["pid"], birth.pid);
    assert_eq!(value["encoder"]["start_ticks"], birth.start_ticks);
    assert_eq!(value["video"]["device"], video.metadata().unwrap().dev());
    assert_eq!(value["video"]["inode"], video.metadata().unwrap().ino());
    assert_eq!(
        value["receipt"]["device"],
        fs::metadata(&receipt).unwrap().dev()
    );
    assert_eq!(
        value["receipt"]["inode"],
        fs::metadata(&receipt).unwrap().ino()
    );
    assert_eq!(value["result"]["state"], "encoded");
    assert_eq!(value["result"]["packet"]["bytes"], 700);
    assert!(first.len() < MAX_RECEIPT);
    // Completion is downstream of much more than one pipe's capacity. An
    // observer that stops reading after publication leaves this writer stuck.
    finish(&mut encoder, directory.path()).unwrap();
    assert_eq!(fs::read(&receipt).unwrap(), first);
    drop(encoder);
    assert!(
        receipt.exists(),
        "working files survive observer failure or shutdown"
    );
    assert_retired(birth);
}

#[test]
fn malformed_partial_and_zero_only_packets_never_become_positive() {
    seeddesk_test_seal::seal_test!();
    for bytes in [
        "bad packet\\n".to_owned(),
        "0 0 700".to_owned(),
        "0 0 0\\n".to_owned(),
        "x".repeat(97),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let (video, pending) = new_pending(directory.path());
        let receipt = pending.receipt.path.clone();
        let payload = format!("os.write(fd, b'{bytes}')");
        let child = spawn(&writer(&pending, Some(&video), directory.path(), &payload));
        let mut encoder = pending.attach(child, video_slot()).unwrap();
        let birth = live_reference(encoder.id()).unwrap();
        release(&mut encoder);
        assert!(finish(&mut encoder, directory.path()).is_err());
        let bytes = fs::read(&receipt).unwrap();
        if !bytes.is_empty() {
            let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(value["result"]["state"], "unavailable");
        }
        drop(encoder);
        assert!(
            receipt.exists(),
            "working files survive observer failure or shutdown"
        );
        assert_retired(birth);
    }
}

#[test]
fn cancellation_and_failed_admission_retire_the_exact_custody() {
    seeddesk_test_seal::seal_test!();
    let directory = tempfile::tempdir().unwrap();
    let (video, pending) = new_pending(directory.path());
    let receipt = pending.receipt.path.clone();
    let child = spawn(&writer(
        &pending,
        Some(&video),
        directory.path(),
        "os.write(fd, b'0 0 700\\n')",
    ));
    let mut encoder = pending.attach(child, video_slot()).unwrap();
    let birth = live_reference(encoder.id()).unwrap();
    // Its writer stays alive and held. Cancellation must wake/join without a
    // packet or EOF, and must not remove the receipt before Child retirement.
    assert!(encoder.observation.finish(true).is_err());
    assert!(encoder.try_wait().unwrap().is_none());
    assert_eq!(fs::metadata(&receipt).unwrap().len(), 0);
    drop(encoder);
    assert!(
        receipt.exists(),
        "working files survive observer failure or shutdown"
    );
    assert_retired(birth);

    let other = tempfile::tempdir().unwrap();
    let (_video, pending) = new_pending(other.path());
    let receipt = pending.receipt.path.clone();
    // A writer handed no video is the negative control for a different or
    // absent inherited video inode. The parent keeps its original File.
    let mut child = HeldChild(Some(spawn(&writer(&pending, None, other.path(), "pass"))));
    let birth = live_reference(child.0.as_ref().unwrap().id()).unwrap();
    assert!(pending
        .attach(child.0.take().unwrap(), video_slot())
        .is_err());
    assert!(receipt.exists());
    assert_retired(birth);

    let failed = tempfile::tempdir().unwrap();
    let (_video, pending) = new_pending(failed.path());
    let receipt = pending.receipt.path.clone();
    let mut reader = pending.reader.try_clone().unwrap();
    let mut command = ChildCommand::new(Program::path("/seeddesk-absent-encoder-observer-control"));
    pending.configure(&mut command);
    assert!(command.prepare().unwrap().spawn().is_err());
    drop(command);
    drop(pending);
    assert!(receipt.exists());
    assert_eq!(reader.read(&mut [0]).unwrap(), 0);
}
