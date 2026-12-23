//! Files stage as 0600 `.<name>.seeddesk-partial` (no setuid/setgid), flush, and publish no-replace
//! via rename, link+unlink, or in-place (SSHFS without hard-link extension), cached per operation;
//! folders stay 0700 until populated, and stop/failure deletes only the active partial.
use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use rustix::fs::{AtFlags, Mode, OFlags, RenameFlags};
use rustix::io::Errno;

use super::{
    carry_file_modified, carry_modified, copy_descriptor_path, copy_io_error, copy_memory_error,
    display_name, mode_of, stop_when_asked, too_many_copies, CopyDirectory, CopySource, CopyTarget,
};
use crate::conflict::{publish, Choice, Existing, Failed, Resolver, Side, MAX_COLLISIONS};
use crate::explorer_locale as ui;
use crate::file_bytes::Bytes;
use crate::recovery::Journal;
use crate::stage::Stage;
use crate::transfer::{Report, Step};
use seeddesk_app_services::files::shortened;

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
    /// What [`Self::measure`] found, until the copy of that item takes it.
    measured: HashMap<PathBuf, u64>,
}

impl CopyPlans {
    /// The bytes a copy of `source` writes, kept so that the copy does not
    /// walk it again. `None` when it cannot be looked at, which the copy
    /// itself reports, or when the walk was stopped.
    pub fn measure(&mut self, source: &Path, progress: &mut Report<'_>) -> Option<u64> {
        let opened = CopySource::open(source).ok()?;
        let metadata = opened.metadata().ok()?;
        let bytes = size_of(&opened, &metadata, progress).ok()?;
        self.measured.insert(source.to_owned(), bytes);
        Some(bytes)
    }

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

/// What a top-level file does when its name is taken while it is written.
#[derive(Clone, Copy)]
enum Collision<'a> {
    /// Nothing else writes in the folder it goes to, so this is a failure.
    Fail,
    /// The person is asked, with nothing of it left behind.
    Ask,
    /// It moves on to the next free copy name rather than being written again.
    Next(&'a CopyDirectory, &'a OsStr),
}

impl Collision<'_> {
    fn is_top(self) -> bool {
        !matches!(self, Self::Fail)
    }
}

pub(super) fn copy(
    source: &Path,
    into: &Path,
    progress: &mut Report<'_>,
    plans: &mut CopyPlans,
    identity_of: &mut dyn FnMut(&Path, &fs::Metadata) -> (u64, u64),
    resolver: &mut Resolver<'_>,
    journal: &mut Journal<'_>,
) -> Result<Option<Finished>, ui::Presented> {
    let measured = plans.measured.remove(source);
    let source = CopySource::open(source)?;
    let directory = CopyDirectory::open(into)?;
    let (name, metadata) = super::copy_admission(&source, &directory)?;
    let needed = match measured {
        Some(needed) => needed,
        None => size_of(&source, &metadata, progress)?,
    };
    crate::space_reserve::check_room(directory.file.as_ref(), needed)?;
    // Copied where it stands, the item is never in its own way: it gets a copy's name.
    let beside = source
        .path
        .parent()
        .and_then(|parent| CopyDirectory::open(parent).ok())
        .is_some_and(|parent| {
            let object = |folder: &CopyDirectory| {
                folder
                    .file
                    .metadata()
                    .ok()
                    .map(|found| (found.dev(), found.ino()))
            };
            object(&parent).is_some() && object(&parent) == object(&directory)
        });
    let mut copier = Copier {
        progress,
        plans,
        identity_of,
        metadata_kept: true,
        notes: Vec::new(),
        left: None,
        active: HashSet::new(),
        outputs: HashSet::new(),
        bytes: Bytes::default(),
        resolver,
        journal,
        stage: None,
    };
    let placed = copier
        .place(&source, &metadata, &directory, &name, beside, false)
        .and_then(|placed| match placed {
            Placed::Landed(destination) => Ok(Some(destination)),
            Placed::Skipped => Ok(None),
            Placed::Merge(frame) => {
                let destination = directory.path.join(&name);
                copier.walk(*frame)?;
                Ok(Some(destination))
            }
        });
    match placed {
        Ok(destination) => Ok(destination.map(|destination| Finished {
            destination,
            metadata_kept: copier.metadata_kept,
            notes: copier.notes,
        })),
        Err(reason) => Err(match copier.left {
            Some(left) => ui::contextual(ui::owned("copy.incomplete.detail", &[]), reason)
                .with_raw_prefix(left.display().to_string()),
            None => reason,
        }),
    }
}

