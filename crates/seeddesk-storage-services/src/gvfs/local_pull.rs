//! Native pull completion precedes a bounded local copy to the retained sink.
use super::*;
use std::{ffi::CStr, fs::File, io, os::unix::fs::FileExt};

pub const COPY_BUFFER: usize = 64 * 1024;
pub const COPY_FLAGS: i32 = 0;
pub struct Outcome {
    pub bytes: u64,
    pub total: Option<u64>,
    pub failure: Option<Failure>,
}
pub struct NativeOutcome {
    pub total: Option<u64>,
    pub failure: Option<Failure>,
}
fn cancelled() -> Failure {
    Failure::new(
        FailureKind::Cancelled,
        "The operation was cancelled; partial local output was kept.",
    )
}
fn incomplete() -> Failure {
    Failure::new(
        FailureKind::Io,
        "The native pull did not deliver a complete local file. Partial local output was kept.",
    )
}

pub fn pull(
    root: &staging::Root,
    sink: &File,
    expected: Option<u64>,
    backend: impl FnOnce(&CStr) -> NativeOutcome,
    mut is_cancelled: impl FnMut() -> bool,
    mut progress: impl FnMut(u64, Option<u64>),
) -> Outcome {
    let mut outcome = Outcome {
        bytes: 0,
        total: expected,
        failure: None,
    };
    let operation = (|| -> Result<(), Failure> {
        let metadata = sink.metadata().map_err(staging::local_error)?;
        if !metadata.is_file() || metadata.len() != 0 {
            return Err(incomplete());
        }
        if is_cancelled() {
            return Err(cancelled());
        }
        let mut stage = root.stage()?;
        let destination = stage.destination()?;
        // Download progress remains private. Only writes below can advance
        // Import.bytes, so abrupt worker death cannot publish stage-only bytes.
        let native = backend(&destination);
        outcome.total = expected.or(native.total);
        outcome.failure = native.failure;
        let file = stage.open(sink)?;
        let length = file.metadata().map_err(staging::local_error)?.len();
        // Salvage is finite even on native failure. Never chase a growing file
        // or copy more than the source's positively reported length.
        if expected.is_some_and(|size| length > size) {
            return Err(incomplete());
        }
        if outcome.failure.is_none() && expected.is_some_and(|size| length != size) {
            outcome.failure = Some(incomplete());
        }
        let mut buffer = [0u8; COPY_BUFFER];
        while outcome.bytes < length {
            if is_cancelled() {
                return Err(cancelled());
            }
            let wanted = usize::try_from((length - outcome.bytes).min(COPY_BUFFER as u64)).unwrap();
            let count = match file.read_at(&mut buffer[..wanted], outcome.bytes) {
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                result => result.map_err(staging::local_error)?,
            };
            if count == 0 {
                return Err(incomplete());
            }
            let mut offset = 0;
            while offset < count {
                if is_cancelled() {
                    return Err(cancelled());
                }
                let written = match sink.write_at(&buffer[offset..count], outcome.bytes) {
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    result => result.map_err(staging::local_error)?,
                };
                if written == 0 {
                    return Err(staging::local_error(io::ErrorKind::WriteZero.into()));
                }
                offset += written;
                outcome.bytes += written as u64;
                progress(outcome.bytes, outcome.total);
            }
        }
        if is_cancelled() {
            return Err(cancelled());
        }
        if file.metadata().map_err(staging::local_error)?.len() != length
            || sink.metadata().map_err(staging::local_error)?.len() != outcome.bytes
        {
            return Err(incomplete());
        }
        Ok(())
    })();
    if outcome.failure.is_none() {
        outcome.failure = operation.err();
    }
    outcome
}
