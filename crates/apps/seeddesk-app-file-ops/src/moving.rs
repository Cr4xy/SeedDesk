//! Moving items within one filesystem, and giving extracted ones their place: one rename for each,
//! which replaces nothing, and a question wherever the name is taken.

use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use rustix::fs::{openat, Mode, OFlags};
use rustix::io::Errno;

use crate::conflict::{
    descriptor_path, numbered_target, publish, Choice, Existing, Failed, Resolver, Side,
    MAX_COLLISIONS,
};
use crate::explorer_locale::{self as ui, Presented};
use crate::files;
use crate::recovery::{absolute, Journal, Record};

/// What became of one item.
#[derive(Debug, PartialEq, Eq)]
pub enum Moved {
    To(PathBuf),
    /// Its contents went into the folder already there. `left` says whether some of them were
    /// left out, so that the folder they came from is still there.
    Merged {
        into: PathBuf,
        left: bool,
    },
    Skipped,
}

impl Moved {
    /// Whether nothing of the item is left where it was.
    pub(crate) fn whole(&self) -> bool {
        matches!(self, Self::To(_) | Self::Merged { left: false, .. })
    }
}

/// How Undo takes a moved item back.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Origin {
    /// To the place it came from.
    Place,
    /// To Trash: it came out of an archive, so it was nowhere before.
    Archive,
}

struct Folder {
    file: File,
    path: PathBuf,
}

impl Folder {
    fn open(path: &Path) -> Result<Self, Presented> {
        let file = rustix::fs::open(
            path,
            OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|error| unread(path, error.into()))?
        .into();
        Ok(Self {
            file,
            path: path.to_owned(),
        })
    }

    fn object(&self) -> Result<(u64, u64), Presented> {
        let found = self
            .file
            .metadata()
            .map_err(|error| unread(&self.path, error))?;
        Ok((found.dev(), found.ino()))
    }

    fn names(&self) -> Result<Vec<OsString>, Presented> {
        let mut names = Vec::new();
        for entry in
            fs::read_dir(descriptor_path(&self.file)).map_err(|error| unread(&self.path, error))?
        {
            names.push(
                entry
                    .map_err(|error| unread(&self.path, error))?
                    .file_name(),
            );
        }
        names.sort();
        Ok(names)
    }
}

fn unread(path: &Path, error: std::io::Error) -> Presented {
    let name = files::display_name(path);
    ui::format_presented(
        "Could not read {name}: {error}",
        &[("name", &name), ("error", &error.to_string())],
        "File operation failed",
        format!("{name}\n{error}"),
    )
}

fn into_itself() -> Presented {
    ui::owned("A directory cannot be moved into itself.", &[]).into()
}

fn not_moved(from: &Path, to: &Path, error: Errno) -> Presented {
    let key = match error {
        Errno::XDEV => "move.other_filesystem",
        Errno::INVAL | Errno::OPNOTSUPP => "move.unsupported",
        _ => "move.failed",
    };
    Presented::with_detail(
        ui::owned(key, &[]),
        format!("{}\n{}\n{error}", from.display(), to.display()),
    )
}

/// Move `source` into the folder `into` on the same filesystem, keeping everything about it. It is
/// never copied, and nothing is ever replaced in place.
pub fn move_resolved(
    source: &Path,
    into: &Path,
    resolver: &mut Resolver<'_>,
    journal: &mut Journal<'_>,
    cancelled: &AtomicBool,
) -> Result<Moved, Presented> {
    let name = source
        .file_name()
        .ok_or_else(|| Presented::from(ui::owned("That cannot be moved.", &[])))?;
    if files::contains(source, into) {
        return Err(into_itself());
    }
    if source.parent() == Some(into) {
        return Ok(Moved::To(source.to_owned()));
    }
    let source = absolute(source)?;
    let from = Folder::open(source.parent().expect("an absolute path has a parent"))?;
    let into = Folder::open(into)?;
    if from.object()? == into.object()? {
        return Ok(Moved::To(source));
    }
    Mover {
        resolver,
        journal,
        cancelled,
        origin: Origin::Place,
    }
    .place(&from, name, &into, name, None)
}

/// What an extraction finished in its workspace: `name` in the held folder `from`.
pub(crate) struct Extracted<'a> {
    pub from: &'a File,
    pub name: &'a OsStr,
    /// The very item that was checked, which `name` has to lead to.
    pub held: &'a File,
    /// The archive it came out of, which is what the person knows it as.
    pub archive: &'a Path,
}

