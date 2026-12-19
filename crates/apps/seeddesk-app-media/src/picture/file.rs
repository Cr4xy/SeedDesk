//! Bounded file reads for editing one picture, including an animation's first frame.
use super::{CancellableError, Format, Limits, Picture, ReadCheck, Unreadable};
use crate::saved::{self, Why};
use std::fs::OpenOptions;
use std::io::{self, Read, Seek, SeekFrom};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

/// Open once; check format from Format::PREFIX bytes and stop immediately on non-pictures. Still
/// files use shared size/memory prechecks; GIF/WebP stream their first frame, with still_limit
/// bounding GIF's first frame and each retained WebP chunk (first relevant alpha chunk only, even
/// if empty; metadata/later frames excluded; max 4,096 WebP chunks).
pub fn read_for_editing(path: &Path, limits: Limits, still_limit: u64) -> Result<Picture, Why> {
    let unreadable = |error: std::io::Error| Why::Unopenable(error.to_string());
    let mut file = saved::open_regular(path)?.ok_or_else(|| {
        unreadable(std::io::Error::from_raw_os_error(
            rustix::io::Errno::NOENT.raw_os_error(),
        ))
    })?;
    let length = file.metadata().map_err(unreadable)?.len();
    let mut prefix = [0; Format::PREFIX];
    let count = length.min(Format::PREFIX as u64) as usize;
    file.read_exact(&mut prefix[..count]).map_err(unreadable)?;
    file.seek(SeekFrom::Start(0)).map_err(unreadable)?;
    let prefix = &prefix[..count];
    let decoded = match Format::of(prefix)
        .ok_or(Unreadable::NotAPicture)
        .map_err(why)?
    {
        Format::Gif => super::gif::decode_reader(&mut file, limits, still_limit),
        Format::WebP => super::webp::decode_reader(&mut file, length, limits, still_limit)
            .and_then(|picture| {
                super::orientation::read(&mut file, Format::WebP, length).apply(picture)
            }),
        _ => {
            admit_whole(prefix, length, limits).map_err(why)?;
            let bytes = saved::read_bounded_file(file, still_limit)?;
            super::decode(&bytes, limits)
        }
    };
    decoded.map_err(why)
}

fn why(error: Unreadable) -> Why {
    match error {
        Unreadable::TooManyBytes { limit } => Why::TooLarge { limit },
        Unreadable::NeedsMemory(shortfall) => Why::NeedsMemory(shortfall),
        other => Why::NotThisDocument(other.to_string()),
    }
}

/// Before reading length bytes in whole, refuse sizes past limits and files exceeding free memory
/// once read and decoded (file size alone when the prefix does not yet state dimensions).
fn admit_whole(prefix: &[u8], length: u64, limits: Limits) -> Result<(), Unreadable> {
    match super::size(prefix) {
        Ok((format, width, height)) => {
            super::check(width, height, limits)?;
            let needed = super::memory::whole_file(format, prefix, width, height, length);
            super::memory::admit(Some((width, height)), needed)?;
        }
        Err(_) => super::memory::admit(None, length)?,
    }
    Ok(())
}

/// Read the person's regular picture file without an arbitrary byte or chunk cap.
/// Call from a worker. Only the first animation frame is retained.
pub fn read_user_file_for_editing(path: &Path, limits: Limits) -> Result<Picture, Why> {
    match read_user_file_for_editing_cancellable(path, limits, &|| false) {
        Ok(picture) => Ok(picture),
        Err(CancellableError::Failed(error)) => Err(error),
        Err(CancellableError::Cancelled) => unreachable!("the read never cancels"),
    }
}

/// Read a regular picture from a worker, abandoning superseded work at I/O
/// and decode boundaries. Already executing syscalls and codecs may finish
/// before cancellation can be observed.
pub fn read_user_file_for_editing_cancellable(
    path: &Path,
    limits: Limits,
    cancelled: &impl Fn() -> bool,
) -> Result<Picture, CancellableError<Why>> {
    let check = ReadCheck::new(cancelled);
    let result = read_user_file_checked(path, limits, &check);
    // Mapping a genuine failure can itself occur after the last I/O stage.
    // Observe supersession once more before returning either success or error.
    check.check()?;
    result
}

