//! Worker-side streaming directory enumeration.

use super::{
    follow, measured, unread, DirectoryReader, Entry, Facts, Kind, LinkPolicy, LocalReader,
    Observed,
};
use std::{io, path::Path};

/// Only a complete scan may be published as a finished directory snapshot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScanOutcome {
    Complete,
    Cancelled,
}

/// Streams entries on the worker without buffering so a bounded consumer can apply backpressure;
/// cancellation is cooperative across syscalls and owners must discard partial builds on error or
/// cancel.
/// Links are followed, vanished names dropped, stat errors kept as Unreadable, and
/// directory/consumer errors (including Interrupted) returned verbatim.
pub fn scan_observed(
    directory: &Path,
    cancelled: &mut dyn FnMut() -> bool,
    emit: &mut dyn FnMut(Entry) -> io::Result<()>,
) -> io::Result<ScanOutcome> {
    scan_with_reader(
        &mut LocalReader,
        directory,
        LinkPolicy::Follow,
        cancelled,
        emit,
    )
}

/// Strict streaming: a name the directory could not hand over fails the scan.
pub(super) fn scan_with_reader(
    reader: &mut dyn DirectoryReader,
    directory: &Path,
    links: LinkPolicy,
    cancelled: &mut dyn FnMut() -> bool,
    emit: &mut dyn FnMut(Entry) -> io::Result<()>,
) -> io::Result<ScanOutcome> {
    observe_with(reader, directory, links, cancelled, &mut |entry| {
        emit(entry?)
    })
}

/// Directory-open errors return directly, while iterator errors pass to the callback so detailed
/// listings can retain coverage problems and continue whereas strict streaming aborts immediately.
pub(super) fn observe_with(
    reader: &mut dyn DirectoryReader,
    directory: &Path,
    links: LinkPolicy,
    cancelled: &mut dyn FnMut() -> bool,
    emit: &mut dyn FnMut(io::Result<Entry>) -> io::Result<()>,
) -> io::Result<ScanOutcome> {
    if cancelled() {
        return Ok(ScanOutcome::Cancelled);
    }
    let mut names = reader.names(directory)?;
    loop {
        if cancelled() {
            return Ok(ScanOutcome::Cancelled);
        }
        let name = names.next();
        if cancelled() {
            return Ok(ScanOutcome::Cancelled);
        }
        let Some(name) = name else {
            return Ok(ScanOutcome::Complete);
        };
        let name = match name {
            Ok(name) => name,
            Err(error) => {
                emit(Err(error))?;
                continue;
            }
        };
        let path = directory.join(&name);
        let name = name.to_string_lossy().into_owned();
        if cancelled() {
            return Ok(ScanOutcome::Cancelled);
        }
        let own = reader.lstat(&path);
        if cancelled() {
            return Ok(ScanOutcome::Cancelled);
        }
        let entry = match own {
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => unread(path, name, false, Facts::Unreadable(error.to_string())),
            Ok(own) if !own.link => measured(path, name, false, &own),
            Ok(own) => match links {
                LinkPolicy::Own => measured(
                    path,
                    name,
                    true,
                    &Observed {
                        kind: Kind::Other,
                        ..own
                    },
                ),
                LinkPolicy::Defer => unread(path, name, true, Facts::Pending),
                LinkPolicy::Follow => {
                    if cancelled() {
                        return Ok(ScanOutcome::Cancelled);
                    }
                    follow(reader, path, name)
                }
            },
        };
        if cancelled() {
            return Ok(ScanOutcome::Cancelled);
        }
        emit(Ok(entry))?;
    }
}

#[cfg(test)]
#[path = "listing_entry_tests.rs"]
mod tests;
