//! What a copy, a move or an extraction asks when something already has the name it needs, and
//! how the answer is carried out. The worker waits for the answer; the window never does.
//!
//! Nothing is ever replaced in place: what stands there goes to its own volume's Trash first, and
//! the new item then takes the free name with a rename that replaces nothing.

use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;

use rustix::fs::{openat, Mode, OFlags};
use rustix::io::Errno;

use crate::explorer_locale::{self as ui, Presented};
use crate::recovery::{Journal, Record};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operation {
    Copy,
    Move,
    Extract,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    File,
    Directory,
    Link,
    Other,
}

impl Kind {
    pub fn of(metadata: &fs::Metadata) -> Self {
        if metadata.is_symlink() {
            Self::Link
        } else if metadata.is_dir() {
            Self::Directory
        } else if metadata.is_file() {
            Self::File
        } else {
            Self::Other
        }
    }
}

/// One of the two items that want the same name, as the question shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Side {
    pub path: PathBuf,
    pub kind: Kind,
    /// Nothing for a folder, whose size nobody has counted.
    pub size: Option<u64>,
    pub modified: Option<i64>,
}

impl Side {
    pub fn of(path: PathBuf, metadata: &fs::Metadata) -> Self {
        let kind = Kind::of(metadata);
        Self {
            path,
            kind,
            size: (kind == Kind::File).then_some(metadata.len()),
            modified: Some(metadata.mtime()),
        }
    }
}

/// Whether what stands at the destination can make room, and why not.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Replacement {
    /// It can go to the Trash of its own volume.
    ToTrash,
    /// Its storage keeps no Trash, so replacing it would lose it.
    NoTrash,
    /// The item being copied or moved lies inside it.
    HoldsSource,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Conflict {
    pub operation: Operation,
    pub source: Side,
    pub existing: Side,
    /// Both are real folders, never links, and what one holds can go into the other.
    pub can_merge: bool,
    pub replacement: Replacement,
    /// Whether more of the operation follows, which an answer could be kept for.
    pub more: bool,
}

impl Conflict {
    pub fn trash_available_for_replace(&self) -> bool {
        self.replacement == Replacement::ToTrash
    }

    pub fn allows(&self, choice: Choice) -> bool {
        match choice {
            Choice::Skip | Choice::KeepBoth => true,
            Choice::Replace => self.trash_available_for_replace(),
            Choice::Merge => self.can_merge,
        }
    }

