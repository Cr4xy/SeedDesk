//! Actual Unix send-buffer backpressure and withheld replies, with delivery
//! decided only by the controlled watchdog. The observer returns every socket
//! result unchanged and reports when the kernel really timed out the I/O.

use super::*;
use crate::events::mpsc::{self, Receiver, Sender};
use crate::tests_prelude::test_budget;
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::thread::JoinHandle;

const TRANSPORT_HANG_GUARD: Duration = Duration::from_secs(60);
const SMALL_SEND_BUFFER: libc::c_int = 4096;
const PAYLOAD_BYTES: usize = 256 * 1024;

fn is_timeout_io(kind: std::io::ErrorKind) -> bool {
    matches!(
        kind,
        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
    )
}

#[track_caller]
fn recv_guarded<T>(receiver: &Receiver<T>, message: &str) -> T {
    receiver
        .recv_timeout(test_budget(TRANSPORT_HANG_GUARD))
        .expect(message)
}

#[track_caller]
fn assert_pending<T>(outcome: &Receiver<T>) {
    assert!(matches!(outcome.try_recv(), Err(mpsc::TryRecvError::Empty)));
}

fn install_clock(
    opt_in_watchdog: bool,
) -> (
    tempfile::TempDir,
    &'static seeddesk_core::clock::harness::HarnessClock,
) {
    let directory = tempfile::tempdir().unwrap();
    let clock = seeddesk_core::clock::harness::HarnessClock::install(directory.path());
    if opt_in_watchdog {
        clock.opt_in_watchdog(WINDOW_CONTROL_REPLY);
    }
    (directory, clock)
}

struct ObservedSocket {
    socket: UnixStream,
    waiting: Sender<(usize, Instant)>,
    transferred: usize,
}

impl ObservedSocket {
    fn observe(&mut self, result: &std::io::Result<usize>) {
        match result {
            Ok(bytes) => self.transferred += bytes,
            Err(error) if is_timeout_io(error.kind()) => {
                let _ = self
                    .waiting
                    .send((self.transferred, seeddesk_core::clock::behaviour()));
            }
            Err(_) => {}
        }
    }
}

impl Write for ObservedSocket {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let result = self.socket.write(bytes);
        self.observe(&result);
        result
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.socket.flush()
    }
}

impl Read for ObservedSocket {
    fn read(&mut self, bytes: &mut [u8]) -> std::io::Result<usize> {
        let result = self.socket.read(bytes);
        self.observe(&result);
        result
    }
}

struct BlockedReader {
    peer: UnixStream,
    waiting: Receiver<(usize, Instant)>,
    outcome: Receiver<std::io::Result<Vec<u8>>>,
    worker: Option<JoinHandle<()>>,
}

impl BlockedReader {
    fn start(prefix: &[u8]) -> Self {
        let (reader, mut peer) = UnixStream::pair().expect("a private reply");
        peer.write_all(prefix).unwrap();
        reader
            .set_read_timeout(Some(WINDOW_CONTROL_IO_SLICE))
            .unwrap();
        let (waiting, waits) = mpsc::channel();
        let (completed, outcome) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            let mut reader = ObservedSocket {
                socket: reader,
                waiting,
                transferred: 0,
            };
            let deadline = WINDOW_CONTROL_REPLY.deadline(WINDOW_CONTROL_REPLY_BUDGET);
            let _ = completed.send(read_window_response(&mut reader, deadline));
        });
        Self {
            peer,
            waiting: waits,
            outcome,
            worker: Some(worker),
        }
    }

    #[track_caller]
    fn timeout(&self, message: &str) -> (usize, Instant) {
        recv_guarded(&self.waiting, message)
    }

    #[track_caller]
    fn retried_at(&self, tick: Instant) -> usize {
        retried_at(&self.waiting, tick)
    }

    #[track_caller]
    fn result(&mut self) -> std::io::Result<Vec<u8>> {
        let result = recv_guarded(&self.outcome, "the window-control reader never completed");
        self.worker.take().unwrap().join().unwrap();
        result
    }
}

impl Drop for BlockedReader {
    fn drop(&mut self) {
        let _ = self.peer.shutdown(Shutdown::Both);
        if let Some(worker) = self.worker.take() {
            worker.join().expect("reap the window-control reader");
        }
    }
}

#[track_caller]
fn retried_at(waiting: &Receiver<(usize, Instant)>, tick: Instant) -> usize {
    let guard = seeddesk_test_seal::hang_guard::deadline(test_budget(TRANSPORT_HANG_GUARD));
    let mut observed = 0;
    loop {
        let left = guard.saturating_duration_since(seeddesk_test_seal::hang_guard::now());
        assert!(
            !left.is_zero(),
            "the window-control socket never retried at the advanced clock"
        );
        let (transferred, at) = waiting
            .recv_timeout(left)
            .expect("the kernel never timed out the blocked window-control socket");
        if at >= tick {
            observed += 1;
            // A second timeout proves the watchdog check after the first
            // returned to another real operation at this clock tick.
            if observed == 2 {
                return transferred;
            }
        }
    }
}

struct BlockedWriter {
    reader: UnixStream,
    waiting: Receiver<(usize, Instant)>,
    outcome: Receiver<std::io::Result<()>>,
    worker: Option<JoinHandle<()>>,
    payload: Vec<u8>,
}

