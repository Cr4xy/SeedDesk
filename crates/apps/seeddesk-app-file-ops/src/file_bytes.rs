//! Moves a file's bytes into a new file the cheapest way the two allow: by
//! sharing them on a filesystem that can (Btrfs, XFS, bcachefs), by having the
//! kernel or the server copy them, and otherwise through one buffer kept for
//! the whole operation. None of these is durable by itself: whoever asks
//! flushes the file afterwards, whichever way it was written.

use std::fs::File;
use std::io::{self, Read, Write};

use rustix::io::Errno;

/// The most one request moves, so that Stop is heard and progress told often
/// enough on a slow drive.
const PIECE: usize = 1024 * 1024;

type Share = fn(&File, &File) -> Result<(), Errno>;
type Range = fn(&File, &File, usize) -> Result<usize, Errno>;

pub(crate) struct Bytes {
    share: Share,
    range: Range,
    /// Made when a file first needs it, and then used for every one.
    buffer: Vec<u8>,
}

impl Default for Bytes {
    fn default() -> Self {
        Self::with(
            |input, output| rustix::fs::ioctl_ficlone(output, input),
            |input, output, most| rustix::fs::copy_file_range(input, None, output, None, most),
        )
    }
}

impl Bytes {
    fn with(share: Share, range: Range) -> Self {
        Self {
            share,
            range,
            buffer: Vec::new(),
        }
    }

    /// Write everything `input` still holds to `output`, which is empty, and
    /// answer how much that was. `wrote` hears of every piece and may stop
    /// after it; `failed` words what the filesystem refused.
    pub(crate) fn copy<E>(
        &mut self,
        mut input: &File,
        mut output: &File,
        failed: impl Fn(io::Error) -> E,
        wrote: &mut dyn FnMut(u64) -> Result<(), E>,
    ) -> Result<u64, E> {
        if (self.share)(input, output).is_ok() {
            let length = output.metadata().map_err(&failed)?.len();
            wrote(length)?;
            return Ok(length);
        }
        let mut written = 0_u64;
        loop {
            match (self.range)(input, output, PIECE) {
                // Either the end, or a file that says nothing of its length:
                // reading it below tells them apart.
                Ok(0) => break,
                Ok(count) => {
                    written += count as u64;
                    wrote(count as u64)?;
                }
                Err(Errno::INTR) => {}
                // Not offered here, or it failed: both files stand where the
                // last piece ended, so plain reading and writing goes on from
                // there and meets a real failure again by its own name.
                Err(_) => break,
            }
        }
        if self.buffer.is_empty() {
            self.buffer
                .try_reserve_exact(PIECE)
                .map_err(|error| failed(io::Error::other(error)))?;
            self.buffer.resize(PIECE, 0);
        }
        loop {
            let count = match input.read(&mut self.buffer) {
                Ok(0) => return Ok(written),
                Ok(count) => count,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(failed(error)),
            };
            output.write_all(&self.buffer[..count]).map_err(&failed)?;
            written += count as u64;
            wrote(count as u64)?;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            Self(crate::test_scratch_directory("file-bytes", name))
        }

        /// A file of `length` patterned bytes, open for reading, and a new
        /// one to fill.
        fn files(&self, length: usize) -> (Vec<u8>, File, File) {
            let bytes: Vec<u8> = (0..length).map(|at| (at * 31 % 251) as u8).collect();
            seeddesk_atomic_file::write(self.0.join("from"), &bytes).unwrap();
            let _ = std::fs::remove_file(self.0.join("to"));
            let to = File::create_new(self.0.join("to")).unwrap();
            (bytes, File::open(self.0.join("from")).unwrap(), to)
        }

        fn written(&self) -> Vec<u8> {
            std::fs::read(self.0.join("to")).unwrap()
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            crate::remove_test_scratch(&self.0);
        }
    }

    const NO_SHARE: Share = |_, _| Err(Errno::OPNOTSUPP);

    fn run(bytes: &mut Bytes, from: &File, to: &File) -> (Result<u64, String>, Vec<u64>) {
        let mut told = Vec::new();
        let result = bytes.copy(from, to, |error| error.to_string(), &mut |count| {
            told.push(count);
            Ok(())
        });
        (result, told)
    }

