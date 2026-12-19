use super::tests::{GIF, LIMITS};
use super::*;
use crate::test_support::Directory;
use std::cell::Cell;
use std::io::Cursor;
use std::os::fd::AsRawFd;

struct Mock<'a> {
    bytes: Cursor<Vec<u8>>,
    cancelled: &'a Cell<bool>,
    reads: usize,
    seeks: usize,
    largest_read: usize,
    cancel_read: Option<usize>,
    cancel_seek: Option<usize>,
    read_error: Option<(usize, io::ErrorKind)>,
    seek_error: Option<(usize, io::ErrorKind)>,
}
impl<'a> Mock<'a> {
    fn new(bytes: Vec<u8>, cancelled: &'a Cell<bool>) -> Self {
        Self {
            bytes: Cursor::new(bytes),
            cancelled,
            reads: 0,
            seeks: 0,
            largest_read: 0,
            cancel_read: None,
            cancel_seek: None,
            read_error: None,
            seek_error: None,
        }
    }
}
impl Read for Mock<'_> {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        self.reads += 1;
        self.largest_read = self.largest_read.max(output.len());
        assert!(output.len() <= READ_CHUNK);
        if self.cancel_read == Some(self.reads) {
            self.cancelled.set(true);
        }
        if let Some((call, kind)) = self.read_error {
            if call == self.reads {
                return Err(io::Error::from(kind));
            }
        }
        self.bytes.read(output)
    }
}
impl Seek for Mock<'_> {
    fn seek(&mut self, at: SeekFrom) -> io::Result<u64> {
        self.seeks += 1;
        if self.cancel_seek == Some(self.seeks) {
            self.cancelled.set(true);
        }
        if let Some((call, kind)) = self.seek_error {
            if call == self.seeks {
                return Err(io::Error::from(kind));
            }
        }
        self.bytes.seek(at)
    }
}

#[test]
fn cancellation_after_read_is_sticky_and_stops_future_underlying_operations() {
    let cancelled = Cell::new(false);
    // The predicate reports cancellation once only. The shared check must
    // retain it after a codec has converted the adapter's error.
    let predicate = || cancelled.replace(false);
    let check = ReadCheck::new(&predicate);
    let mut mock = Mock::new(vec![7; READ_CHUNK + 13], &cancelled);
    mock.cancel_read = Some(1);
    let mut reader = CheckedReader {
        inner: &mut mock,
        check: &check,
    };
    let mut output = vec![0; READ_CHUNK + 1];
    let error = reader.read(&mut output).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::Other);
    assert!(error.get_ref().unwrap().is::<CancelledRead>());
    assert_eq!(
        reader.read(&mut output).unwrap_err().kind(),
        io::ErrorKind::Other
    );
    assert_eq!(
        reader.seek(SeekFrom::Start(0)).unwrap_err().kind(),
        io::ErrorKind::Other
    );
    assert!(matches!(
        check.finish(Err::<(), _>("mapped codec failure")),
        Err(CancellableError::Cancelled)
    ));
    assert_eq!(mock.reads, 1);
    assert_eq!(mock.seeks, 0);
    assert_eq!(mock.largest_read, READ_CHUNK);
}

#[test]
fn cancellation_overrides_underlying_read_and_seek_errors_without_retry() {
    let cancelled = Cell::new(false);
    let predicate = || cancelled.get();
    let check = ReadCheck::new(&predicate);
    let mut mock = Mock::new(vec![1, 2], &cancelled);
    mock.cancel_read = Some(1);
    mock.read_error = Some((1, io::ErrorKind::Interrupted));
    let mut reader = CheckedReader {
        inner: &mut mock,
        check: &check,
    };
    assert_eq!(
        reader.read_exact(&mut [0; 2]).unwrap_err().kind(),
        io::ErrorKind::Other
    );
    assert_eq!(mock.reads, 1, "read_exact must not retry cancellation");

    cancelled.set(false);
    let check = ReadCheck::new(&predicate);
    let mut mock = Mock::new(Vec::new(), &cancelled);
    mock.cancel_seek = Some(1);
    mock.seek_error = Some((1, io::ErrorKind::PermissionDenied));
    let mut reader = CheckedReader {
        inner: &mut mock,
        check: &check,
    };
    assert_eq!(
        reader.seek(SeekFrom::Start(4)).unwrap_err().kind(),
        io::ErrorKind::Other
    );
    assert!(matches!(
        check.finish(Ok::<_, io::Error>(())),
        Err(CancellableError::Cancelled)
    ));
    assert_eq!(mock.seeks, 1);
}

