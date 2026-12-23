//! Uses native share write rather than the bridge path because WebDAV uploads on close and the
//! bridge cannot report close failures.
use crate::gvfs_protocol as wire;
use crate::presented::Presented;
use std::fs::File;
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

const CHUNK: usize = 64 * 1024;
/// GIO's G_IO_ERROR codes the person can act on.
const EXISTS: i32 = 2;
const NOT_EMPTY: i32 = 5;
const NO_SPACE: i32 = 12;
const PERMISSION_DENIED: i32 = 14;
const READ_ONLY: i32 = 21;

/// How a native change ended, in words for the person.
#[derive(Debug)]
pub enum Refused {
    Exists,
    Other(String),
}

pub fn explain(failure: &wire::Failure) -> Refused {
    let code = failure
        .native
        .as_ref()
        .filter(|native| native.domain == "g-io-error-quark")
        .map(|native| native.code);
    Refused::Other(match code {
        Some(EXISTS) => return Refused::Exists,
        Some(NO_SPACE) => "The network share is full.".into(),
        Some(PERMISSION_DENIED | READ_ONLY) => {
            "The network share does not allow changes in this folder.".into()
        }
        Some(NOT_EMPTY) => "The folder on the network share is not empty.".into(),
        _ if failure.kind == wire::FailureKind::Cancelled => "Copy cancelled.".into(),
        _ => failure.message.clone(),
    })
}

fn refused(refused: Refused, name: &str) -> String {
    match refused {
        Refused::Exists => format!("Something on the network share is already called {name}."),
        Refused::Other(text) => text,
    }
}

pub fn change(object: wire::ObjectRef, change: wire::Change) -> Result<(), Refused> {
    let reply = wire::change(
        &wire::Request::Change { object, change },
        &wire::FRAME_CLOCK,
    )
    .map_err(|error| Refused::Other(format!("The network share could not be reached: {error}")))?;
    match reply.failure {
        None => Ok(()),
        Some(failure) => Err(explain(&failure)),
    }
}

fn child(object: &wire::ObjectRef, name: &str) -> Result<wire::ObjectRef, String> {
    let relative_path = if object.relative_path.is_empty() {
        name.to_owned()
    } else {
        format!("{}/{name}", object.relative_path)
    };
    let child = wire::ObjectRef {
        mount: object.mount.clone(),
        relative_path,
    };
    child
        .validate()
        .map_err(|_| format!("{name} cannot be named like that on a network share."))?;
    Ok(child)
}

fn temporary_name() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let next = NEXT.fetch_add(1, Ordering::Relaxed);
    format!(".seeddesk-upload-{}-{next}", std::process::id())
}

/// Writes exactly `length` bytes from `source` as the new object `object`.
/// `progress` receives each delivered amount and answers whether to go on.
fn write(
    object: wire::ObjectRef,
    source: &mut impl Read,
    length: u64,
    progress: &mut dyn FnMut(u64) -> bool,
) -> Result<(), Refused> {
    let (reader, writer) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::CLOEXEC)
        .map_err(|error| Refused::Other(format!("The copy could not start: {error}")))?;
    let request = wire::Request::Write { object, length };
    let reply = std::thread::scope(|scope| {
        let call = scope.spawn(move || wire::write(&request, reader, &wire::FRAME_CLOCK));
        let mut writer = File::from(writer);
        let mut buffer = vec![0; CHUNK];
        // A refused or finished write ends the service's end of the pipe; the
        // next write then fails and the reply below says why.
        loop {
            let n = match source.read(&mut buffer) {
                Ok(0) => break,
                Ok(n) => n,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                // Ending early makes the service refuse and remove the file.
                Err(_) => break,
            };
            if writer.write_all(&buffer[..n]).is_err() || !progress(n as u64) {
                break;
            }
        }
        drop(writer);
        call.join()
    });
    let reply = reply
        .map_err(|_| Refused::Other("The copy stopped unexpectedly.".into()))?
        .map_err(|error| {
            Refused::Other(format!("The network share could not be reached: {error}"))
        })?;
    match reply.failure {
        None => Ok(()),
        Some(failure) => Err(explain(&failure)),
    }
}

