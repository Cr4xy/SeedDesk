use super::{read_private_protocol_line, PrivateProtocolInput};
use std::{
    collections::VecDeque,
    io::{self, BufRead, Cursor, Read},
};

enum Step {
    Bytes(&'static [u8]),
    Error(io::ErrorKind),
}
struct Controlled {
    steps: VecDeque<Step>,
    reads: usize,
    largest_read: usize,
}
impl Controlled {
    fn new(steps: impl IntoIterator<Item = Step>) -> Self {
        Self {
            steps: steps.into_iter().collect(),
            reads: 0,
            largest_read: 0,
        }
    }
}
impl Read for Controlled {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        self.reads += 1;
        self.largest_read = self.largest_read.max(output.len());
        match self.steps.pop_front() {
            Some(Step::Bytes(bytes)) => {
                let count = bytes.len().min(output.len());
                output[..count].copy_from_slice(&bytes[..count]);
                if count < bytes.len() {
                    self.steps.push_front(Step::Bytes(&bytes[count..]));
                }
                Ok(count)
            }
            Some(Step::Error(kind)) => {
                // Exercise a reader that touched storage before failing.
                output.fill(0xa5);
                Err(io::Error::from(kind))
            }
            None => Ok(0),
        }
    }
}

#[test]
fn consumed_prefix_is_wiped_while_the_next_request_remains_in_read_ahead() {
    let source = Controlled::new([Step::Bytes(b"alpha\nbeta\n")]);
    let mut input = PrivateProtocolInput::new(source);
    assert_eq!(
        &*read_private_protocol_line(&mut input).unwrap(),
        b"alpha\n"
    );
    assert!(input.buffer[..6].iter().all(|&byte| byte == 0));
    assert_eq!(&input.buffer[6..11], b"beta\n");
    assert_eq!(input.source.reads, 1);
    assert_eq!(&*read_private_protocol_line(&mut input).unwrap(), b"beta\n");
    assert!(input.buffer.iter().all(|&byte| byte == 0));
    assert_eq!(
        input.source.reads, 1,
        "second request needs no extra syscall"
    );
    assert_eq!(input.source.largest_read, 8192);
    assert!(read_private_protocol_line(&mut input).unwrap().is_empty());
}

#[test]
fn framing_spans_read_ahead_buffers_and_keeps_the_following_line() {
    let mut bytes = vec![b'x'; 8192 + 31];
    bytes.extend_from_slice(b"\nnext\n");
    let mut input = PrivateProtocolInput::new(Cursor::new(bytes));
    let line = read_private_protocol_line(&mut input).unwrap();
    assert_eq!(line.len(), 8192 + 32);
    assert_eq!(line.last(), Some(&b'\n'));
    assert!(line[..line.len() - 1].iter().all(|&byte| byte == b'x'));
    assert!(input.buffer[..32].iter().all(|&byte| byte == 0));
    assert_eq!(&input.buffer[input.start..input.end], b"next\n");
    assert_eq!(&*read_private_protocol_line(&mut input).unwrap(), b"next\n");
    assert!(input.buffer.iter().all(|&byte| byte == 0));
}

#[test]
fn eof_preserves_an_unterminated_boundary_and_wipes_consumed_storage() {
    let source = Controlled::new([Step::Bytes(b"unterminated")]);
    let mut input = PrivateProtocolInput::new(source);
    assert_eq!(
        &*read_private_protocol_line(&mut input).unwrap(),
        b"unterminated"
    );
    assert!(input.buffer.iter().all(|&byte| byte == 0));
    assert!(read_private_protocol_line(&mut input).unwrap().is_empty());
}

#[test]
fn interrupted_reads_retry_and_hard_errors_wipe_all_touched_read_storage() {
    let source = Controlled::new([
        Step::Error(io::ErrorKind::Interrupted),
        Step::Bytes(b"ok\n"),
    ]);
    let mut input = PrivateProtocolInput::new(source);
    assert_eq!(&*read_private_protocol_line(&mut input).unwrap(), b"ok\n");
    assert_eq!(input.source.reads, 2);
    assert!(input.buffer.iter().all(|&byte| byte == 0));

    let source = Controlled::new([
        Step::Bytes(b"private prefix"),
        Step::Error(io::ErrorKind::BrokenPipe),
    ]);
    let mut input = PrivateProtocolInput::new(source);
    assert!(read_private_protocol_line(&mut input).is_err());
    assert!(input.buffer.iter().all(|&byte| byte == 0));
    assert_eq!((input.start, input.end), (0, 0));
}

#[test]
fn drop_wipes_unread_bytes_without_unsafe_inspection_of_freed_memory() {
    let mut storage = [0; 8192];
    {
        let mut input = PrivateProtocolInput {
            source: Controlled::new([Step::Bytes(b"private\nnext\n")]),
            buffer: &mut storage,
            start: 0,
            end: 0,
        };
        assert_eq!(input.fill_buf().unwrap(), b"private\nnext\n");
        input.consume(3);
        assert!(input.buffer[..3].iter().all(|&byte| byte == 0));
        assert_eq!(&input.buffer[3..13], b"vate\nnext\n");
    }
    assert!(storage.iter().all(|&byte| byte == 0));
}

#[test]
fn read_obeys_empty_output_and_consume_never_advances_beyond_available_bytes() {
    let mut input = PrivateProtocolInput::new(Controlled::new([Step::Bytes(b"private")]));
    assert_eq!(input.read(&mut []).unwrap(), 0);
    assert_eq!(input.source.reads, 0);
    let mut output = [0; 3];
    assert_eq!(input.read(&mut output).unwrap(), 3);
    assert_eq!(&output, b"pri");
    assert!(input.buffer[..3].iter().all(|&byte| byte == 0));
    input.consume(usize::MAX);
    assert_eq!(input.start, input.end);
    assert!(input.buffer.iter().all(|&byte| byte == 0));
}