fn read_user_file_checked(
    path: &Path,
    limits: Limits,
    check: &ReadCheck<'_>,
) -> Result<Picture, CancellableError<Why>> {
    check.check()?;
    // Do not canonicalize path: storage admission may pass a held /proc/self/fd path.
    let opened = OpenOptions::new()
        .read(true)
        .custom_flags(
            i32::try_from(rustix::fs::OFlags::NONBLOCK.bits()).expect("O_NONBLOCK fits in an int"),
        )
        .open(path);
    let mut file = match check.finish(opened) {
        Ok(file) => file,
        Err(CancellableError::Cancelled) => return Err(CancellableError::Cancelled),
        Err(CancellableError::Failed(error)) if error.kind() == io::ErrorKind::NotFound => {
            return Err(CancellableError::Failed(Why::Unopenable(
                "the file does not exist".into(),
            )));
        }
        Err(error) => return Err(io_failure(error)),
    };
    check.check()?;
    let metadata = check.finish(file.metadata()).map_err(io_failure)?;
    if !metadata.is_file() {
        return Err(CancellableError::Failed(Why::NotRegular));
    }
    check.check()?;
    let length = check.finish(file.metadata()).map_err(io_failure)?.len();
    read_user_reader(&mut file, length, limits, check)
}

fn io_failure(error: CancellableError<io::Error>) -> CancellableError<Why> {
    match error {
        CancellableError::Cancelled => CancellableError::Cancelled,
        CancellableError::Failed(error) => {
            CancellableError::Failed(Why::Unopenable(error.to_string()))
        }
    }
}
fn codec_failure(error: CancellableError<Unreadable>) -> CancellableError<Why> {
    match error {
        CancellableError::Cancelled => CancellableError::Cancelled,
        CancellableError::Failed(error) => CancellableError::Failed(why(error)),
    }
}

fn read_user_reader(
    reader: &mut (impl Read + Seek),
    length: u64,
    limits: Limits,
    check: &ReadCheck<'_>,
) -> Result<Picture, CancellableError<Why>> {
    // This adapter is below the GIF decoder's BufReader: buffered bytes do
    // not incur per-byte cancellation queries, only actual refills do.
    let mut reader = CheckedReader {
        inner: reader,
        check,
    };
    let mut prefix = [0; Format::PREFIX];
    let count = length.min(Format::PREFIX as u64) as usize;
    check.check()?;
    check
        .finish(reader.read_exact(&mut prefix[..count]))
        .map_err(io_failure)?;
    let prefix = &prefix[..count];
    let format = check
        .finish(Format::of(prefix).ok_or(Unreadable::NotAPicture))
        .map_err(codec_failure)?;
    check.check()?;
    check
        .finish(reader.seek(SeekFrom::Start(0)))
        .map_err(io_failure)?;
    check.check()?;
    match format {
        Format::Gif => {
            let decoded = super::gif::decode_reader(&mut reader, limits, u64::MAX);
            check.finish(decoded).map_err(codec_failure)
        }
        Format::WebP => {
            let decoded = super::webp::decode_user_reader(&mut reader, length, limits);
            let picture = check.finish(decoded).map_err(codec_failure)?;
            read_orientation(&mut reader, Format::WebP, length, picture, check)
        }
        Format::Png | Format::Jpeg | Format::Bmp | Format::Ico => {
            check
                .finish(admit_whole(prefix, length, limits))
                .map_err(codec_failure)?;
            let bytes = read_regular_checked(&mut reader, length, check)?;
            super::decode_checked(&bytes, limits, check).map_err(codec_failure)
        }
    }
}

fn read_orientation(
    reader: &mut (impl Read + Seek),
    format: Format,
    length: u64,
    picture: Picture,
    check: &ReadCheck<'_>,
) -> Result<Picture, CancellableError<Why>> {
    check.check()?;
    let orientation = super::orientation::read(reader, format, length);
    // orientation::read swallows I/O errors, so re-check sticky cancellation before apply().
    check.check()?;
    let oriented = orientation.apply(picture);
    check.finish(oriented).map_err(codec_failure)
}