pub fn upload(
    source: &Path,
    into: &Path,
    destination: &wire::ObjectRef,
    progress: &mut dyn FnMut(u64) -> bool,
) -> Result<PathBuf, Presented> {
    upload_resolved(
        source,
        into,
        destination,
        &mut |_, _, _, _| Ok(Place::Number),
        progress,
    )
    .map(|landed| landed.expect("an upload nobody is asked about leaves nothing out"))
}

/// What to do about the name an uploaded item needs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    /// Nothing is known to have it.
    Free,
    /// Take the first free copy name.
    Number,
    /// Leave the item out.
    Skip,
    /// Put what the folder holds into the one already there.
    Merge,
}

/// Answers for one item going into a folder, given as the share's object and the path it is shown
/// under. The last argument is true when the share itself just refused the name as taken.
pub type Resolve<'a> =
    dyn FnMut(&Path, &wire::ObjectRef, &Path, bool) -> Result<Place, String> + 'a;

/// [`upload`], asking `resolve` about every name that could be taken. `None` when the item was
/// left out.
pub fn upload_resolved(
    source: &Path,
    into: &Path,
    destination: &wire::ObjectRef,
    resolve: &mut Resolve<'_>,
    progress: &mut dyn FnMut(u64) -> bool,
) -> Result<Option<PathBuf>, Presented> {
    let name = source
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| {
            Presented::from(format!(
                "{} cannot be named like that on a network share.",
                source.display()
            ))
        })?
        .to_owned();
    upload_named(source, into, destination, &name, Some(resolve), progress).map_err(Presented::from)
}

fn upload_named(
    source: &Path,
    into: &Path,
    destination: &wire::ObjectRef,
    name: &str,
    mut resolve: Option<&mut Resolve<'_>>,
    progress: &mut dyn FnMut(u64) -> bool,
) -> Result<Option<PathBuf>, String> {
    // Inside a folder this upload made, nothing can be in the way.
    let mut place = match &mut resolve {
        Some(resolve) => resolve(source, destination, into, false)?,
        None => Place::Number,
    };
    if place == Place::Skip {
        return Ok(None);
    }
    let metadata = std::fs::symlink_metadata(source)
        .map_err(|error| format!("{name} could not be read: {error}"))?;
    if metadata.file_type().is_symlink() {
        return Err(format!(
            "{name} is a link. Links cannot be copied to a network share."
        ));
    }
    if metadata.is_dir() {
        let (landed, folder) = loop {
            if place == Place::Merge {
                break (into.join(name), name.to_owned());
            }
            let made = claim(into, name, place, |candidate| {
                change(child(destination, candidate)?, wire::Change::MakeDirectory)
                    .map_err(Claim::from)
            })?;
            match (made, &mut resolve) {
                (Some(made), _) => break made,
                (None, Some(resolve)) => place = resolve(source, destination, into, true)?,
                (None, None) => place = Place::Number,
            }
            if place == Place::Skip {
                return Ok(None);
            }
        };
        let mut entries = std::fs::read_dir(source)
            .map_err(|error| format!("{name} could not be read: {error}"))?
            .map(|entry| entry.map(|entry| entry.path()))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| format!("{name} could not be read: {error}"))?;
        entries.sort();
        let folder = child(destination, &folder)?;
        let mut resolve = resolve.filter(|_| place == Place::Merge);
        for entry in entries {
            let inner = entry
                .file_name()
                .and_then(|name| name.to_str())
                .ok_or_else(|| {
                    format!(
                        "{} cannot be named like that on a network share.",
                        entry.display()
                    )
                })?
                .to_owned();
            let resolve = resolve
                .as_mut()
                .map(|resolve| &mut **resolve as &mut Resolve<'_>);
            upload_named(&entry, &landed, &folder, &inner, resolve, progress)?;
        }
        return Ok(Some(landed));
    }
    if !metadata.is_file() {
        return Err(format!(
            "{name} is not an ordinary file or folder and cannot be copied to a network share."
        ));
    }
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
        .open(source)
        .map_err(|error| format!("{name} could not be read: {error}"))?;
    let length = file
        .metadata()
        .map_err(|error| format!("{name} could not be read: {error}"))?
        .len();
    let temporary = child(destination, &temporary_name())?;
    write(temporary.clone(), &mut file, length, progress).map_err(|why| refused(why, name))?;
    let mut put = || loop {
        let placed = claim(into, name, place, |candidate| {
            change(
                temporary.clone(),
                wire::Change::Move {
                    to: child(destination, candidate)?.relative_path,
                    replace: false,
                },
            )
            .map_err(Claim::from)
        })?;
        match (placed, &mut resolve) {
            (Some((landed, _)), _) => return Ok(Some(landed)),
            (None, Some(resolve)) => place = resolve(source, destination, into, true)?,
            (None, None) => place = Place::Number,
        }
        if place == Place::Skip {
            return Ok(None);
        }
    };
    let placed = put();
    if !matches!(placed, Ok(Some(_))) {
        let _ = change(temporary, wire::Change::Delete);
    }
    placed
}