/// Give what was extracted the name `target` in the held folder `into`.
pub(crate) fn place_extracted(
    extracted: &Extracted<'_>,
    into: &File,
    into_path: &Path,
    target: &OsStr,
    resolver: &mut Resolver<'_>,
    journal: &mut Journal<'_>,
    cancelled: &AtomicBool,
) -> Result<Moved, Presented> {
    let held = |file: &File, path: &Path| {
        file.try_clone()
            .map(|file| Folder {
                file,
                path: path.to_owned(),
            })
            .map_err(|error| unread(path, error))
    };
    let from = held(
        extracted.from,
        extracted.archive.parent().unwrap_or(into_path),
    )?;
    let into = held(into, into_path)?;
    let checked = extracted
        .held
        .metadata()
        .map_err(|error| unread(extracted.archive, error))?;
    let named = Existing::look(extracted.from, extracted.name)
        .map_err(|error| unread(extracted.archive, error))?;
    if named.map(|named| named.object()) != Some((checked.dev(), checked.ino())) {
        return Err(Presented::with_detail(
            ui::owned("conflict.changed", &[]),
            extracted.archive.display().to_string(),
        ));
    }
    Mover {
        resolver,
        journal,
        cancelled,
        origin: Origin::Archive,
    }
    .place(
        &from,
        extracted.name,
        &into,
        target,
        Some(extracted.archive),
    )
}

struct Mover<'a, 'r, 'j> {
    resolver: &'a mut Resolver<'r>,
    journal: &'a mut Journal<'j>,
    cancelled: &'a AtomicBool,
    origin: Origin,
}

