//! Files stage as 0600 `.<name>.seeddesk-partial` (no setuid/setgid), flush, and publish no-replace
//! via rename, link+unlink, or in-place (SSHFS without hard-link extension), cached per operation;
//! folders stay 0700 until populated, and stop/failure deletes only the active partial.
use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use rustix::fs::{AtFlags, Mode, OFlags, RenameFlags};
use rustix::io::Errno;

use super::{
    carry_modified, copy_descriptor_path, copy_io_error, copy_memory_error, display_name, mode_of,
    stop_when_asked, too_many_copies, CopyDirectory, CopySource, CopyTarget,
};
use crate::explorer_locale as ui;

/// How many names a finished copy is offered when others keep taking them
/// first. Each refusal is certain to have published nothing.
const MAX_COLLISIONS: usize = 100;

const PARTIAL_SUFFIX: &str = ".seeddesk-partial";

const NAME_MAX: usize = 255;

#[derive(Debug)]
pub struct Finished {
    pub destination: PathBuf,
    /// Whether every entry kept its source's permissions and modification
    /// time. A FAT, exFAT or NTFS drive cannot hold them; the copy is
    /// complete either way.
    pub metadata_kept: bool,
    /// What the person should know about a complete copy: a hidden second
    /// name of a finished file that could not be removed, which they can
    /// delete. Nothing of the copy is missing.
    pub notes: Vec<ui::Presented>,
}

/// How each destination filesystem gives a finished file its name, learnt
/// from its first file and remembered for the rest of one operation. Nothing
/// is remembered between operations: a filesystem can be remounted.
#[derive(Debug, Default)]
pub struct CopyPlans {
    publication: Vec<(u64, Publish)>,
}

impl CopyPlans {
    fn publication(&self, device: u64) -> Publish {
        self.publication
            .iter()
            .find(|(known, _)| *known == device)
            .map_or(Publish::Rename, |(_, publish)| *publish)
    }