const READ_CHUNK: usize = 64 * 1024;
/// Reserve stated length (already admitted with decode) at once; if the file grows past it while
/// reading, re-admit the growth against free memory on every doubling.
fn read_regular_checked(
    reader: &mut impl Read,
    length: u64,
    check: &ReadCheck<'_>,
) -> Result<Vec<u8>, CancellableError<Why>> {
    let needs_memory = |shortfall| CancellableError::Failed(Why::NeedsMemory(shortfall));
    let mut bytes = Vec::new();
    let stated = usize::try_from(length).unwrap_or(usize::MAX);
    super::memory::reserve(&mut bytes, stated, None).map_err(needs_memory)?;
    let mut chunk = [0; READ_CHUNK];
    loop {
        let read = reader.read(&mut chunk);
        let count = match check.finish(read) {
            Ok(0) => return Ok(bytes),
            Ok(count) => count,
            Err(CancellableError::Failed(error)) if error.kind() == io::ErrorKind::Interrupted => {
                continue
            }
            Err(error) => return Err(io_failure(error)),
        };
        if bytes.capacity() - bytes.len() < count {
            let wanted = bytes.capacity().saturating_mul(2).max(bytes.len() + count);
            let more = wanted - bytes.len();
            super::memory::reserve(&mut bytes, more, None).map_err(needs_memory)?;
        }
        bytes.extend_from_slice(&chunk[..count]);
    }
}

#[derive(Debug)]
struct CancelledRead;
impl std::fmt::Display for CancelledRead {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("the picture read was cancelled")
    }
}
impl std::error::Error for CancelledRead {}

struct CheckedReader<'reader, 'cancel, R> {
    inner: R,
    check: &'reader ReadCheck<'cancel>,
}
impl<R> CheckedReader<'_, '_, R> {
    fn before(&self) -> io::Result<()> {
        self.check
            .check::<io::Error>()
            .map_err(|_| io::Error::other(CancelledRead))
    }
    fn after<T>(&self, result: io::Result<T>) -> io::Result<T> {
        match self.check.finish(result) {
            Ok(value) => Ok(value),
            Err(CancellableError::Cancelled) => Err(io::Error::other(CancelledRead)),
            Err(CancellableError::Failed(error)) => Err(error),
        }
    }
}
impl<R: Read> Read for CheckedReader<'_, '_, R> {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        self.before()?;
        let count = output.len().min(READ_CHUNK);
        let result = self.inner.read(&mut output[..count]);
        self.after(result)
    }
}
impl<R: Seek> Seek for CheckedReader<'_, '_, R> {
    fn seek(&mut self, at: SeekFrom) -> io::Result<u64> {
        self.before()?;
        let result = self.inner.seek(at);
        self.after(result)
    }
}

#[cfg(test)]
mod user_file_tests {
    use super::*;
    #[test]
    fn missing_picture_readers_keep_their_decided_error_wording() {
        let dir = crate::test_support::Directory::new("missing-picture");
        let path = dir.join("missing.png");
        let limits = Limits {
            max_edge: 16,
            max_pixels: 256,
        };
        let expected = Why::Unopenable("No such file or directory (os error 2)".into());
        assert_eq!(read_for_editing(&path, limits, 1024).unwrap_err(), expected);
        assert_eq!(
            read_user_file_for_editing(&path, limits).unwrap_err(),
            Why::Unopenable("the file does not exist".into())
        );
    }

    #[test]
    fn a_valid_regular_picture_can_exceed_a_callers_bounded_allowance() {
        let dir = crate::test_support::Directory::new("uncapped-picture");
        let limits = Limits {
            max_edge: 16,
            max_pixels: 256,
        };
        let bytes = crate::png::encode(2, 1, &[255; 8]).unwrap();
        let path = dir.join("picture.png");
        dir.write("picture.png", bytes);
        assert!(matches!(
            read_for_editing(&path, limits, 8),
            Err(Why::TooLarge { .. })
        ));
        assert_eq!(
            read_user_file_for_editing(&path, limits).unwrap().pixels(),
            &[0xffff_ffff; 2]
        );
        assert_eq!(
            read_user_file_for_editing(&dir.path, limits),
            Err(Why::NotRegular)
        );
        let fifo = dir.join("picture.fifo");
        rustix::fs::mknodat(
            rustix::fs::CWD,
            &fifo,
            rustix::fs::FileType::Fifo,
            rustix::fs::Mode::RUSR | rustix::fs::Mode::WUSR,
            0,
        )
        .unwrap();
        assert_eq!(
            read_user_file_for_editing(&fifo, limits),
            Err(Why::NotRegular)
        );
        assert_eq!(
            read_user_file_for_editing(Path::new("/dev/null"), limits),
            Err(Why::NotRegular)
        );
    }
}

#[cfg(test)]
#[path = "file_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "file_cancel_tests.rs"]
mod cancel_tests;
