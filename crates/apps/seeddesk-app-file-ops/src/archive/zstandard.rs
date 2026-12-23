//! Zstandard files, read and written in this process. 7-Zip packs and unpacks the tar inside a
//! `.tar.zst`; not every supported distribution's 7-Zip knows the compression around it, and none
//! can write it, so this is the one way for all of them. The decoder is all Rust, so an untrusted
//! file needs no program of its own to be read in.

use super::{could_not_start, ui, Engine, Items, Scratch, Volumes};
use crate::space_reserve;
use rustix::fs::{Mode, OFlags};
use ruzstd::decoding::errors::{FrameDecoderError, ReadFrameHeaderError};
use ruzstd::decoding::StreamingDecoder;
use ruzstd::encoding::{compress, CompressionLevel};
use std::fs::File;
use std::io::{BufReader, Read, Write};
use std::os::fd::{AsRawFd, OwnedFd};
use std::path::Path;

/// How much is decoded, written and accounted for between two looks at Stop.
const CHUNK: usize = 128 * 1024;

/// Why a stage ended early.
enum Failed {
    /// Stop, or the filesystem's reserve; the engine says which.
    Stopped,
    Read(std::io::Error),
    Write(std::io::Error),
    /// The file says it needs more than this decoder offers.
    Unsupported,
    Incomplete,
    Damaged,
}

fn decoding(error: &FrameDecoderError) -> Failed {
    match error {
        FrameDecoderError::WindowSizeTooBig { .. } | FrameDecoderError::DictNotProvided { .. } => {
            Failed::Unsupported
        }
        error => reading(error),
    }
}

/// A source that ended in the middle of something is an incomplete file, not a damaged one.
fn reading(error: &(dyn std::error::Error + 'static)) -> Failed {
    let mut cause = Some(error);
    while let Some(error) = cause {
        if let Some(error) = error.downcast_ref::<std::io::Error>() {
            if error.kind() == std::io::ErrorKind::UnexpectedEof {
                return Failed::Incomplete;
            }
            if let Some(inner) = error.get_ref() {
                return match inner.downcast_ref::<FrameDecoderError>() {
                    Some(inner) => decoding(inner),
                    None => Failed::Damaged,
                };
            }
        }
        cause = error.source();
    }
    Failed::Damaged
}

/// Counts what is read, so progress follows the file that was chosen.
struct Counted<R> {
    inner: R,
    read: u64,
}

impl<R: Read> Read for Counted<R> {
    fn read(&mut self, into: &mut [u8]) -> std::io::Result<usize> {
        let count = self.inner.read(into)?;
        self.read += count as u64;
        Ok(count)
    }
}

fn percent(done: u64, all: u64) -> u8 {
    let share = u128::from(done) * 100 / u128::from(all.max(1));
    u8::try_from(share.min(100)).unwrap_or(100)
}

/// The held file `held`, opened for reading itself and not by its name.
fn reopen(held: &OwnedFd) -> std::io::Result<File> {
    File::open(
        // descriptor-path: in-process reads this process's own held archive
        format!("/proc/self/fd/{}", held.as_raw_fd()),
    )
}

/// A new file in a directory of the workspace, which nothing there can stand in for.
fn new_file(scratch: &Scratch, output: &Path, mode: u32) -> std::io::Result<File> {
    let inside = output
        .strip_prefix(&scratch.path)
        .expect("only paths in the workspace are written");
    Ok(rustix::fs::openat2(
        &scratch.directory,
        inside,
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::from_raw_mode(mode),
        rustix::fs::ResolveFlags::BENEATH | rustix::fs::ResolveFlags::NO_SYMLINKS,
    )?
    .into())
}

impl Engine<'_> {
    /// Unpack the chosen `.zst` file into the new file `output` of the workspace.
    pub(super) fn decompress_zstandard(
        &mut self,
        chosen: &Volumes,
        output: &Path,
        mode: u32,
        scratch: &Scratch,
        name: &str,
        progress: &mut crate::Progress<'_>,
    ) -> Result<(), ui::Presented> {
        self.check()?;
        let source = reopen(&chosen.chosen.0).map_err(|error| could_not_read(name, &error))?;
        let size = source.metadata().map_or(0, |metadata| metadata.len());
        let target = new_file(scratch, output, mode).map_err(could_not_start)?;
        decompress(source, target, &mut |read| {
            progress(percent(read, size));
            !self.interrupted()
        })
        .map_err(|failed| {
            let reason = match failed {
                Failed::Stopped => return self.interruption(),
                Failed::Read(error) => return could_not_read(name, &error),
                Failed::Write(error) => return could_not_write(&error),
                Failed::Unsupported => "archive.unsupported",
                Failed::Incomplete => "archive.incomplete",
                Failed::Damaged => "archive.damaged",
            };
            let heading = ui::format_presented(
                "Could not extract {name}.",
                &[("name", name)],
                "File operation failed",
                name.to_owned(),
            );
            ui::combine(heading, ui::owned(reason, &[]).into())
        })
    }

    /// Compress a file an earlier stage made into the new file `output` of the workspace.
    pub(super) fn compress_zstandard(
        &mut self,
        made: Items<'_>,
        output: &Path,
        scratch: &Scratch,
        progress: &mut crate::Progress<'_>,
    ) -> Result<(), ui::Presented> {
        self.check()?;
        let Items::Made(made) = made else {
            unreachable!("only a finished tar is compressed this way")
        };
        let inside = made
            .strip_prefix(&scratch.path)
            .expect("only paths in the workspace are read");
        let source: File = rustix::fs::openat2(
            &scratch.directory,
            inside,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
            rustix::fs::ResolveFlags::BENEATH | rustix::fs::ResolveFlags::NO_SYMLINKS,
        )
        .map_err(|error| could_not_start(error.into()))?
        .into();
        let size = source.metadata().map_err(could_not_start)?.len();
        let target = new_file(scratch, output, 0o666).map_err(could_not_start)?;
        compress_into(source, target, &mut |read| {
            progress(percent(read, size));
            !self.interrupted()
        })
        .map_err(|failed| match failed {
            Failed::Stopped => self.interruption(),
            Failed::Read(error) | Failed::Write(error) => could_not_write(&error),
            Failed::Unsupported | Failed::Incomplete | Failed::Damaged => {
                unreachable!("compressing reads no compressed file")
            }
        })
    }
}