/// Create the empty file `name` in the share folder `into`, whose share
/// object is `directory`. An existing name is refused, never replaced.
pub fn create_empty(
    into: &Path,
    directory: &wire::ObjectRef,
    name: &str,
) -> Result<PathBuf, Presented> {
    let object = child(directory, name).map_err(Presented::from)?;
    write(object, &mut std::io::empty(), 0, &mut |_| true)
        .map_err(|why| Presented::from(refused(why, name)))?;
    Ok(into.join(name))
}

/// A file at a path inside a writable network share or phone, which SeedDesk
/// saves through the share owner rather than through the bridge path.
pub struct ShareFile {
    object: wire::ObjectRef,
    name: String,
}

impl ShareFile {
    pub fn of(path: &Path) -> Option<Self> {
        if !path.starts_with(crate::network_locations_protocol::SESSION_FILESYSTEMS_DIRECTORY) {
            return None;
        }
        let snapshot = wire::call(&wire::Request::Snapshot, &wire::FRAME_CLOCK)
            .ok()?
            .snapshot;
        let object = crate::share_paths::changeable_roots(&snapshot)
            .iter()
            .find_map(|(root, mount)| crate::share_paths::object_below(root, mount, path))?;
        Some(Self {
            object,
            name: crate::files::display_name(path),
        })
    }

    /// Save `bytes` as this file. The contents are written beside it under a
    /// temporary name and then take its place, so a refused save leaves the
    /// file as it was. Without `replace`, an existing file is never replaced.
    pub fn save(&self, bytes: &[u8], replace: bool) -> Result<(), String> {
        let (parent, _) = self
            .object
            .relative_path
            .rsplit_once('/')
            .unwrap_or(("", self.object.relative_path.as_str()));
        let directory = wire::ObjectRef {
            mount: self.object.mount.clone(),
            relative_path: parent.to_owned(),
        };
        let temporary = child(&directory, &temporary_name())?;
        write(
            temporary.clone(),
            &mut &bytes[..],
            bytes.len() as u64,
            &mut |_| true,
        )
        .map_err(|why| refused(why, &self.name))?;
        change(
            temporary.clone(),
            wire::Change::Move {
                to: self.object.relative_path.clone(),
                replace,
            },
        )
        .map_err(|why| {
            let _ = change(temporary, wire::Change::Delete);
            refused(why, &self.name)
        })
    }
}

enum Claim {
    Taken,
    Failed(String),
}
impl From<Refused> for Claim {
    fn from(refused: Refused) -> Self {
        match refused {
            Refused::Exists => Self::Taken,
            Refused::Other(text) => Self::Failed(text),
        }
    }
}
impl From<String> for Claim {
    fn from(text: String) -> Self {
        Self::Failed(text)
    }
}

/// Try `name` and, where it may be numbered, its copy names until `take` claims one. The share
/// decides each claim, so a name taken meanwhile by someone else is skipped. `None` when only the
/// name itself would do and it is taken.
fn claim(
    into: &Path,
    name: &str,
    place: Place,
    mut take: impl FnMut(&str) -> Result<(), Claim>,
) -> Result<Option<(PathBuf, String)>, String> {
    for candidate in crate::files::free_name_candidates(name) {
        match take(&candidate) {
            Ok(()) => return Ok(Some((into.join(&candidate), candidate))),
            Err(Claim::Taken) if place != Place::Number => return Ok(None),
            Err(Claim::Taken) => continue,
            Err(Claim::Failed(text)) => return Err(text),
        }
    }
    Err(format!(
        "Every name for a copy of {name} is already taken on the network share."
    ))
}

#[cfg(test)]
mod tests;