#[test]
fn genuine_io_errors_and_interrupt_retries_keep_their_existing_meaning() {
    let cancelled = Cell::new(false);
    let predicate = || false;
    let check = ReadCheck::new(&predicate);
    let mut mock = Mock::new(vec![1, 2, 3], &cancelled);
    mock.read_error = Some((1, io::ErrorKind::Interrupted));
    let mut reader = CheckedReader {
        inner: &mut mock,
        check: &check,
    };
    assert_eq!(
        read_regular_checked(&mut reader, 0, &check).unwrap(),
        [1, 2, 3]
    );
    assert_eq!(mock.reads, 3, "one interruption, the bytes, then EOF");

    let mut mock = Mock::new(Vec::new(), &cancelled);
    mock.read_error = Some((1, io::ErrorKind::PermissionDenied));
    let mut reader = CheckedReader {
        inner: &mut mock,
        check: &check,
    };
    assert_eq!(
        reader.read(&mut [0]).unwrap_err().kind(),
        io::ErrorKind::PermissionDenied
    );
    let mut mock = Mock::new(Vec::new(), &cancelled);
    mock.seek_error = Some((1, io::ErrorKind::InvalidInput));
    let mut reader = CheckedReader {
        inner: &mut mock,
        check: &check,
    };
    assert_eq!(
        reader.seek(SeekFrom::Start(4)).unwrap_err().kind(),
        io::ErrorKind::InvalidInput
    );
}

#[test]
fn regular_reads_use_bounded_chunks_and_discard_a_cancelled_partial_buffer() {
    let cancelled = Cell::new(false);
    let predicate = || cancelled.get();
    let check = ReadCheck::new(&predicate);
    let bytes = vec![0x5a; 2 * READ_CHUNK + 17];
    let mut mock = Mock::new(bytes.clone(), &cancelled);
    let mut reader = CheckedReader {
        inner: &mut mock,
        check: &check,
    };
    assert_eq!(read_regular_checked(&mut reader, 0, &check).unwrap(), bytes);
    assert_eq!(mock.reads, 4);
    assert_eq!(mock.largest_read, READ_CHUNK);

    let check = ReadCheck::new(&predicate);
    let mut mock = Mock::new(bytes, &cancelled);
    mock.cancel_read = Some(2);
    let mut reader = CheckedReader {
        inner: &mut mock,
        check: &check,
    };
    assert!(matches!(
        read_regular_checked(&mut reader, 0, &check),
        Err(CancellableError::Cancelled)
    ));
    assert_eq!(mock.reads, 2);
}

#[test]
fn gif_cancellation_sits_below_buffering_and_preserves_first_frame_reads() {
    let mut bytes = GIF[..19].to_vec();
    bytes.resize(19 + 16 * 1024, 0);
    bytes.extend_from_slice(&GIF[19..]);
    let cancelled = Cell::new(false);
    let queries = Cell::new(0);
    let predicate = || {
        queries.set(queries.get() + 1);
        cancelled.get()
    };
    let check = ReadCheck::new(&predicate);
    let mut mock = Mock::new(bytes.clone(), &cancelled);
    let picture = read_user_reader(&mut mock, bytes.len() as u64, LIMITS, &check).unwrap();
    assert_eq!(picture.pixel(0, 0), 0xffff_0000);
    assert!(
        mock.reads <= 4,
        "one signature read and buffered GIF refills"
    );
    assert!(
        queries.get() <= 4 * mock.reads + 32,
        "buffered GIF bytes must not each query cancellation"
    );

    let check = ReadCheck::new(&predicate);
    let mut mock = Mock::new(bytes.clone(), &cancelled);
    mock.cancel_read = Some(2);
    assert!(matches!(
        read_user_reader(&mut mock, bytes.len() as u64, LIMITS, &check),
        Err(CancellableError::Cancelled)
    ));
    assert_eq!(mock.reads, 2);
}

