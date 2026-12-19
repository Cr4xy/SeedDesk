//! Prepared drag handles use the real bounded pipe writer and retirement.

use super::*;
use std::os::unix::net::UnixStream;
use std::sync::atomic::Ordering;

fn prepared(admission: &ContentAdmission) -> PreparedContent {
    PreparedContent::prepare_on(
        vec![("text/uri-list", vec![b'x'; 2 * PER_TURN + 1])],
        admission,
        crate::retirement::ready(),
    )
    .unwrap()
}

#[test]
fn prepared_drag_preserves_allocation_bytes_backpressure_and_last_writer_custody() {
    let admission = ContentAdmission::isolated();
    let bytes: Vec<_> = (0..2 * PER_TURN + 1).map(|at| (at % 251) as u8).collect();
    let expected = bytes.clone();
    let at = bytes.as_ptr();
    let content = PreparedContent::prepare_on(
        vec![("text/uri-list", bytes), ("text/plain", expected.clone())],
        &admission,
        crate::retirement::ready(),
    )
    .unwrap();
    let observed = content.observe_cleanup_for_test();
    let sources: Vec<_> = content.into_shared_payloads().collect();
    assert_eq!(sources[0].0, "text/uri-list");
    assert_eq!(sources[1].0, "text/plain");
    assert!(sources.iter().all(|(_, bytes)| bytes.as_ptr() == at));
    let mut clipboard = Clipboard::default();
    let (mut reader, writer) = UnixStream::pair().unwrap();
    reader.set_nonblocking(true).unwrap();
    clipboard.hand_over_shared(writer.into(), &sources[0].1);
    assert_eq!(clipboard.writing[0].bytes.as_ptr(), at);
    let now = Instant::now();
    clipboard.writing[0].started = now;
    clipboard.poll(now);
    let position = clipboard.writing[0].position;
    assert!(position > 0 && position <= PER_TURN && position < expected.len());
    clipboard.poll(now + DEADLINE / 2);
    assert_eq!(clipboard.writing[0].position, position, "peer has not read");
    assert_eq!(
        clipboard.writing[0].started, now,
        "no progress renews nothing"
    );
    drop(sources);
    assert!(observed.try_recv().is_err(), "writer retains the bundle");
    let held = crate::retirement::hold_for_test();
    let mut arrived = Vec::new();
    let mut chunk = [0; 64 * 1024];
    loop {
        loop {
            match reader.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => arrived.extend_from_slice(&chunk[..n]),
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(error) => panic!("{error}"),
            }
        }
        if clipboard.writing.is_empty() {
            break;
        }
        let position = clipboard.writing[0].position;
        clipboard.poll(now + DEADLINE / 2);
        assert!(clipboard.writing.is_empty() || clipboard.writing[0].position > position);
        if let Some(writing) = clipboard.writing.first() {
            assert_eq!(writing.bytes.as_ptr(), at);
        }
    }
    assert_eq!(arrived, expected);
    assert!(observed.try_recv().is_err());
    assert_eq!(admission.0.load(Ordering::Acquire), 1);
    drop(held);
    crate::retirement::finish_retirements_for_test();
    let wiped = observed.recv().unwrap();
    assert!(wiped.zeroed);
    assert_eq!(
        wiped.length,
        expected.len(),
        "equal forms share one allocation"
    );
    assert_ne!(wiped.thread, std::thread::current().id());
    assert_eq!(admission.0.load(Ordering::Acquire), 0);
}

#[test]
fn prepared_drag_stale_refused_closed_broken_and_expired_storage_retires_off_thread() {
    let admission = ContentAdmission::isolated();
    let held = crate::retirement::hold_for_test();
    let mut observations = Vec::new();
    for exit in 0..5 {
        let content = prepared(&admission);
        observations.push(content.observe_cleanup_for_test());
        if exit == 0 {
            drop(content); // A stale worker completion never became a source.
            continue;
        }
        let (_, source) = content.into_shared_payloads().next().unwrap();
        let mut clipboard = Clipboard::default();
        let (reader, writer) = UnixStream::pair().unwrap();
        let mut held_readers = Vec::new();
        if exit == 1 {
            for _ in 0..MAX_WRITING {
                let (read, write) = UnixStream::pair().unwrap();
                clipboard.hand_over(write.into(), vec![1]);
                held_readers.push(read);
            }
        }
        clipboard.hand_over_shared(writer.into(), &source);
        drop(source);
        match exit {
            1 => assert_eq!(clipboard.writing.len(), MAX_WRITING), // Admission refusal.
            2 => {} // Closing drops Clipboard and its admitted writer.
            3 => {
                drop(reader);
                clipboard.poll(Instant::now());
                assert!(clipboard.writing.is_empty());
            }
            4 => {
                let deadline = clipboard.writing[0].started + DEADLINE;
                clipboard.poll(deadline);
                assert!(clipboard.writing.is_empty());
            }
            _ => unreachable!(),
        }
        drop(clipboard);
    }
    assert!(observations.iter().all(|events| events.try_recv().is_err()));
    assert_eq!(admission.0.load(Ordering::Acquire), 5);
    drop(held);
    crate::retirement::finish_retirements_for_test();
    for events in observations {
        let wiped = events.recv().unwrap();
        assert!(wiped.zeroed && wiped.length == 2 * PER_TURN + 1);
        assert_ne!(wiped.thread, std::thread::current().id());
        assert!(events.try_recv().is_err());
    }
    assert_eq!(admission.0.load(Ordering::Acquire), 0);
}