    /// Conflicts one kept answer is for. An answer about two folders says nothing about the files
    /// in them, and one about two files nothing about a folder in the way of a file.
    fn class(&self) -> usize {
        match (
            self.source.kind == Kind::Directory,
            self.existing.kind == Kind::Directory,
        ) {
            (true, true) => 0,
            (false, false) => 1,
            _ => 2,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Choice {
    Skip,
    KeepBoth,
    Replace,
    Merge,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Answer {
    pub choice: Choice,
    /// Kept for every later conflict of the same kind in this operation.
    pub all: bool,
}

/// Puts one question and waits for its answer; `None` stops the whole operation.
pub type Ask<'a> = dyn FnMut(&Conflict) -> Option<Answer> + 'a;

/// The answers of one operation.
pub struct Resolver<'a> {
    pub operation: Operation,
    ask: Option<&'a mut Ask<'a>>,
    kept: [Option<Choice>; 3],
    /// More chosen items follow the one under way.
    pub more: bool,
    /// How many items were left out.
    pub skipped: usize,
}

impl<'a> Resolver<'a> {
    pub fn new(operation: Operation, ask: &'a mut Ask<'a>) -> Self {
        Self {
            ask: Some(ask),
            ..Self::unasked(operation)
        }
    }

    /// Asks nobody: a taken name is passed over for a free one.
    pub fn unasked(operation: Operation) -> Self {
        Self {
            operation,
            ask: None,
            kept: [None; 3],
            more: false,
            skipped: 0,
        }
    }

    pub fn asks(&self) -> bool {
        self.ask.is_some()
    }

    /// What to do about `conflict`, or `None` to stop. A kept answer that this conflict does not
    /// allow, such as replacing something its storage cannot put in Trash, is asked again.
    pub fn resolve(&mut self, conflict: &Conflict) -> Option<Choice> {
        let class = conflict.class();
        let choice = match self.kept[class].filter(|choice| conflict.allows(*choice)) {
            Some(choice) => choice,
            None => {
                let Some(ask) = self.ask.as_mut() else {
                    return Some(Choice::KeepBoth);
                };
                let answer = ask(conflict)?;
                if !conflict.allows(answer.choice) {
                    // Never offered, so nobody chose it: leave both alone.
                    Choice::Skip
                } else {
                    if answer.all {
                        self.kept[class] = Some(answer.choice);
                    }
                    answer.choice
                }
            }
        };
        self.skipped += usize::from(choice == Choice::Skip);
        Some(choice)
    }
}

/// What has the wanted name, held open so that it and nothing else is what an answer is about.
pub(crate) struct Existing<'a> {
    parent: &'a File,
    name: OsString,
    file: File,
    pub metadata: fs::Metadata,
}

pub(crate) fn descriptor_path(file: &File) -> PathBuf {
    use std::os::fd::AsRawFd;
    // descriptor-path: in-process every caller looks at or changes this process's own held inode
    PathBuf::from(format!("/proc/self/fd/{}", file.as_raw_fd()))
}

/// Where a held folder or item is now.
pub(crate) fn place_of(file: &File) -> Option<PathBuf> {
    fs::read_link(descriptor_path(file)).ok()
}

impl<'a> Existing<'a> {
    /// What `name` in the held folder is, without following a link, or nothing.
    pub fn look(parent: &'a File, name: &OsStr) -> std::io::Result<Option<Self>> {
        let file: File = match openat(
            parent,
            name,
            OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        ) {
            Ok(file) => file.into(),
            Err(Errno::NOENT) => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let metadata = file.metadata()?;
        Ok(Some(Self {
            parent,
            name: name.to_owned(),
            file,
            metadata,
        }))
    }

    pub fn file(&self) -> &File {
        &self.file
    }

    pub fn object(&self) -> (u64, u64) {
        (self.metadata.dev(), self.metadata.ino())
    }

    /// The question about this item and `source`, whose own inode `held` holds.
    pub fn conflict(
        &self,
        resolver: &Resolver<'_>,
        source: Side,
        held: &File,
        shown: PathBuf,
        more: bool,
    ) -> Conflict {
        let existing = Side::of(shown, &self.metadata);
        Conflict {
            operation: resolver.operation,
            can_merge: source.kind == Kind::Directory && existing.kind == Kind::Directory,
            replacement: self.replacement(held),
            more: more || resolver.more,
            source,
            existing,
        }
    }

    fn replacement(&self, source: &File) -> Replacement {
        let Some(place) = place_of(self.parent).map(|parent| parent.join(&self.name)) else {
            return Replacement::NoTrash;
        };
        if self.metadata.is_dir()
            && place_of(source).is_some_and(|source| source.starts_with(&place))
        {
            Replacement::HoldsSource
        } else if crate::trash::takes(&place, self.metadata.dev()) {
            Replacement::ToTrash
        } else {
            Replacement::NoTrash
        }
    }

    /// Whether the name still leads to the very item that was asked about.
    fn unchanged(&self) -> std::io::Result<Option<bool>> {
        Ok(Self::look(self.parent, &self.name)?.map(|now| now.object() == self.object()))
    }

    /// Put this item in its volume's Trash, then `publish` the new one under its name. A failed
    /// publication puts it back.
    pub fn replace(
        &self,
        journal: &mut Journal<'_>,
        publish: &mut dyn FnMut() -> rustix::io::Result<()>,
    ) -> Result<(), Failed> {
        match self.unchanged().map_err(io_failed)? {
            // Somebody took it away meanwhile, so there is nothing to put aside.
            None => {
                return publish().map_err(|error| match error {
                    Errno::EXIST => Failed::Taken,
                    error => io_failed(error.into()),
                })
            }
            Some(false) => return Err(Failed::Taken),
            Some(true) => {}
        }
        journal.reserve();
        let place = place_of(self.parent)
            .map(|parent| parent.join(&self.name))
            .ok_or_else(|| io_failed(std::io::ErrorKind::NotFound.into()))?;
        let item = crate::trash::put_held(
            self.parent,
            &self.name,
            &self.file,
            &place,
            self.metadata.dev(),
        )
        .map_err(Failed::Stopped)?;
        if let Some(problem) = item.problem_source() {
            journal.notes.push(problem);
        }
        let record = self
            .file
            .try_clone()
            .map_err(|error| error.to_string())
            .and_then(|file| {
                let parent = self.parent.try_clone().map_err(|error| error.to_string())?;
                Record::displaced(place.clone(), parent, file, item.clone())
            });
        match publish() {
            Ok(()) => {
                journal.displaced(record, &place);
                Ok(())
            }
            Err(Errno::EXIST) => {
                // Something else has the name now. The old item stays recoverable in Trash, and
                // the person is asked about the new one.
                journal.displaced(record, &place);
                Err(Failed::Taken)
            }
            Err(error) => {
                let reason = Presented::from(std::io::Error::from(error).to_string());
                Err(Failed::Stopped(
                    match crate::trash::restore_presented(&item, None) {
                        Ok(_) => reason,
                        Err(restoring) => {
                            journal.displaced(record, &place);
                            ui::combine(
                                reason,
                                ui::contextual(ui::owned("conflict.not_put_back", &[]), restoring),
                            )
                        }
                    },
                ))
            }
        }
    }
}

pub(crate) enum Failed {
    /// Another item has the name now, so there is a new question to ask.
    Taken,
    Stopped(Presented),
}

fn io_failed(error: std::io::Error) -> Failed {
    Failed::Stopped(error.to_string().into())
}

/// Give the finished item `name` of the held folder `from` the name `target` in `into`, replacing
/// nothing. A folder its owner may not write cannot change its parent, so it is writable for the
/// moment of the rename.
pub(crate) fn publish(
    from: &File,
    name: &OsStr,
    held: &File,
    into: &File,
    target: &OsStr,
) -> rustix::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let place = descriptor_path(held);
    let locked = held
        .metadata()
        .ok()
        .filter(|metadata| metadata.is_dir() && metadata.mode() & 0o300 != 0o300)
        .map(|metadata| metadata.mode() & 0o7777);
    let allow = |mode: u32| fs::set_permissions(&place, fs::Permissions::from_mode(mode));
    if let Some(mode) = locked {
        let _ = allow(mode | 0o300);
    }
    let renamed =
        rustix::fs::renameat_with(from, name, into, target, rustix::fs::RenameFlags::NOREPLACE);
    if let Some(mode) = locked {
        let _ = allow(mode);
    }
    renamed
}

/// How many free names are tried while others keep taking them.
pub(crate) const MAX_COLLISIONS: usize = 100;

/// The first numbered name free for a moved or extracted item, as in `report (2).txt`.
pub(crate) fn numbered_target(
    folder: &File,
    name: &OsStr,
    directory: bool,
) -> Result<OsString, Presented> {
    crate::files::numbered_destination(&descriptor_path(folder), name, directory)
        .map_err(|error| Presented::from(error.to_string()))?
        .and_then(|path| path.file_name().map(OsStr::to_owned))
        .ok_or_else(|| ui::owned("There are already too many things called that here.", &[]).into())
}

#[cfg(test)]
#[path = "conflict_tests.rs"]
mod tests;