#[test]
fn best_effort_orientation_cannot_hide_cancelled_reads_or_seeks() {
    for during_read in [false, true] {
        let cancelled = Cell::new(false);
        let predicate = || cancelled.replace(false);
        let check = ReadCheck::new(&predicate);
        let mut mock = Mock::new(b"RIFF\x10\0\0\0WEBP\0\0\0\0".to_vec(), &cancelled);
        if during_read {
            mock.cancel_read = Some(1);
            mock.read_error = Some((1, io::ErrorKind::UnexpectedEof));
        } else {
            mock.cancel_seek = Some(1);
            mock.seek_error = Some((1, io::ErrorKind::InvalidInput));
        }
        let mut reader = CheckedReader {
            inner: &mut mock,
            check: &check,
        };
        let picture = Picture::new(2, 1, vec![0xff11_2233, 0xff44_5566]).unwrap();
        assert!(matches!(
            read_orientation(&mut reader, Format::WebP, 16, picture, &check),
            Err(CancellableError::Cancelled)
        ));
        assert_eq!(mock.seeks, 1);
        assert_eq!(mock.reads, usize::from(during_read));
    }
}

#[test]
fn regular_paths_and_held_proc_descriptors_keep_their_picture_support() {
    let directory = Directory::new("cancellable-picture");
    directory.write("picture.png", crate::png::encode(2, 1, &[255; 8]).unwrap());
    let path = directory.join("picture.png");
    let expected = read_user_file_for_editing(&path, LIMITS).unwrap();
    assert_eq!(
        read_user_file_for_editing_cancellable(&path, LIMITS, &|| false).unwrap(),
        expected
    );
    let held = rustix::fs::open(
        &path,
        rustix::fs::OFlags::PATH | rustix::fs::OFlags::CLOEXEC,
        rustix::fs::Mode::empty(),
    )
    .unwrap();
    std::fs::remove_file(&path).unwrap();
    // descriptor-path: in-process this test reopens its own held picture descriptor
    let proc_path = std::path::PathBuf::from(format!("/proc/self/fd/{}", held.as_raw_fd()));
    assert_eq!(
        read_user_file_for_editing_cancellable(&proc_path, LIMITS, &|| false).unwrap(),
        expected
    );
    assert!(matches!(
        read_user_file_for_editing_cancellable(&path, LIMITS, &|| true),
        Err(CancellableError::Cancelled)
    ));
    assert!(matches!(
        read_user_file_for_editing_cancellable(&directory.path, LIMITS, &|| false),
        Err(CancellableError::Failed(Why::NotRegular))
    ));
}

#[test]
fn public_exit_checks_cancellation_after_genuine_missing_or_nonregular_failure() {
    let directory = Directory::new("picture-cancel-before-reply");
    for (path, stop_at) in [
        (directory.join("missing.png"), 3),
        (directory.path.clone(), 5),
    ] {
        let queries = Cell::new(0);
        let predicate = || {
            queries.set(queries.get() + 1);
            queries.get() == stop_at
        };
        assert!(matches!(
            read_user_file_for_editing_cancellable(&path, LIMITS, &predicate),
            Err(CancellableError::Cancelled)
        ));
        assert_eq!(queries.get(), stop_at);
    }
}
