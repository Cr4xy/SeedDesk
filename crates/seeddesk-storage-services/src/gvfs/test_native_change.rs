//! The write channel against a scripted backend on a socket pair: every reply
//! is fixed by the test, so outcomes depend only on the exchanged bytes.
use super::*;
use std::io::Write as _;

struct Bytes<'a>(&'a [u8]);
impl Input for Bytes<'_> {
    fn read(&mut self, buffer: &mut [u8], _: &impl Bound) -> Result<usize, Failure> {
        let n = buffer.len().min(self.0.len());
        buffer[..n].copy_from_slice(&self.0[..n]);
        self.0 = &self.0[n..];
        Ok(n)
    }
}

#[derive(Clone, Copy)]
enum Answer {
    Complete,
    ShortFirst(u32),
    RefuseWrite(u32),
    RefuseClose(u32),
}

fn error_reply(serial: u32, code: u32) -> Vec<u8> {
    let data = b"g-io-error-quark\0backend detail\0";
    let mut reply = [REPLY_ERROR, serial, code, data.len() as u32]
        .into_iter()
        .flat_map(u32::to_be_bytes)
        .collect::<Vec<_>>();
    reply.extend_from_slice(data);
    reply
}

fn backend(mut peer: UnixStream, answer: Answer) -> (Vec<u8>, bool) {
    let mut accepted = Vec::new();
    let mut closed = false;
    let mut first = true;
    loop {
        let mut header = [0u8; 20];
        if peer.read_exact(&mut header).is_err() {
            return (accepted, closed);
        }
        let word = |i: usize| u32::from_be_bytes(header[i * 4..i * 4 + 4].try_into().unwrap());
        let (command, serial, length) = (word(0), word(1), word(4));
        let mut data = vec![0; length as usize];
        peer.read_exact(&mut data).unwrap();
        let reply = match (command, answer) {
            (WRITE, Answer::RefuseWrite(code)) if first => error_reply(serial, code),
            (WRITE, _) => {
                let count = match answer {
                    Answer::ShortFirst(count) if first => count,
                    _ => length,
                };
                accepted.extend_from_slice(&data[..count as usize]);
                [REPLY_WRITTEN, serial, count, 0]
                    .into_iter()
                    .flat_map(u32::to_be_bytes)
                    .collect()
            }
            (CLOSE, Answer::RefuseClose(code)) => error_reply(serial, code),
            (CLOSE, _) => {
                closed = true;
                let mut reply = [REPLY_CLOSED, serial, 0, 4]
                    .into_iter()
                    .flat_map(u32::to_be_bytes)
                    .collect::<Vec<_>>();
                reply.extend_from_slice(b"etag");
                reply
            }
            _ => panic!("unexpected write-channel command {command}"),
        };
        first = false;
        peer.write_all(&reply).unwrap();
    }
}

fn run(source: &[u8], length: u64, answer: Answer) -> (Result<(), Failure>, Vec<u8>, bool) {
    let (mut client, peer) = UnixStream::pair().unwrap();
    let server = std::thread::spawn(move || backend(peer, answer));
    let mut serial = 1;
    let copied = copy(&mut client, &mut Bytes(source), length, &mut serial);
    let result = copied.and_then(|()| close(&mut client, serial));
    drop(client);
    let (accepted, closed) = server.join().unwrap();
    (result, accepted, closed)
}

#[test]
fn a_write_sends_every_byte_in_bounded_chunks_and_only_the_close_confirms_it() {
    let source = (0..CHUNK * 2 + 17).map(|i| i as u8).collect::<Vec<_>>();
    let (result, accepted, closed) = run(&source, source.len() as u64, Answer::Complete);
    result.unwrap();
    assert_eq!(accepted, source);
    assert!(closed);
    // A chunk-multiple length still proves the source ends there.
    let source = vec![7; CHUNK];
    let (result, accepted, closed) = run(&source, CHUNK as u64, Answer::Complete);
    result.unwrap();
    assert_eq!((accepted.len(), closed), (CHUNK, true));
    let (result, accepted, closed) = run(&[], 0, Answer::Complete);
    result.unwrap();
    assert!(accepted.is_empty() && closed);
}

#[test]
fn a_backend_that_accepts_part_of_a_chunk_receives_exactly_the_rest() {
    let source = b"0123456789abcdef".to_vec();
    let (result, accepted, closed) = run(&source, 16, Answer::ShortFirst(5));
    result.unwrap();
    assert_eq!(accepted, source);
    assert!(closed);
}

#[test]
fn a_source_that_ends_early_or_runs_long_is_refused_before_any_close() {
    let (result, _, closed) = run(b"short", 9, Answer::Complete);
    assert_eq!(result.unwrap_err().kind, FailureKind::Cancelled);
    assert!(!closed);
    let (result, accepted, closed) = run(b"longer than promised", 6, Answer::Complete);
    let failure = result.unwrap_err();
    assert_eq!(failure.kind, FailureKind::Io);
    assert!(failure.message.contains("changed size"));
    assert_eq!(accepted, b"longer");
    assert!(!closed);
}

#[test]
fn refused_writes_and_refused_closes_keep_the_backend_code_without_its_text() {
    // 14 is G_IO_ERROR_PERMISSION_DENIED: a share that allows no changes.
    let (result, accepted, _) = run(b"data", 4, Answer::RefuseWrite(14));
    let failure = result.unwrap_err();
    assert!(accepted.is_empty());
    let native = failure.native.as_ref().unwrap();
    assert_eq!(
        (native.domain.as_str(), native.code),
        ("g-io-error-quark", 14)
    );
    assert!(!failure.message.contains("backend detail"));
    // WebDAV uploads at close: its refusal is the only evidence of failure,
    // and it must not be mistaken for a completed file.
    let (result, accepted, closed) = run(b"data", 4, Answer::RefuseClose(12));
    let failure = result.unwrap_err();
    assert_eq!(accepted, b"data");
    assert!(!closed);
    assert_eq!(failure.native.unwrap().code, 12);
}