/// The bytes a copy of `source` writes: its own length, or every regular
/// file's below a folder. Folders reached twice through a mount are counted
/// once; what cannot be read is left for the copy itself to report.
fn size_of(
    source: &CopySource,
    metadata: &fs::Metadata,
    progress: &mut Report<'_>,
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
            stop_when_asked(progress, Step::Check)?;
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

/// What became of one item that could meet another of its name.
enum Placed {
    Landed(PathBuf),
    Skipped,
    /// Both are folders and what the source holds goes into the one there.
    Merge(Box<Frame>),
}

/// The hidden folder replacements for items of one destination folder are finished in.
struct Staging {
    folder: (u64, u64),
    stage: Stage,
    inside: CopyDirectory,
}

struct Copier<'a, 'r, 'j> {
    progress: &'a mut Report<'a>,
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
    /// The top-level output folders, which the source must never reach.
    outputs: HashSet<(u64, u64)>,
    bytes: Bytes,
    resolver: &'a mut Resolver<'r>,
    journal: &'a mut Journal<'j>,
    stage: Option<Staging>,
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
        /// The folder was there before, so it keeps its own permissions and time, and what goes
        /// into it can meet something of its name.
        merged: bool,
    },
}

impl Copier<'_, '_, '_> {
    /// Copy one item into a folder that was there before, asking wherever its name is taken.
    /// `beside` is an item copied in its own folder.
    fn place(
        &mut self,
        source: &CopySource,
        metadata: &fs::Metadata,
        into: &CopyDirectory,
        name: &OsStr,
        beside: bool,
        more: bool,
    ) -> Result<Placed, ui::Presented> {
        let mut free = beside || !self.resolver.asks();
        for _ in 0..=MAX_COLLISIONS {
            let landed = if free {
                let target = into.unique_target(name)?.ok_or_else(too_many_copies)?;
                self.tree(source, metadata, target, Collision::Next(into, name))
            } else {
                let Some(existing) = Existing::look(&into.file, name).map_err(copy_io_error)?
                else {
                    match self.tree(source, metadata, into.target(name), Collision::Ask) {
                        Err(Failure::Taken) => continue,
                        Err(Failure::Stopped(reason)) => return Err(reason),
                        Ok(destination) => return Ok(self.landed(destination)),
                    }
                };
                let conflict = existing.conflict(
                    self.resolver,
                    Side::of(source.path.clone(), metadata),
                    &source.file,
                    into.path.join(name),
                    more,
                );
                match self.resolver.resolve(&conflict) {
                    None => return Err(ui::owned("Copy cancelled.", &[]).into()),
                    Some(Choice::Skip) => {
                        let left_out = size_of(source, metadata, self.progress)?;
                        stop_when_asked(self.progress, Step::Skipped(left_out))?;
                        return Ok(Placed::Skipped);
                    }
                    Some(Choice::KeepBoth) => {
                        free = true;
                        continue;
                    }
                    Some(Choice::Merge) => {
                        return self
                            .merge(source, metadata, into, name, &existing)
                            .map(|frame| Placed::Merge(Box::new(frame)))
                    }
                    Some(Choice::Replace) => self.replace(source, metadata, into, name, &existing),
                }
            };
            match landed {
                Ok(destination) => return Ok(self.landed(destination)),
                Err(Failure::Taken) => {}
                Err(Failure::Stopped(reason)) => return Err(reason),
            }
        }
        Err(too_many_copies())
    }

    fn landed(&mut self, destination: PathBuf) -> Placed {
        self.journal.landed(&destination);
        Placed::Landed(destination)
    }

    /// Finish the copy in a hidden folder beside its destination, put what stands there in Trash,
    /// and only then give the copy its name.
    fn replace(
        &mut self,
        source: &CopySource,
        metadata: &fs::Metadata,
        into: &CopyDirectory,
        name: &OsStr,
        existing: &Existing<'_>,
    ) -> Result<PathBuf, Failure> {
        let replaced = self.replace_staged(source, metadata, into, name, existing);
        if replaced.is_err() {
            // Whatever was finished of it goes with its folder.
            self.stage = None;
            self.left = None;
        }
        replaced
    }

    fn replace_staged(
        &mut self,
        source: &CopySource,
        metadata: &fs::Metadata,
        into: &CopyDirectory,
        name: &OsStr,
        existing: &Existing<'_>,
    ) -> Result<PathBuf, Failure> {
        let found = into.file.metadata().map_err(copy_io_error)?;
        let folder = (found.dev(), found.ino());
        if self
            .stage
            .as_ref()
            .is_none_or(|staging| staging.folder != folder)
        {
            let stage = Stage::beside(&into.file, &into.path)?;
            let inside = CopyDirectory {
                path: into.path.clone(),
                file: Rc::new(stage.file.try_clone().map_err(copy_io_error)?),
            };
            self.stage = Some(Staging {
                folder,
                stage,
                inside,
            });
        }
        let inside = self.stage.as_ref().expect("just made").inside.clone();
        self.tree(source, metadata, inside.target(name), Collision::Fail)?;
        let held = Existing::look(&inside.file, name)
            .map_err(copy_io_error)?
            .ok_or_else(|| copy_io_error(std::io::ErrorKind::NotFound.into()))?;
        let staging = self.stage.as_ref().expect("still there");
        existing
            .replace(self.journal, &mut || {
                publish(&staging.stage.file, name, held.file(), &into.file, name)
            })
            .map_err(|failed| match failed {
                Failed::Taken => Failure::Taken,
                Failed::Stopped(reason) => Failure::Stopped(reason),
            })?;
        Ok(into.path.join(name))
    }

    /// The frame that copies what `source` holds into the folder already there.
    fn merge(
        &mut self,
        source: &CopySource,
        metadata: &fs::Metadata,
        into: &CopyDirectory,
        name: &OsStr,
        existing: &Existing<'_>,
    ) -> Result<Frame, ui::Presented> {
        let target = existing.object();
        let inside_itself =
            |file: &File| fs::canonicalize(copy_descriptor_path(file)).map_err(copy_io_error);
        if super::contains(
            &inside_itself(&source.file)?,
            &inside_itself(existing.file())?,
        ) {
            return Err(ui::owned("A directory cannot be copied into itself.", &[]).into());
        }
        let identity = self.admit(source, metadata)?;
        self.outputs.insert(target);
        let destination = CopyDirectory {
            path: into.path.join(name),
            file: Rc::new(existing.file().try_clone().map_err(copy_io_error)?),
        };
        let frame = self.children(source.clone(), metadata, destination, identity, true)?;
        self.active.insert(identity);
        Ok(frame)
    }

    fn tree(
        &mut self,
        source: &CopySource,
        metadata: &fs::Metadata,
        target: CopyTarget,
        collision: Collision<'_>,
    ) -> Result<PathBuf, Failure> {
        if !metadata.is_dir() {
            return self.leaf(source, metadata, target, collision);
        }
        let destination = target.path.clone();
        let frame = self.directory(source.clone(), metadata, target, true)?;
        self.walk(frame)?;
        self.left = None;
        Ok(destination)
    }

    fn walk(&mut self, frame: Frame) -> Result<(), ui::Presented> {
        let mut stack = vec![frame];
        while let Some(frame) = stack.pop() {
            match frame {
                Frame::Children {
                    source,
                    destination,
                    mut names,
                    permissions,
                    modified,
                    identity,
                    merged,
                } => {
                    let Some(name) = names.next() else {
                        if !merged {
                            self.finish_directory(&destination, permissions, modified);
                        }
                        self.active.remove(&identity);
                        continue;
                    };
                    stack
                        .try_reserve(2)
                        .map_err(|_| copy_memory_error(&source.path))?;
                    let child = source.child(&name)?;
                    let into = destination.clone();
                    let more = names.len() > 0;
                    stack.push(Frame::Children {
                        source,
                        destination,
                        names,
                        permissions,
                        modified,
                        identity,
                        merged,
                    });
                    if !merged {
                        stack.push(Frame::Enter(child, into.target(&name)));
                        continue;
                    }
                    stop_when_asked(self.progress, Step::Check)?;
                    let metadata = child.metadata()?;
                    let more = more || stack.iter().any(
                        |frame| matches!(frame, Frame::Children { names, .. } if names.len() > 0),
                    );
                    if let Placed::Merge(frame) =
                        self.place(&child, &metadata, &into, &name, false, more)?
                    {
                        stack.push(*frame);
                    }
                }
                Frame::Enter(source, target) => {
                    stop_when_asked(self.progress, Step::Check)?;
                    let metadata = source.metadata()?;
                    let entered = if metadata.is_dir() {
                        self.directory(source, &metadata, target, false)
                            .map(|frame| stack.push(frame))
                    } else {
                        self.leaf(&source, &metadata, target, Collision::Fail)
                            .map(|_| ())
                    };
                    entered.map_err(|failure| match failure {
                        Failure::Taken => errno(Errno::EXIST),
                        Failure::Stopped(reason) => reason,
                    })?;
                }
            }
        }
        Ok(())
    }

    fn leaf(
        &mut self,
        source: &CopySource,
        metadata: &fs::Metadata,
        target: CopyTarget,
        collision: Collision<'_>,
    ) -> Result<PathBuf, Failure> {
        stop_when_asked(self.progress, Step::copying(&source.path))?;
        if metadata.is_symlink() {
            self.link(source, &target, collision.is_top())?;
            Ok(target.path)
        } else if metadata.is_file() {
            self.file(source, metadata, target, collision)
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
        let identity = self.admit(&source, metadata)?;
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
        if top {
            let output = destination.file.metadata().map_err(copy_io_error)?;
            self.outputs.insert((output.dev(), output.ino()));
        }
        Ok(self.children(source, metadata, destination, identity, false)?)
    }

    /// Refuse a folder that is being written to, or that contains itself through a mount, and
    /// answer what it is known by.
    fn admit(
        &mut self,
        source: &CopySource,
        metadata: &fs::Metadata,
    ) -> Result<(u64, u64), ui::Presented> {
        let identity = (self.identity_of)(&source.path, metadata);
        if self.outputs.contains(&identity) {
            return Err(ui::owned("A directory cannot be copied into itself.", &[]).into());
        }
        if self.active.contains(&identity) {
            return Err(ui::format_presented(
                "{name} contains itself through a mount, so it cannot be copied.",
                &[("name", &display_name(&source.path).to_string())],
                "File operation failed",
                display_name(&source.path).to_string(),
            ));
        }
        self.active
            .try_reserve(1)
            .map_err(|_| copy_memory_error(&source.path))?;
        Ok(identity)
    }

    /// The frame that copies everything `source` holds into `destination`.
    fn children(
        &mut self,
        source: CopySource,
        metadata: &fs::Metadata,
        destination: CopyDirectory,
        identity: (u64, u64),
        merged: bool,
    ) -> Result<Frame, ui::Presented> {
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
            stop_when_asked(self.progress, Step::Check)?;
        }
        if merged {
            // Questions about what is inside come in an order the person can follow.
            names.sort();
        }
        Ok(Frame::Children {
            source,
            destination,
            names: names.into_iter(),
            permissions: metadata.permissions(),
            modified: (metadata.mtime(), metadata.mtime_nsec()),
            identity,
            merged,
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
        collision: Collision<'_>,
    ) -> Result<PathBuf, Failure> {
        let device = target.parent.metadata().map_err(copy_io_error)?.dev();
        let mut publish = self.plans.publication(device);
        if publish == Publish::InPlace {
            return self.in_place(source, metadata, target, collision);
        }
        let (partial, output) = create_partial(&target)?;
        let held = Held {
            parent: Rc::clone(&target.parent),
            name: partial,
            path: folder_of(&target.path),
            file: output,
        };
        let written = match self.write(source, metadata, &held.file) {
            Ok(written) => written,
            Err(reason) => {
                self.discard(&held);
                return Err(reason.into());
            }
        };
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
                    let next = match collision {
                        Collision::Next(directory, name) if collisions < MAX_COLLISIONS => {
                            directory.unique_target(name)
                        }
                        Collision::Ask => {
                            self.discard(&held);
                            stop_when_asked(self.progress, Step::Discarded(written))?;
                            return Err(Failure::Taken);
                        }
                        _ => Ok(None),
                    };
                    let next = match next {
                        Ok(next) => next,
                        Err(reason) => {
                            self.discard(&held);
                            return Err(reason.into());
                        }
                    };
                    let Some(next) = next else {
                        self.discard(&held);
                        return Err(if collision.is_top() {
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
                        stop_when_asked(self.progress, Step::Discarded(written))?;
                        return self.in_place(source, metadata, target, collision);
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
        collision: Collision<'_>,
    ) -> Result<PathBuf, Failure> {
        let mut collisions = 0;
        let output = loop {
            match create(target.parent.as_ref(), target.name()) {
                Ok(output) => break output,
                Err(Errno::EXIST) if matches!(collision, Collision::Ask) => {
                    return Err(Failure::Taken)
                }
                Err(Errno::EXIST) if collision.is_top() && collisions < MAX_COLLISIONS => {
                    let Collision::Next(directory, name) = collision else {
                        return Err(errno(Errno::EXIST).into());
                    };
                    let Some(next) = directory.unique_target(name)? else {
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

    /// Write every byte and answer how many, give the file its source's mode and time, and flush
    /// it, which confirms them all. Stop is heard between pieces.
    fn write(
        &mut self,
        source: &CopySource,
        metadata: &fs::Metadata,
        output: &File,
    ) -> Result<u64, ui::Presented> {
        let input = source.reader()?;
        let progress = &mut *self.progress;
        let written = self
            .bytes
            .copy(&input, output, copy_io_error, &mut |count| {
                stop_when_asked(progress, Step::Wrote(count))
            })?;
        // Copies belong to the copier; source privilege bits are not restored.
        let wanted = metadata.mode() & 0o7777 & !0o6000;
        let mut kept = output
            .set_permissions(fs::Permissions::from_mode(wanted))
            .is_ok()
            && output
                .metadata()
                .is_ok_and(|made| made.mode() & 0o7777 == wanted);
        // The last write is done, so the time given now is the one it keeps.
        kept &= carry_file_modified(output, (metadata.mtime(), metadata.mtime_nsec()));
        output.sync_all().map_err(copy_io_error)?;
        self.metadata_kept &= kept;
        Ok(written)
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

#[cfg(test)]
#[path = "copy_stage_tests.rs"]
mod tests;