fn could_not_read(name: &str, error: &std::io::Error) -> ui::Presented {
    ui::format_presented(
        "Could not read {name}: {error}",
        &[("name", name), ("error", &error.to_string())],
        "File operation failed",
        format!("{name}\n{error}"),
    )
}

fn could_not_write(error: &std::io::Error) -> ui::Presented {
    if error.kind() == std::io::ErrorKind::StorageFull {
        return space_reserve::not_enough_space();
    }
    ui::format_presented(
        "Could not prepare archive workspace: {error}",
        &[("error", &error.to_string())],
        "File operation failed",
        error.to_string(),
    )
}

/// Every frame of `source`, one after the other: parallel compressors write many, and some put
/// frames between them that hold nothing. `go_on` hears how much of the source was read.
fn decompress(
    source: impl Read,
    mut target: impl Write,
    go_on: &mut dyn FnMut(u64) -> bool,
) -> Result<(), Failed> {
    let mut source = BufReader::with_capacity(
        CHUNK,
        Counted {
            inner: source,
            read: 0,
        },
    );
    let mut bytes = vec![0; CHUNK];
    let mut frames = 0;
    loop {
        if !go_on(source.get_ref().read) {
            return Err(Failed::Stopped);
        }
        if std::io::BufRead::fill_buf(&mut source)
            .map_err(Failed::Read)?
            .is_empty()
        {
            // A file without a single frame is no Zstandard file at all.
            return if frames == 0 {
                Err(Failed::Incomplete)
            } else {
                Ok(())
            };
        }
        frames += 1;
        let mut frame = match StreamingDecoder::new(&mut source) {
            Ok(frame) => frame,
            Err(FrameDecoderError::ReadFrameHeaderError(ReadFrameHeaderError::SkipFrame {
                length,
                ..
            })) => {
                let length = u64::from(length);
                let skipped =
                    std::io::copy(&mut source.by_ref().take(length), &mut std::io::sink())
                        .map_err(Failed::Read)?;
                if skipped < length {
                    return Err(Failed::Incomplete);
                }
                continue;
            }
            Err(error) => return Err(decoding(&error)),
        };
        loop {
            let count = match frame.read(&mut bytes) {
                Ok(count) => count,
                Err(error) => return Err(reading(&error)),
            };
            if count == 0 {
                break;
            }
            target.write_all(&bytes[..count]).map_err(Failed::Write)?;
            if !go_on(frame.get_ref().get_ref().read) {
                return Err(Failed::Stopped);
            }
        }
        let stated = frame.decoder.get_checksum_from_data();
        if stated.is_some() && stated != frame.decoder.get_calculated_checksum() {
            return Err(Failed::Damaged);
        }
    }
}

/// The encoder knows no failing source or target, so each side keeps its own failure, and the
/// source ends where either one failed or Stop was pressed.
struct Ends<'a, R> {
    source: Counted<R>,
    failed: &'a std::cell::RefCell<Option<Failed>>,
    go_on: &'a mut dyn FnMut(u64) -> bool,
}

impl<R: Read> Read for Ends<'_, R> {
    fn read(&mut self, into: &mut [u8]) -> std::io::Result<usize> {
        if self.failed.borrow().is_some() {
            return Ok(0);
        }
        if !(self.go_on)(self.source.read) {
            *self.failed.borrow_mut() = Some(Failed::Stopped);
            return Ok(0);
        }
        loop {
            match self.source.read(into) {
                Ok(count) => return Ok(count),
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                Err(error) => {
                    *self.failed.borrow_mut() = Some(Failed::Read(error));
                    return Ok(0);
                }
            }
        }
    }
}

struct Kept<'a, W> {
    target: W,
    failed: &'a std::cell::RefCell<Option<Failed>>,
}

impl<W: Write> Write for Kept<'_, W> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if self.failed.borrow().is_none() {
            if let Err(error) = self.target.write_all(bytes) {
                *self.failed.borrow_mut() = Some(Failed::Write(error));
            }
        }
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn compress_into(
    source: impl Read,
    target: impl Write,
    go_on: &mut dyn FnMut(u64) -> bool,
) -> Result<(), Failed> {
    let failed = std::cell::RefCell::new(None);
    compress(
        Ends {
            source: Counted {
                inner: source,
                read: 0,
            },
            failed: &failed,
            go_on,
        },
        Kept {
            target,
            failed: &failed,
        },
        CompressionLevel::Fastest,
    );
    failed.into_inner().map_or(Ok(()), Err)
}

#[cfg(test)]
#[path = "zstandard_tests.rs"]
mod tests;