impl Mover<'_, '_, '_> {
    /// Move `name` of `from` to `target` in `into`. `archive` is the file an extracted item is
    /// shown as.
    fn place(
        &mut self,
        from: &Folder,
        name: &OsStr,
        into: &Folder,
        target: &OsStr,
        archive: Option<&Path>,
    ) -> Result<Moved, Presented> {
        self.check()?;
        let path = from.path.join(name);
        let item = Existing::look(&from.file, name)
            .map_err(|error| unread(&path, error))?
            .ok_or_else(|| unread(&path, std::io::ErrorKind::NotFound.into()))?;
        let mut numbered = false;
        for _ in 0..=MAX_COLLISIONS {
            let wanted = if numbered {
                numbered_target(&into.file, target, item.metadata.is_dir())?
            } else {
                target.to_owned()
            };
            self.journal.reserve();
            let prepared = (self.origin == Origin::Place).then(|| Record::prepare(&path));
            match publish(&from.file, name, item.file(), &into.file, &wanted) {
                Ok(()) => {
                    let landed = into.path.join(&wanted);
                    self.landed(prepared, &landed);
                    return Ok(Moved::To(landed));
                }
                Err(Errno::EXIST) => {}
                Err(error) => return Err(not_moved(&path, &into.path.join(&wanted), error)),
            }
            if numbered {
                continue;
            }
            let Some(existing) =
                Existing::look(&into.file, target).map_err(|error| unread(&into.path, error))?
            else {
                continue;
            };
            let source = match archive {
                // An archive's own size and time say more than those of the folder just made.
                Some(archive) => {
                    let mut side = Side::of(archive.to_owned(), &item.metadata);
                    if let Ok(metadata) = archive.symlink_metadata() {
                        side.size = Some(metadata.len());
                        side.modified = Some(metadata.mtime());
                    }
                    side
                }
                None => Side::of(path.clone(), &item.metadata),
            };
            let mut conflict = existing.conflict(
                self.resolver,
                source,
                item.file(),
                into.path.join(target),
                false,
            );
            // A folder on another filesystem takes no renamed items.
            conflict.can_merge &= existing.metadata.dev() == item.metadata.dev();
            match self.resolver.resolve(&conflict) {
                None => return Err(stopped()),
                Some(Choice::Skip) => return Ok(Moved::Skipped),
                Some(Choice::KeepBoth) => numbered = true,
                Some(Choice::Merge) => {
                    return self.merge(from, &item, name, into, &existing, target)
                }
                Some(Choice::Replace) => {
                    let replaced = existing.replace(self.journal, &mut || {
                        publish(&from.file, name, item.file(), &into.file, target)
                    });
                    match replaced {
                        Ok(()) => {
                            let landed = into.path.join(target);
                            self.landed(prepared, &landed);
                            return Ok(Moved::To(landed));
                        }
                        Err(Failed::Taken) => {}
                        Err(Failed::Stopped(reason)) => return Err(reason),
                    }
                }
            }
        }
        Err(ui::owned("There are already too many things called that here.", &[]).into())
    }

    fn check(&self) -> Result<(), Presented> {
        if self.cancelled.load(Ordering::Relaxed) {
            Err(stopped())
        } else {
            Ok(())
        }
    }

    fn landed(
        &mut self,
        prepared: Option<Result<crate::recovery::Prepared, String>>,
        landed: &Path,
    ) {
        match prepared {
            Some(prepared) => {
                let record =
                    prepared.and_then(|prepared| Record::finish(prepared, landed.to_owned(), None));
                if let Err(reason) = &record {
                    self.journal.notes.push(Presented::with_detail(
                        ui::owned("undo.unavailable.detail", &[]),
                        format!("{}\n{reason}", landed.display()),
                    ));
                }
                if let Ok(record) = record {
                    self.journal.push(record);
                }
            }
            None => self.journal.landed(landed),
        }
    }

    /// Move what the folder `name` holds into the folder already at the destination, then put
    /// the emptied one in Trash: Undo brings that same folder back first, so that everything
    /// moved out of it finds its place again.
    fn merge(
        &mut self,
        from: &Folder,
        item: &Existing<'_>,
        name: &OsStr,
        into: &Folder,
        existing: &Existing<'_>,
        target: &OsStr,
    ) -> Result<Moved, Presented> {
        let open = |parent: &Folder, folder: &Existing<'_>, name: &OsStr| {
            let path = parent.path.join(name);
            let file: File = openat(
                &parent.file,
                name,
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
            )
            .map_err(|error| unread(&path, error.into()))?
            .into();
            let opened = Folder { file, path };
            if opened.object()? == folder.object() {
                Ok(opened)
            } else {
                Err(Presented::with_detail(
                    ui::owned("conflict.changed", &[]),
                    opened.path.display().to_string(),
                ))
            }
        };
        let source = open(from, item, name)?;
        let destination = open(into, existing, target)?;
        if let (Some(outer), Some(inner)) = (
            crate::conflict::place_of(&source.file),
            crate::conflict::place_of(&destination.file),
        ) {
            if files::contains(&outer, &inner) {
                return Err(into_itself());
            }
        }
        let names = source.names()?;
        let count = names.len();
        let mut left = false;
        let outer = self.resolver.more;
        for (index, name) in names.iter().enumerate() {
            self.resolver.more = outer || index + 1 < count;
            let moved = self.place(&source, name, &destination, name, None);
            self.resolver.more = outer;
            left |= !moved?.whole();
        }
        if !left && self.origin == Origin::Place {
            retire_emptied(&from.file, name, &source.file, &source.path, self.journal);
        }
        Ok(Moved::Merged {
            into: destination.path,
            left,
        })
    }
}

/// Put a folder whose contents were all moved away in Trash, as a part of undoing that. One that
/// is not empty after all, or that its storage cannot trash, stays where it is.
pub(crate) fn retire_emptied(
    parent: &File,
    name: &OsStr,
    folder: &File,
    path: &Path,
    journal: &mut Journal<'_>,
) {
    let empty =
        fs::read_dir(descriptor_path(folder)).is_ok_and(|mut entries| entries.next().is_none());
    let retired = empty
        .then(|| {
            let device = folder.metadata().ok()?.dev();
            let place = crate::conflict::place_of(folder)?;
            journal.reserve();
            let item = crate::trash::put_held(parent, name, folder, &place, device).ok()?;
            let record = parent
                .try_clone()
                .and_then(|parent| Ok((parent, folder.try_clone()?)))
                .map_err(|error| error.to_string())
                .and_then(|(parent, folder)| Record::displaced(place, parent, folder, item));
            journal.record(record);
            Some(())
        })
        .flatten();
    if retired.is_none() {
        journal.notes.push(Presented::with_detail(
            ui::owned("conflict.emptied_kept", &[]),
            path.display().to_string(),
        ));
    }
}

fn stopped() -> Presented {
    ui::owned("operation.stopped", &[]).into()
}
