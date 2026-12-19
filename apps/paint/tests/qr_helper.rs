//! Actual finite Paint process: it must dispatch before any shell/GUI startup.
use seeddesk_app_storage::owned_child::{CommandSpec, OwnedChild};
use seeddesk_test_seal::hang_guard::StallGuard;
use seeddesk_wait as wait;
use std::{
    io::{Read, Write},
    os::unix::process::ExitStatusExt,
    process::{ExitStatus, Stdio},
    time::{Duration, Instant},
};

struct Fixture {
    child: OwnedChild,
    deadline: Instant,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = self.child.terminate_and_wait();
    }
}
impl Fixture {
    fn remaining(&self) -> impl wait::Bound + '_ {
        move || self.deadline.checked_duration_since(Instant::now())
    }

    fn exchange(&mut self, bytes: Vec<u8>) -> Vec<u8> {
        let mut input = self.child.take_stdin().unwrap();
        let mut output = self.child.take_stdout().unwrap();
        let writer = wait::spawn(
            std::thread::Builder::new().name("qr-test-input".into()),
            move || input.write_all(&bytes),
        )
        .unwrap();
        let reader = wait::spawn(
            std::thread::Builder::new().name("qr-test-output".into()),
            move || {
                let mut bytes = Vec::new();
                output.read_to_end(&mut bytes).map(|_| bytes)
            },
        )
        .unwrap();
        // Independent fixture hang guard only; no production decode deadline
        // and no timing assertion. A broken helper is stopped through its
        // exact retained owner before blocked pipe threads are joined.
        let finished =
            writer.wait(&self.remaining()).unwrap() && reader.wait(&self.remaining()).unwrap();
        if !finished {
            self.child.terminate_and_wait().unwrap();
        }
        let written = writer.join().unwrap();
        let read = reader.join().unwrap();
        assert!(finished, "QR fixture needed its emergency process stop");
        written.unwrap();
        read.unwrap()
    }

    fn reaped(&mut self) -> ExitStatus {
        // The sealed operation's guard also covers this exact reap receipt
        // and Fixture::drop, including panic cleanup, without polling.
        self.child.wait().unwrap()
    }
}

fn start() -> Fixture {
    let mut command = CommandSpec::new(env!("CARGO_BIN_EXE_paint")).unwrap();
    command
        .arg("--seeddesk-paint-qr-decode-v1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    Fixture {
        child: OwnedChild::spawn(command).unwrap(),
        deadline: Instant::now() + Duration::from_secs(90),
    }
}

#[test]
fn closed_request_exits_without_starting_a_window() {
    seeddesk_test_seal::seal_test!();
    let _guard = StallGuard::start("closed QR request", Duration::from_secs(90));
    let mut child = start();
    let output = child.exchange(Vec::new());
    assert!(!child.reaped().success());
    assert!(output.is_empty());
}

#[test]
fn incomplete_private_request_can_be_killed_and_reaped_with_pipes_closed() {
    seeddesk_test_seal::seal_test!();
    let _guard = StallGuard::start("incomplete QR request", Duration::from_secs(90));
    let mut child = start();
    let mut input = child.child.take_stdin().unwrap();
    input.write_all(b"SDQR\0\0\0\x01").unwrap();
    let status = child.child.terminate_and_wait().unwrap();
    assert_eq!(status.signal(), Some(9));
    drop(input);
    let mut output = child.child.take_stdout().unwrap();
    assert!(wait::ready(&output, wait::Interest::Readable, &child.remaining()).unwrap());
    let mut bytes = Vec::new();
    output.read_to_end(&mut bytes).unwrap();
    assert!(bytes.is_empty());
    assert_eq!(child.child.try_wait().unwrap(), Some(status));
}

#[test]
fn framed_known_qr_payload_crosses_real_process_without_normalization() {
    seeddesk_test_seal::seal_test!();
    let _guard = StallGuard::start("framed QR request", Duration::from_secs(90));
    let rows: Vec<_> = include_str!("../fixtures/qr/text.modules")
        .lines()
        .collect();
    let width = rows[0].len() * 4;
    let height = rows.len() * 4;
    let mut input = b"SDQR\0\0\0\x01".to_vec();
    input.extend((width as u32).to_le_bytes());
    input.extend((height as u32).to_le_bytes());
    for row in rows {
        for _ in 0..4 {
            for bit in row.bytes() {
                input.extend([if bit == b'1' { 0 } else { 255 }; 4]);
            }
        }
    }
    let mut child = start();
    let output = child.exchange(input);
    assert!(child.reaped().success());
    let payload = b"SeedDesk QR\n\0ok";
    let mut expected = b"SDQR\0\0\0\x01".to_vec();
    expected.push(0);
    expected.extend(1_u64.to_le_bytes());
    expected.push(1);
    expected.extend((payload.len() as u64).to_le_bytes());
    expected.extend(payload);
    assert_eq!(output, expected);
}