    fn learn(&mut self, device: u64, publish: Publish) {
        match self
            .publication
            .iter_mut()
            .find(|(known, _)| *known == device)
        {
            Some((_, known)) => *known = publish,
            None => self.publication.push((device, publish)),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Publish {
    /// `renameat2(RENAME_NOREPLACE)` from the hidden name.
    Rename,
    /// A hard link to the final name, then removing the hidden one.
    Link,
    /// Neither exists: files are written at their final name.
    InPlace,
}

impl Publish {
    /// Whether `error` says this filesystem has no such operation at all,
    /// rather than that this one attempt failed.
    fn unsupported(self, error: Errno) -> bool {
        match self {
            Self::Rename => matches!(error, Errno::INVAL | Errno::NOSYS | Errno::OPNOTSUPP),
            Self::Link => matches!(
                error,
                Errno::PERM | Errno::INVAL | Errno::NOSYS | Errno::OPNOTSUPP
            ),
            Self::InPlace => false,
        }
    }

    fn weaker(self) -> Self {
        match self {
            Self::Rename => Self::Link,
            Self::Link | Self::InPlace => Self::InPlace,
        }
    }
}

enum Failure {
    /// The final name of the top-level entry was taken before anything was
    /// written to it; the next free name is tried.
    Taken,
    Stopped(ui::Presented),
}

impl From<ui::Presented> for Failure {
    fn from(reason: ui::Presented) -> Self {
        Self::Stopped(reason)
    }
}

impl From<crate::regional::OwnedMessage> for Failure {
    fn from(message: crate::regional::OwnedMessage) -> Self {
        Self::Stopped(message.into())
    }
}

fn errno(error: Errno) -> ui::Presented {
    copy_io_error(error.into())
}

/// The top-level entry's folder, and the name it is offered under: a top
/// level file whose name is taken while it is written moves on to the next
/// free name rather than being written again.
type Retry<'a> = Option<(&'a CopyDirectory, &'a OsStr)>;

pub(super) fn copy(
    source: &Path,
    into: &Path,
    progress: &mut dyn FnMut(u64) -> bool,
    plans: &mut CopyPlans,
    identity_of: &mut dyn FnMut(&Path, &fs::Metadata) -> (u64, u64),
) -> Result<Finished, ui::Presented> {
    let source = CopySource::open(source)?;
    let directory = CopyDirectory::open(into)?;
    let (name, metadata) = super::copy_admission(&source, &directory)?;
    let needed = size_of(&source, &metadata, progress)?;
    crate::space_reserve::check_room(directory.file.as_ref(), needed)?;
    let mut copier = Copier {
        progress,
        plans,
        identity_of,
        metadata_kept: true,
        notes: Vec::new(),
        left: None,
        active: HashSet::new(),
        output_root: None,
    };
    for _ in 0..=MAX_COLLISIONS {
        let target = directory.unique_target(&name).ok_or_else(too_many_copies)?;
        match copier.tree(&source, &metadata, target, Some((&directory, &name))) {
            Ok(destination) => {
                return Ok(Finished {
                    destination,
                    metadata_kept: copier.metadata_kept,
                    notes: copier.notes,
                })
            }
            Err(Failure::Taken) => {}
            Err(Failure::Stopped(reason)) => {
                return Err(match copier.left {
                    Some(left) => ui::contextual(ui::owned("copy.incomplete.detail", &[]), reason)
                        .with_raw_prefix(left.display().to_string()),
                    None => reason,
                })
            }
        }
    }
    Err(too_many_copies())
}

/// The bytes a copy of `source` writes: its own length, or every regular
/// file's below a folder. Folders reached twice through a mount are counted
/// once; what cannot be read is left for the copy itself to report.
fn size_of(
    source: &CopySource,
    metadata: &fs::Metadata,
    progress: &mut dyn FnMut(u64) -> bool,
) -> Result<u64, ui::Presented> {
    if !metadata.is_dir() {
        return Ok(if metadata.is_file() {
            metadata.len()
        } else {
            0
        });
    }
    let mut total = 0u64;
    let mut seen = HashSet::new();
    let mut pending = vec![source.clone()];
    while let Some(folder) = pending.pop() {
        let Ok(entries) = fs::read_dir(copy_descriptor_path(&folder.file)) else {
            continue;
        };
        for entry in entries.flatten() {
            stop_when_asked(progress, 0)?;
            let Ok(child) = folder.child(&entry.file_name()) else {
                continue;
            };
            let Ok(found) = child.metadata() else {
                continue;
            };
            if found.is_file() {
                total = total.saturating_add(found.len());
            } else if found.is_dir() && seen.insert((found.dev(), found.ino())) {
                pending
                    .try_reserve(1)
                    .map_err(|_| copy_memory_error(&folder.path))?;
                pending.push(child);
            }
        }
    }
    Ok(total)
}

struct Copier<'a> {
    progress: &'a mut dyn FnMut(u64) -> bool,
    plans: &'a mut CopyPlans,
    identity_of: &'a mut dyn FnMut(&Path, &fs::Metadata) -> (u64, u64),
    metadata_kept: bool,
    notes: Vec<ui::Presented>,
    /// What an unfinished copy leaves behind: its top-level folder, or a
    /// hidden file that could not be removed again.
    left: Option<PathBuf>,
    /// The source folders being copied, to refuse one that contains itself
    /// through a mount.
    active: HashSet<(u64, u64)>,
    /// The top-level output folder, which the source must never reach.
    output_root: Option<(u64, u64)>,
}

enum Frame {
    Enter(CopySource, CopyTarget),
    Children {
        source: CopySource,
        destination: CopyDirectory,
        names: std::vec::IntoIter<OsString>,
        permissions: fs::Permissions,
        modified: (i64, i64),
        identity: (u64, u64),
    },
}

impl Copier<'_> {
    fn tree(
        &mut self,
        source: &CopySource,
        metadata: &fs::Metadata,
        target: CopyTarget,
        retry: Retry<'_>,
    ) -> Result<PathBuf, Failure> {
        if !metadata.is_dir() {
            return self.leaf(source, metadata, target, retry);
        }
        let destination = target.path.clone();
        let mut stack = Vec::new();
        stack.push(self.directory(source.clone(), metadata, target, true)?);
        while let Some(frame) = stack.pop() {
            match frame {
                Frame::Children {
                    source,
                    destination,
                    mut names,
                    permissions,
                    modified,
                    identity,
                } => {
                    let Some(name) = names.next() else {
                        self.finish_directory(&destination, permissions, modified);
                        self.active.remove(&identity);
                        continue;
                    };
                    stack
                        .try_reserve(2)
                        .map_err(|_| copy_memory_error(&source.path))?;
                    let child = source.child(&name)?;
                    let target = destination.target(&name);
                    stack.push(Frame::Children {
                        source,
                        destination,
                        names,
                        permissions,
                        modified,
                        identity,
                    });
                    stack.push(Frame::Enter(child, target));
                }
                Frame::Enter(source, target) => {
                    stop_when_asked(self.progress, 0)?;
                    let metadata = source.metadata()?;
                    if metadata.is_dir() {
                        stack.push(self.directory(source, &metadata, target, false)?);
                    } else {
                        self.leaf(&source, &metadata, target, None)?;
                    }
                }
            }
        }
        self.left = None;
        Ok(destination)
    }

    fn leaf(
        &mut self,
        source: &CopySource,
        metadata: &fs::Metadata,
        target: CopyTarget,
        retry: Retry<'_>,
    ) -> Result<PathBuf, Failure> {
        if metadata.is_symlink() {
            self.link(source, &target, retry.is_some())?;
            Ok(target.path)
        } else if metadata.is_file() {
            self.file(source, metadata, target, retry)
        } else {
            Err(ui::owned(
                "Only regular files, directories, and symbolic links can be copied.",
                &[],
            )
            .into())
        }
    }

    fn link(&mut self, source: &CopySource, target: &CopyTarget, top: bool) -> Result<(), Failure> {
        let link = source.link_target()?;
        match rustix::fs::symlinkat(&link, target.parent.as_ref(), target.name()) {
            Ok(()) => Ok(()),
            Err(Errno::EXIST) if top => Err(Failure::Taken),
            Err(error) => Err(ui::format_presented(
                "Could not copy the link {name}: {error}",
                &[
                    ("name", &display_name(&source.path).to_string()),
                    ("error", &error.to_string()),
                ],
                "File operation failed",
                format!("{}\n{}", display_name(&source.path), error),
            )
            .into()),
        }
    }

    /// Make a folder at its final name, owner-only until it is complete,
    /// and answer the frame that copies what is inside it.
    fn directory(
        &mut self,
        source: CopySource,
        metadata: &fs::Metadata,
        target: CopyTarget,
        top: bool,
    ) -> Result<Frame, Failure> {
        let identity = (self.identity_of)(&source.path, metadata);
        if self.output_root == Some(identity) {
            return Err(ui::owned("A directory cannot be copied into itself.", &[]).into());
        }
        if self.active.contains(&identity) {
            return Err(ui::format_presented(
                "{name} contains itself through a mount, so it cannot be copied.",
                &[("name", &display_name(&source.path).to_string())],
                "File operation failed",
                display_name(&source.path).to_string(),
            )
            .into());
        }
        self.active
            .try_reserve(1)
            .map_err(|_| copy_memory_error(&source.path))?;
        match rustix::fs::mkdirat(
            target.parent.as_ref(),
            target.name(),
            Mode::from_raw_mode(0o700),
        ) {
            Ok(()) => {}
            Err(Errno::EXIST) if top => return Err(Failure::Taken),
            Err(error) => {
                return Err(ui::format_presented(
                    "Could not create {name}: {error}",
                    &[
                        ("name", &display_name(&target.path).to_string()),
                        ("error", &error.to_string()),
                    ],
                    "File operation failed",
                    format!("{}\n{}", display_name(&target.path), error),
                )
                .into())
            }
        }
        if top {
            self.left = Some(target.path.clone());
        }
        self.active.insert(identity);
        let destination = target.open_directory()?;
        if self.output_root.is_none() {
            let output = destination.file.metadata().map_err(copy_io_error)?;
            self.output_root = Some((output.dev(), output.ino()));
        }
        let reading_failed = |error: std::io::Error| {
            ui::format_presented(
                "Could not read {name}: {error}",
                &[
                    ("name", &display_name(&source.path).to_string()),
                    ("error", &error.to_string()),
                ],
                "File operation failed",
                format!("{}\n{}", display_name(&source.path), error),
            )
        };
        let mut names = Vec::new();
        for entry in fs::read_dir(copy_descriptor_path(&source.file)).map_err(reading_failed)? {
            let entry = entry.map_err(reading_failed)?;
            names
                .try_reserve(1)
                .map_err(|_| copy_memory_error(&source.path))?;
            names.push(entry.file_name());
            stop_when_asked(self.progress, 0)?;
        }
        Ok(Frame::Children {
            source,
            destination,
            names: names.into_iter(),
            permissions: metadata.permissions(),
            modified: (metadata.mtime(), metadata.mtime_nsec()),
            identity,
        })
    }

    /// Set directory mtime after all children are created so it is not clobbered; chmod afterwards
    /// preserves mtime.
    fn finish_directory(
        &mut self,
        destination: &CopyDirectory,
        permissions: fs::Permissions,
        modified: (i64, i64),
    ) {
        let place = copy_descriptor_path(&destination.file);
        let wanted = permissions.mode() & 0o7777;
        let kept = carry_modified(&place, modified)
            & (fs::set_permissions(&place, permissions).is_ok() && mode_of(&place) == Some(wanted));
        self.metadata_kept &= kept;
    }

    fn file(
        &mut self,
        source: &CopySource,
        metadata: &fs::Metadata,
        mut target: CopyTarget,
        retry: Retry<'_>,
    ) -> Result<PathBuf, Failure> {
        let device = target.parent.metadata().map_err(copy_io_error)?.dev();
        let mut publish = self.plans.publication(device);
        if publish == Publish::InPlace {
            return self.in_place(source, metadata, target, retry);
        }
        let (partial, output) = create_partial(&target)?;
        let held = Held {
            parent: Rc::clone(&target.parent),
            name: partial,
            path: folder_of(&target.path),
            file: output,
        };
        if let Err(reason) = self.write(source, metadata, &held.file) {
            self.discard(&held);
            return Err(reason.into());
        }
        let mut collisions = 0;
        loop {
            // Only these two reach here: an in-place file has no hidden name.
            let published = if publish == Publish::Link {
                rustix::fs::linkat(
                    held.parent.as_ref(),
                    &held.name,
                    target.parent.as_ref(),
                    target.name(),
                    AtFlags::empty(),
                )
            } else {
                rustix::fs::renameat_with(
                    held.parent.as_ref(),
                    &held.name,
                    target.parent.as_ref(),
                    target.name(),
                    RenameFlags::NOREPLACE,
                )
            };
            match published {
                Ok(()) => {
                    if publish == Publish::Link {
                        self.drop_second_name(&held);
                    }
                    self.plans.learn(device, publish);
                    return Ok(target.path);
                }
                // Something took the name meanwhile. Nothing was published,
                // so the finished copy is offered the next name without
                // writing it again.
                Err(Errno::EXIST) => {
                    let next = retry
                        .filter(|_| collisions < MAX_COLLISIONS)
                        .and_then(|(directory, name)| directory.unique_target(name));
                    let Some(next) = next else {
                        self.discard(&held);
                        return Err(if retry.is_some() {
                            too_many_copies().into()
                        } else {
                            errno(Errno::EXIST).into()
                        });
                    };
                    collisions += 1;
                    target = next;
                }
                Err(error) if publish.unsupported(error) => {
                    publish = publish.weaker();
                    self.plans.learn(device, publish);
                    if publish == Publish::InPlace {
                        self.discard(&held);
                        return self.in_place(source, metadata, target, retry);
                    }
                }
                Err(error) => {
                    self.discard(&held);
                    return Err(errno(error).into());
                }
            }
        }
    }

    fn in_place(
        &mut self,
        source: &CopySource,
        metadata: &fs::Metadata,
        mut target: CopyTarget,
        retry: Retry<'_>,
    ) -> Result<PathBuf, Failure> {
        let mut collisions = 0;
        let output = loop {
            match create(target.parent.as_ref(), target.name()) {
                Ok(output) => break output,
                Err(Errno::EXIST) if retry.is_some() && collisions < MAX_COLLISIONS => {
                    let Some(next) =
                        retry.and_then(|(directory, name)| directory.unique_target(name))
                    else {
                        return Err(too_many_copies().into());
                    };
                    collisions += 1;
                    target = next;
                }
                Err(error) => return Err(errno(error).into()),
            }
        };
        let held = Held {
            parent: Rc::clone(&target.parent),
            name: target.name().to_owned(),
            path: folder_of(&target.path),
            file: output,
        };
        if let Err(reason) = self.write(source, metadata, &held.file) {
            self.discard(&held);
            return Err(reason.into());
        }
        Ok(target.path)
    }

    /// Write every byte, give the file its source's mode and time, and flush
    /// it, which confirms them all. Stop is heard between chunks.
    fn write(
        &mut self,
        source: &CopySource,
        metadata: &fs::Metadata,
        output: &File,
    ) -> Result<(), ui::Presented> {
        let mut input = source.reader()?;
        let mut output_writer = output;
        let mut buffer = vec![0; 64 * 1024];
        loop {
            let count = input.read(&mut buffer).map_err(copy_io_error)?;
            if count == 0 {
                break;
            }
            output_writer
                .write_all(&buffer[..count])
                .map_err(copy_io_error)?;
            stop_when_asked(self.progress, count as u64)?;
        }
        let place = copy_descriptor_path(output);
        // Copies belong to the copier; source privilege bits are not restored.
        let wanted = metadata.mode() & 0o7777 & !0o6000;
        let mut kept = output
            .set_permissions(fs::Permissions::from_mode(wanted))
            .is_ok()
            && mode_of(&place) == Some(wanted);
        // The last write is done, so the time given now is the one it keeps.
        kept &= carry_modified(&place, (metadata.mtime(), metadata.mtime_nsec()));
        output.sync_all().map_err(copy_io_error)?;
        self.metadata_kept &= kept;
        Ok(())
    }

    /// Retry unlinking the hard-linked partial name once; if it remains, it is only a second name
    /// of the complete file, so report via `notes` for user cleanup rather than failing.
    fn drop_second_name(&mut self, held: &Held) {
        let unlink = || rustix::fs::unlinkat(held.parent.as_ref(), &held.name, AtFlags::empty());
        if let Err(error) = unlink().or_else(|_| unlink()) {
            self.notes.push(
                ui::contextual(ui::owned("copy.second_name.detail", &[]), errno(error))
                    .with_raw_prefix(held.path.join(&held.name).display().to_string()),
            );
        }
    }

    /// Remove an unfinished file this copy made, only while its name still
    /// leads to that very file. One that stays is named in the report.
    fn discard(&mut self, held: &Held) {
        let ours = held.file.metadata().ok().map(|own| (own.dev(), own.ino()));
        let named = rustix::fs::statat(held.parent.as_ref(), &held.name, AtFlags::SYMLINK_NOFOLLOW)
            .ok()
            .map(|named| (named.st_dev, named.st_ino));
        let removed = ours.is_some()
            && ours == named
            && rustix::fs::unlinkat(held.parent.as_ref(), &held.name, AtFlags::empty()).is_ok();
        if !removed && self.left.is_none() {
            self.left = Some(held.path.join(&held.name));
        }
    }
}

fn folder_of(path: &Path) -> PathBuf {
    path.parent().map(Path::to_path_buf).unwrap_or_default()
}

struct Held {
    parent: Rc<File>,
    name: OsString,
    /// The folder holding it, as the person sees it.
    path: PathBuf,
    file: File,
}

/// Create `name` owner-only, never opening anything already there.
fn create(parent: &File, name: &OsStr) -> Result<File, Errno> {
    rustix::fs::openat(
        parent,
        name,
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::from_raw_mode(0o600),
    )
    .map(File::from)
}

/// Create the hidden file a copy of `target` is written to, beside it. A
/// hidden name already in use — another copy of the same name running, or
/// one a crash left — is passed over for a numbered one.
fn create_partial(target: &CopyTarget) -> Result<(OsString, File), ui::Presented> {
    let name = target.name().as_bytes();
    for attempt in 0..=MAX_COLLISIONS {
        let number = if attempt == 0 {
            String::new()
        } else {
            format!(".{attempt}")
        };
        let room = NAME_MAX - 1 - PARTIAL_SUFFIX.len() - number.len();
        let mut partial = Vec::with_capacity(NAME_MAX);
        partial.push(b'.');
        partial.extend_from_slice(shortened(name, room));
        partial.extend_from_slice(number.as_bytes());
        partial.extend_from_slice(PARTIAL_SUFFIX.as_bytes());
        let partial = OsString::from_vec(partial);
        match create(target.parent.as_ref(), &partial) {
            Ok(file) => return Ok((partial, file)),
            Err(Errno::EXIST) => {}
            Err(error) => return Err(errno(error)),
        }
    }
    Err(too_many_copies())
}

/// At most `room` bytes of `name`, never splitting a character of a name
/// that is valid UTF-8.
fn shortened(name: &[u8], room: usize) -> &[u8] {
    if name.len() <= room {
        return name;
    }
    match std::str::from_utf8(name) {
        Ok(text) => {
            let mut end = room;
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            &name[..end]
        }
        Err(_) => &name[..room],
    }
}

#[cfg(test)]
#[path = "copy_stage_tests.rs"]
mod tests;