impl BlockedWriter {
    fn start() -> Self {
        let (writer, reader) = UnixStream::pair().expect("a private exchange");
        // The request is deliberately larger than the socket's send buffer,
        // so the first partial write must meet real kernel backpressure.
        assert_eq!(
            // SAFETY: the descriptor is live and the option points at one
            // correctly sized integer for this synchronous setsockopt call.
            unsafe {
                libc::setsockopt(
                    writer.as_raw_fd(),
                    libc::SOL_SOCKET,
                    libc::SO_SNDBUF,
                    std::ptr::from_ref(&SMALL_SEND_BUFFER).cast(),
                    std::mem::size_of_val(&SMALL_SEND_BUFFER) as libc::socklen_t,
                )
            },
            0,
            "set the private socket's send buffer"
        );
        writer
            .set_write_timeout(Some(WINDOW_CONTROL_IO_SLICE))
            .unwrap();
        let payload = (0..PAYLOAD_BYTES)
            .map(|index| (index % 251) as u8)
            .collect::<Vec<_>>();
        let bytes = payload.clone();
        let (waiting, waits) = mpsc::channel();
        let (completed, outcome) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            let mut writer = ObservedSocket {
                socket: writer,
                waiting,
                transferred: 0,
            };
            let deadline = WINDOW_CONTROL_REPLY.deadline(WINDOW_CONTROL_REPLY_BUDGET);
            let result = write_window_request(&mut writer, &bytes, deadline);
            let _ = writer.socket.shutdown(Shutdown::Write);
            let _ = completed.send(result);
        });
        Self {
            reader,
            waiting: waits,
            outcome,
            worker: Some(worker),
            payload,
        }
    }

    #[track_caller]
    fn timeout(&self) -> (usize, Instant) {
        recv_guarded(
            &self.waiting,
            "the kernel never timed out the blocked send buffer",
        )
    }

    #[track_caller]
    fn retried_at(&self, tick: Instant) -> usize {
        retried_at(&self.waiting, tick)
    }

    #[track_caller]
    fn result(&mut self) -> std::io::Result<()> {
        let result = recv_guarded(&self.outcome, "the window-control writer never completed");
        self.worker.take().unwrap().join().unwrap();
        result
    }
}

impl Drop for BlockedWriter {
    fn drop(&mut self) {
        let _ = self.reader.shutdown(Shutdown::Both);
        if let Some(worker) = self.worker.take() {
            worker.join().expect("reap the window-control writer");
        }
    }
}

#[test]
fn a_kernel_send_timeout_retries_only_unwritten_bytes_until_the_peer_reads() {
    seeddesk_test_seal::seal_test!();
    let (_directory, clock) = install_clock(false);
    let mut exchange = BlockedWriter::start();
    let (partial, _) = exchange.timeout();
    assert!(partial > 0 && partial < exchange.payload.len());
    // Several real kernel timeouts and even elapsed product time are not a
    // watchdog verdict. A switched-off watchdog keeps this request waiting.
    clock.advance(WINDOW_CONTROL_REPLY_BUDGET * 2);
    assert_eq!(
        exchange.retried_at(seeddesk_core::clock::behaviour()),
        partial
    );
    assert_pending(&exchange.outcome);
    exchange
        .reader
        .set_read_timeout(Some(test_budget(TRANSPORT_HANG_GUARD)))
        .unwrap();
    let mut received = Vec::new();
    exchange.reader.read_to_end(&mut received).unwrap();
    exchange.result().unwrap();
    assert_eq!(
        received.len(),
        exchange.payload.len(),
        "partial request bytes were lost or repeated"
    );
    assert!(
        received == exchange.payload,
        "partial request bytes changed order or content"
    );
}

#[test]
fn a_blocked_write_ends_only_when_its_opted_in_watchdog_expires() {
    seeddesk_test_seal::seal_test!();
    let (_directory, clock) = install_clock(true);
    let mut exchange = BlockedWriter::start();
    assert!(exchange.timeout().0 > 0);
    clock.advance(WINDOW_CONTROL_REPLY_BUDGET - Duration::from_millis(1));
    exchange.retried_at(seeddesk_core::clock::behaviour());
    assert_pending(&exchange.outcome);
    clock.advance(Duration::from_millis(1));
    let error = exchange
        .result()
        .expect_err("the controlled write watchdog did not expire");
    assert!(is_timeout_io(error.kind()));
}

#[test]
fn a_kernel_receive_timeout_waits_for_the_complete_reply_and_keeps_its_prefix() {
    seeddesk_test_seal::seal_test!();
    let (_directory, clock) = install_clock(false);
    let prefix = b"a reply that takes ";
    let mut exchange = BlockedReader::start(prefix);
    let (read, _) =
        exchange.timeout("the kernel never timed out waiting for the rest of the reply");
    assert_eq!(read, prefix.len());
    clock.advance(WINDOW_CONTROL_REPLY_BUDGET * 2);
    assert_eq!(
        exchange.retried_at(seeddesk_core::clock::behaviour()),
        prefix.len()
    );
    assert_pending(&exchange.outcome);
    exchange.peer.write_all(b"several reads").unwrap();
    exchange.peer.shutdown(Shutdown::Write).unwrap();
    assert_eq!(
        exchange.result().unwrap(),
        b"a reply that takes several reads"
    );
}

#[test]
fn a_blocked_read_ends_only_when_its_opted_in_watchdog_expires() {
    seeddesk_test_seal::seal_test!();
    let (_directory, clock) = install_clock(true);
    let mut exchange = BlockedReader::start(&[]);
    exchange.timeout("the kernel never timed out the withheld reply");
    clock.advance(WINDOW_CONTROL_REPLY_BUDGET - Duration::from_millis(1));
    exchange.retried_at(seeddesk_core::clock::behaviour());
    assert_pending(&exchange.outcome);
    clock.advance(Duration::from_millis(1));
    let error = exchange
        .result()
        .expect_err("the controlled reply watchdog did not expire");
    assert!(is_timeout_io(error.kind()));
}