    /// Every refusal a filesystem may answer with ends in the same file.
    #[test]
    fn every_way_writes_every_byte_and_tells_of_each() {
        let refusals: [Range; 4] = [
            |_, _, _| Err(Errno::XDEV),
            |_, _, _| Err(Errno::NOSYS),
            |_, _, _| Err(Errno::OPNOTSUPP),
            // A file that claims no length is read to find out.
            |_, _, _| Ok(0),
        ];
        let scratch = Scratch::new("ways");
        for length in [0, 1, PIECE, 2 * PIECE + 77] {
            let mut ways: Vec<Bytes> = refusals
                .iter()
                .map(|range| Bytes::with(NO_SHARE, *range))
                .collect();
            ways.push(Bytes::default());
            ways.push(Bytes::with(NO_SHARE, Bytes::default().range));
            for (way, bytes) in ways.iter_mut().enumerate() {
                let (wanted, from, to) = scratch.files(length);
                let (result, told) = run(bytes, &from, &to);
                assert_eq!(result, Ok(length as u64), "way {way}, {length} bytes");
                assert_eq!(told.iter().sum::<u64>(), length as u64);
                assert!(scratch.written() == wanted, "way {way}, {length} bytes");
            }
        }
    }

    #[test]
    fn shared_bytes_are_told_of_once_and_never_read() {
        let scratch = Scratch::new("shared");
        let (wanted, from, to) = scratch.files(2 * PIECE);
        // Stands in for a filesystem that shares extents, which a test
        // machine need not have.
        let mut bytes = Bytes::with(
            |input, mut output| {
                let mut whole = Vec::new();
                let mut input = input;
                input.read_to_end(&mut whole).unwrap();
                output.write_all(&whole).unwrap();
                Ok(())
            },
            |_, _, _| panic!("shared already"),
        );
        let (result, told) = run(&mut bytes, &from, &to);
        assert_eq!(result, Ok(wanted.len() as u64));
        assert_eq!(told, [wanted.len() as u64]);
        assert!(scratch.written() == wanted);
        assert!(bytes.buffer.is_empty(), "no buffer was needed");
    }

    #[test]
    fn a_copy_that_fails_half_way_goes_on_from_there() {
        let scratch = Scratch::new("half-way");
        let (wanted, from, to) = scratch.files(3 * PIECE);
        let mut bytes = Bytes::with(NO_SHARE, |input, output, most| {
            let mut input = input;
            if std::io::Seek::stream_position(&mut input).unwrap() > 0 {
                return Err(Errno::IO);
            }
            (Bytes::default().range)(input, output, most)
        });
        let (result, told) = run(&mut bytes, &from, &to);
        assert_eq!(result, Ok(wanted.len() as u64));
        assert_eq!(told.iter().sum::<u64>(), wanted.len() as u64);
        assert!(scratch.written() == wanted);
    }

    #[test]
    fn stop_is_heard_after_each_piece_and_the_buffer_is_kept() {
        let scratch = Scratch::new("stop");
        for mut bytes in [
            Bytes::with(NO_SHARE, Bytes::default().range),
            Bytes::with(NO_SHARE, |_, _, _| Err(Errno::XDEV)),
        ] {
            let (_, from, to) = scratch.files(3 * PIECE);
            let mut told = 0;
            let result = bytes.copy(&from, &to, |error| error.to_string(), &mut |count| {
                told += count;
                Err("stopped".to_owned())
            });
            assert_eq!(result, Err("stopped".to_owned()));
            assert!(told <= PIECE as u64, "{told} bytes before it was heard");
        }
        let mut bytes = Bytes::with(NO_SHARE, |_, _, _| Err(Errno::XDEV));
        let (_, from, to) = scratch.files(10);
        assert!(run(&mut bytes, &from, &to).0.is_ok());
        let buffer = bytes.buffer.as_ptr();
        let (_, from, to) = scratch.files(20);
        assert!(run(&mut bytes, &from, &to).0.is_ok());
        assert_eq!(bytes.buffer.as_ptr(), buffer, "one buffer for every file");
    }

    #[test]
    fn a_destination_that_refuses_bytes_says_why() {
        let scratch = Scratch::new("refused");
        let (_, from, _) = scratch.files(10);
        let to = File::open(scratch.0.join("to")).unwrap();
        let (result, _) = run(&mut Bytes::default(), &from, &to);
        let reason = io::Error::from(Errno::BADF).to_string();
        assert_eq!(result, Err(reason));
    }
}
