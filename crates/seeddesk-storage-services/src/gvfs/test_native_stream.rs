//! Transcript channels and local socket state; no sleeps or scheduler assumptions.
use super::*;
use std::io::{Cursor, Read};
#[test]
fn cancellation_ends_the_exact_stream_in_either_registration_order_and_retires_custody() {
    let streams = Streams::default();
    let cancelled_handles = Mutex::new(std::collections::BTreeSet::new());
    let handle = Handle {
        service: "a".repeat(32),
        id: "b".repeat(32),
        epoch: 1,
    };
    let (socket, mut backend) = UnixStream::pair().unwrap();
    let mut retained = streams
        .register(&cancelled_handles, &handle, socket)
        .unwrap();
    let held = retained.stream.try_clone().unwrap();
    let other = Handle {
        epoch: 2,
        ..handle.clone()
    };
    streams.cancel(&other);
    retained.stream.set_nonblocking(true).unwrap();
    assert_eq!(
        retained.stream.read(&mut [0]).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    cancelled_handles.lock().unwrap().insert(handle.clone());
    streams.cancel(&handle);
    assert_eq!(retained.stream.read(&mut [0]).unwrap(), 0);
    assert_eq!(backend.read(&mut [0]).unwrap(), 0);
    drop(retained);
    assert!(streams.0.lock().unwrap().is_empty());
    drop(held);
    let (socket, mut backend) = UnixStream::pair().unwrap();
    assert!(
        matches!(streams.register(&cancelled_handles, &handle, socket), Err(f) if f.kind == FailureKind::Cancelled)
    );
    assert_eq!(backend.read(&mut [0]).unwrap(), 0);
    assert!(streams.0.lock().unwrap().is_empty());
}
struct Script {
    bytes: Cursor<Vec<u8>>,
    sent: Vec<Vec<u32>>,
}
impl Script {
    fn new(bytes: Vec<u8>) -> Self {
        Self {
            bytes: Cursor::new(bytes),
            sent: Vec::new(),
        }
    }
}
impl Channel for Script {
    fn send(&mut self, bytes: &[u8]) -> Result<(), Failure> {
        self.sent.push(
            bytes
                .as_chunks::<4>()
                .0
                .iter()
                .map(|b| u32::from_be_bytes(*b))
                .collect(),
        );
        Ok(())
    }
    fn receive(&mut self, bytes: &mut [u8]) -> Result<(), Failure> {
        self.bytes.read_exact(bytes).map_err(|_| invalid())
    }
}
fn frame(words: [u32; 4], data: &[u8]) -> Vec<u8> {
    words
        .into_iter()
        .flat_map(u32::to_be_bytes)
        .chain(data.iter().copied())
        .collect()
}
#[test]
fn exact_stream_copy_requires_eof_and_confirmed_close_for_binary_empty_and_read_ahead() {
    for empty in [false, true] {
        let data = if empty { vec![] } else { vec![0, 255, 1, 0] }; // theme-ratchet: content; native stream packet/data, not UI colour.
        let mut wire = if empty {
            frame([0, 1, 0, 0], &[]) // theme-ratchet: content; native stream packet/data, not UI colour.
        } else {
            [frame([0, 1, 4, 0], &data), frame([0, 2, 0, 0], &[])].concat() // theme-ratchet: content; native stream packet/data, not UI colour.
        };
        let serial = if empty { 2 } else { 3 };
        wire.extend(frame([4, serial, 0, 0], &[]));
        let mut script = Script::new(wire);
        let mut output = vec![];
        assert_eq!(
            copy(&mut script, &mut output, Some(data.len() as u64), || false).unwrap(),
            data.len() as u64
        );
        assert_eq!(output, data);
        assert_eq!(script.sent.last().unwrap(), &[2, serial, 0, 0, 0]);
        assert_eq!(
            script.bytes.position() as usize,
            script.bytes.get_ref().len()
        );
    }
    let data = vec![42; BUFFER * 3];
    let wire = [
        frame([0, 1, BUFFER as u32, 0], &data[..BUFFER]),
        frame([0, 2, BUFFER as u32, 0], &data[..BUFFER]),
        frame([0, 0, BUFFER as u32, 0], &data[..BUFFER]),
        frame([0, 3, 0, 0], &[]), // theme-ratchet: content; native stream packet/data, not UI colour.
        frame([4, 4, 0, 0], &[]), // theme-ratchet: content; native stream packet/data, not UI colour.
    ]
    .concat();
    let mut script = Script::new(wire);
    let mut output = vec![];
    assert_eq!(
        copy(&mut script, &mut output, None, || false).unwrap(),
        data.len() as u64
    );
    assert_eq!(output, data);
    assert_eq!(
        script.sent,
        vec![
            vec![0, 1, BUFFER as u32, 0, 0],
            vec![0, 2, BUFFER as u32, 0, 0],
            vec![0, 3, BUFFER as u32, 0, 0],
            vec![2, 4, 0, 0, 0]
        ]
    );
}
#[test]
fn malformed_streams_never_certify_size_sequence_generation_or_close() {
    for wire in [
        frame([0, 99, 0, 0], &[]), // theme-ratchet: content; native stream packet/data, not UI colour.
        frame([0, 1, MAX_PACKET + 1, 0], &[]),
        frame([0, 1, 0, 1], &[]), // theme-ratchet: content; native stream packet/data, not UI colour.
        frame([0, 0, 0, 0], &[]), // theme-ratchet: content; native stream packet/data, not UI colour.
        frame([0, 1, 1, 0], &[]), // theme-ratchet: content; native stream packet/data, not UI colour.
        frame([0, 1, 0, 0], &[]), // theme-ratchet: content; native stream packet/data, not UI colour.
        [frame([0, 1, 0, 0], &[]), frame([4, 99, 0, 0], &[])].concat(), // theme-ratchet: content; native stream packet/data, not UI colour.
        [frame([0, 1, 0, 0], &[]), frame([0, 2, 1, 0], &[9])].concat(), // theme-ratchet: content; native stream packet/data, not UI colour.
    ] {
        assert!(copy(&mut Script::new(wire), &mut vec![], None, || false).is_err());
    }
    let wire = [
        frame([0, 1, 1, 0], &[9]), // theme-ratchet: content; native stream packet/data, not UI colour.
        frame([0, 2, 0, 0], &[]), // theme-ratchet: content; native stream packet/data, not UI colour.
        frame([4, 3, 0, 0], &[]), // theme-ratchet: content; native stream packet/data, not UI colour.
    ]
    .concat();
    for expected in [0, 2] {
        assert!(copy(
            &mut Script::new(wire.clone()),
            &mut vec![],
            Some(expected),
            || false
        )
        .is_err());
    }
}
#[test]
fn stream_errors_keep_native_codes_without_backend_text_and_cancellation_is_not_completion() {
    let data = b"g-io-error-quark\0private backend text\0";
    for close in [false, true] {
        let mut wire = if close {
            frame([0, 1, 0, 0], &[]) // theme-ratchet: content; native stream packet/data, not UI colour.
        } else {
            vec![]
        };
        wire.extend(frame(
            [1, if close { 2 } else { 1 }, 14, data.len() as u32],
            data,
        ));
        let failure = copy(&mut Script::new(wire), &mut vec![], None, || false).unwrap_err();
        assert_eq!(
            failure.native.unwrap(),
            NativeFailure {
                domain: "g-io-error-quark".into(),
                code: 14
            }
        );
        assert!(!failure.message.contains("private backend"));
    }
    let mut script = Script::new(vec![]);
    let failure = copy(&mut script, &mut vec![], None, || true).unwrap_err();
    assert_eq!(failure.kind, FailureKind::Cancelled);
    assert!(script.sent.is_empty());
}
