//! Worker-only cross-filesystem move (post-consent): stages in `.seeddesk-transfer-<token>`,
//! flushes, verifies contents, publishes no-replace, re-checks original unchanged, then trashes it.
//! Before Trash, failure/stop removes stage and keeps original; crash leftovers clean up via
//! `crate::archive::remove_leftover_workspaces`.
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use crate::conflict::{
    numbered_target, publish, Choice, Existing, Failed, Operation, Resolver, Side, MAX_COLLISIONS,
};
use crate::explorer_locale::{self as ui, Presented};
use crate::filesystem_scope::MountTable;
use crate::recovery::{History, Journal, Record};
use crate::stage::Stage;
use crate::transfer::{Report, Step};

mod tree;

/// The actual completed state, including a copy whose original was kept.
#[derive(Debug)]
pub struct Moved {
    pub destination: PathBuf,
    pub original_in_trash: Option<crate::trash::Item>,
    pub warning: Option<Presented>,
    /// Restores the original from Trash and names the published copy left in
    /// place. None means Trash recovery is available without window Undo.
    pub undo: Option<Record>,
    /// Whether the journal already holds what Undo needs, so that there is none to hand over.
    pub recorded: bool,
    /// Whether the copy kept every permission and modification time of the
    /// original. A FAT, exFAT or NTFS drive cannot; the move is complete
    /// either way, since its contents were verified.
    pub metadata_kept: bool,
    /// Whether the person left some of it out, so that the original folder is still there.
    pub left: bool,
}

impl Moved {
    fn to(destination: PathBuf) -> Self {
        Self {
            destination,
            original_in_trash: None,
            warning: None,
            undo: None,
            recorded: false,
            metadata_kept: true,
            left: false,
        }
    }
}

fn say(key: &'static str) -> Presented {
    ui::owned(key, &[]).into()
}
/// A sentence with the place it is about under it, which may be any path.
fn say_at(key: &'static str, path: &Path) -> Presented {
    Presented::with_detail(ui::owned(key, &[]), path.display().to_string())
}
fn stopped() -> Presented {
    say("cross_volume.cancelled")
}
fn unconfirmed(error: std::io::Error) -> Presented {
    Presented::with_detail(
        ui::owned("cross_volume.unconfirmed", &[]),
        error.to_string(),
    )
}

/// Advisory, read-only preflight. Execution repeats all checks. This function
/// does filesystem I/O and must run off the UI thread.
pub fn needs_copy(from: &[PathBuf], into: &Path) -> Result<bool, Presented> {
    let table = MountTable::read()?;
    preflight(from, into, &table)
}
fn preflight(from: &[PathBuf], into: &Path, table: &MountTable) -> Result<bool, Presented> {
    let into = tree::lexical(into)?;
    let unknown = || say("Could not identify this filesystem.");
    let destination = table.mount_for(&into).ok_or_else(unknown)?;
    let mut needed = false;
    for path in from {
        let source = tree::lexical(path)?;
        let mount = table.mount_for(&source).ok_or_else(unknown)?;
        if mount.id != destination.id {
            if !mount.local_files() || !destination.local_files() {
                return Err(say("move.other_filesystem"));
            }
            needed = true;
        }
    }
    Ok(needed)
}

/// The bytes moving `source` into `into` copies, which it then compares once
/// more: none for a move within one filesystem. `None` when the item cannot
/// be looked at, which the move itself reports, or when the walk was stopped.
pub fn measure(source: &Path, into: &Path, progress: &mut Report<'_>) -> Option<u64> {
    let table = MountTable::read().ok()?;
    let mount = |path: &Path| {
        let path = tree::lexical(path).ok()?;
        table.mount_for(&path).map(|mount| mount.id)
    };
    if mount(source)? == mount(into)? {
        return Some(0);
    }
    tree::size(&tree::Source::open(source, &table).ok()?, &table, progress).ok()
}

/// [`move_resolved`] for a move nobody can be asked about: a taken name is passed over.
pub fn move_observed(
    source: &Path,
    into: &Path,
    measured: Option<u64>,
    progress: &mut Report<'_>,
) -> Result<Moved, Presented> {
    let mut history = History::default();
    let mut journal = Journal::new(&mut history);
    move_resolved(
        source,
        into,
        measured,
        progress,
        &mut Resolver::unasked(Operation::Move),
        &mut journal,
    )
    .map(|moved| moved.expect("an unasked move leaves nothing out"))
}

/// What the item is called at its destination.
enum Plan<'a> {
    /// Its own name, which nothing had when last looked.
    Name,
    /// The first free numbered one.
    Numbered,
    /// Its own name, once what has it is in Trash.
    Replace(Box<Existing<'a>>),
}

enum Decision<'a> {
    Go(Plan<'a>),
    Skip,
    Merge(Box<Existing<'a>>),
}

/// Look at the name `source` needs, and ask when something has it.
fn decide<'a>(
    source: &tree::Source,
    into: &'a tree::Directory,
    resolver: &mut Resolver<'_>,
) -> Result<Decision<'a>, Presented> {
    if !resolver.asks() {
        return Ok(Decision::Go(Plan::Numbered));
    }
    let looked = |error: std::io::Error| Presented::from(error.to_string());
    let Some(existing) = Existing::look(&into.file, &source.name).map_err(looked)? else {
        return Ok(Decision::Go(Plan::Name));
    };
    let metadata = source.file().metadata().map_err(looked)?;
    let conflict = existing.conflict(
        resolver,
        Side::of(source.logical.clone(), &metadata),
        source.file(),
        into.logical.join(&source.name),
        false,
    );
    Ok(match resolver.resolve(&conflict).ok_or_else(stopped)? {
        Choice::Skip => Decision::Skip,
        Choice::KeepBoth => Decision::Go(Plan::Numbered),
        Choice::Replace => Decision::Go(Plan::Replace(Box::new(existing))),
        Choice::Merge => Decision::Merge(Box::new(existing)),
    })
}

/// Run off-UI after explicit copy-and-Trash consent; `progress` hears every step of it and cancels
/// by answering `false`. `measured` is what [`measure`] found, or `None` to walk it here. Pre-Trash cancel/ENOSPC keeps original; post-Trash cancel reports
/// completion; bytes/links/entries are verified and metadata preservation is reported via
/// `Moved::metadata_kept`. `None` when the person left the item out.
pub fn move_resolved(
    source: &Path,
    into: &Path,
    measured: Option<u64>,
    progress: &mut Report<'_>,
    resolver: &mut Resolver<'_>,
    journal: &mut Journal<'_>,
) -> Result<Option<Moved>, Presented> {
    let table = MountTable::read()?;
    let logical_source = tree::lexical(source)?;
    let logical_into = tree::lexical(into)?;
    let mut moving = Moving {
        progress,
        resolver,
        journal,
    };
    if table
        .mount_for(&logical_source)
        .zip(table.mount_for(&logical_into))
        .is_some_and(|(a, b)| a.id == b.id)
    {
        cancelled(moving.progress)?;
        return moving.rename(source, into);
    }
    let source = tree::Source::open(source, &table)?;
    let into = tree::Directory::open(into, &table)?;
    tree::check_alias(&source, &into)?;
    cancelled(moving.progress)?;
    if source.mount == into.mount && source.stamp.dev == into.stamp.dev {
        // Keep the existing no-replacement rename, with both parents held.
        if source.parent.stamp.object() == into.stamp.object() {
            return Ok(Some(Moved::to(source.logical)));
        }
        let Some(mut moved) = moving.rename(&source.path(), &into.path())? else {
            return Ok(None);
        };
        moved.destination = into.logical.join(
            moved
                .destination
                .file_name()
                .ok_or_else(|| say("cross_volume.lost_place"))?,
        );
        moved.warning = source
            .parent
            .file
            .sync_all()
            .and_then(|()| into.file.sync_all())
            .err()
            .map(|error| {
                Presented::with_detail(
                    ui::owned("cross_volume.directory_unconfirmed", &[]),
                    format!("{}\n{error}", moved.destination.display()),
                )
            });
        return Ok(Some(moved));
    }
    moving.copy(&source, &into, &table, measured)
}

struct Moving<'a, 'r, 'j> {
    progress: &'a mut Report<'a>,
    resolver: &'a mut Resolver<'r>,
    journal: &'a mut Journal<'j>,
}

impl Moving<'_, '_, '_> {
    fn rename(&mut self, source: &Path, into: &Path) -> Result<Option<Moved>, Presented> {
        use crate::moving::Moved as Renamed;
        let before = self.journal.len();
        let renamed = crate::moving::move_resolved(
            source,
            into,
            self.resolver,
            self.journal,
            &AtomicBool::new(false),
        )?;
        let moved = match renamed {
            Renamed::Skipped => return Ok(None),
            Renamed::To(destination) => Moved::to(destination),
            Renamed::Merged { into, left } => Moved {
                left,
                recorded: true,
                ..Moved::to(into)
            },
        };
        Ok(Some(Moved {
            recorded: moved.recorded || self.journal.len() > before,
            ..moved
        }))
    }

    fn left_out(
        &mut self,
        source: &tree::Source,
        table: &MountTable,
        measured: Option<u64>,
    ) -> Result<(), Presented> {
        let bytes = match measured {
            Some(bytes) => bytes,
            None => tree::size(source, table, self.progress)?,
        };
        if (self.progress)(Step::Skipped(bytes)) {
            Ok(())
        } else {
            Err(stopped())
        }
    }

    fn copy(
        &mut self,
        source: &tree::Source,
        into: &tree::Directory,
        table: &MountTable,
        measured: Option<u64>,
    ) -> Result<Option<Moved>, Presented> {
        let mut plan = match decide(source, into, self.resolver)? {
            Decision::Go(plan) => plan,
            Decision::Skip => {
                self.left_out(source, table, measured)?;
                return Ok(None);
            }
            Decision::Merge(existing) => return self.merge(source, into, &existing).map(Some),
        };
        let needed = match measured {
            Some(needed) => needed,
            None => tree::size(source, table, self.progress)?,
        };
        crate::space_reserve::check_room(&into.file, needed)?;
        let mut stage = Stage::beside(&into.file, &into.logical)?;
        let kept = |error: Presented| {
            if error == stopped() {
                error
            } else {
                ui::contextual(ui::owned("cross_volume.original_kept", &[]), error)
            }
        };
        let payload = tree::anchor(&stage.file).join("payload");
        let copied = tree::copy(source, &payload, table, self.progress)
            .and_then(|copied| {
                tree::verify(source, &payload, table, copied.digest, self.progress)?;
                cancelled(self.progress)?;
                tree::check_directory(into)?;
                Ok(copied)
            })
            .map_err(kept)?;
        let mut replaced = false;
        let mut name = None;
        for _ in 0..=MAX_COLLISIONS {
            let held = Existing::look(&stage.file, OsStr::new("payload"))
                .map_err(|error| kept(error.to_string().into()))?
                .ok_or_else(|| kept(say("cross_volume.copy_replaced")))?;
            let place = |target: &OsStr| {
                publish(
                    &stage.file,
                    OsStr::new("payload"),
                    held.file(),
                    &into.file,
                    target,
                )
            };
            let target = match &plan {
                Plan::Name | Plan::Replace(_) => source.name.clone(),
                Plan::Numbered => numbered_target(&into.file, &source.name, held.metadata.is_dir())
                    .map_err(kept)?,
            };
            let placed = match &plan {
                Plan::Replace(existing) => {
                    match existing.replace(self.journal, &mut || place(&target)) {
                        Ok(()) => {
                            replaced = true;
                            true
                        }
                        Err(Failed::Taken) => false,
                        Err(Failed::Stopped(reason)) => return Err(kept(reason)),
                    }
                }
                Plan::Name | Plan::Numbered => match place(&target) {
                    Ok(()) => true,
                    Err(rustix::io::Errno::EXIST) => false,
                    Err(error) => {
                        return Err(kept(Presented::with_detail(
                            ui::owned("cross_volume.name_failed", &[]),
                            error.to_string(),
                        )))
                    }
                },
            };
            if placed {
                name = Some(target);
                break;
            }
            if matches!(plan, Plan::Numbered) {
                continue;
            }
            // Somebody took the name while the item was being copied.
            plan = match decide(source, into, self.resolver)? {
                Decision::Go(plan) => plan,
                Decision::Skip => return Ok(None),
                Decision::Merge(existing) => {
                    stage.discard();
                    return self.merge(source, into, &existing).map(Some);
                }
            };
        }
        let name =
            name.ok_or_else(|| kept(say("There are already too many things called that here.")))?;
        let confirmed = stage.file.sync_all().and_then(|()| into.file.sync_all());
        stage.discard();
        // The name the destination has now, wherever it was moved meanwhile.
        let destination = std::fs::read_link(into.path())
            .map(|parent| parent.join(&name))
            .unwrap_or_else(|_| into.logical.join(&name));
        // Undo takes the copy away again only where it has to make room for what stood there.
        let copy = replaced.then(|| {
            self.journal.reserve();
            Record::landed(&destination)
        });
        let mut moved = Moved {
            metadata_kept: copied.kept,
            ..Moved::to(destination)
        };
        // From publication onward the copy is in place; whatever stops the move
        // now keeps the original beside it and says so.
        let finished = confirmed
            .map_err(unconfirmed)
            .and_then(|()| self.retire(source, table, &copied, &mut moved));
        if let Err(reason) = finished {
            let copy = moved.destination.display().to_string();
            let original = source.logical.display().to_string();
            moved.warning = Some(ui::combine(
                ui::format_presented(
                    "cross_volume.both_kept",
                    &[("copy", &copy), ("original", &original)],
                    "cross_volume.both_kept.detail",
                    format!("{copy}\n{original}"),
                ),
                reason,
            ));
        }
        if let Some(copy) = copy {
            let part = moved.undo.is_some();
            self.journal
                .record(copy.map(|copy| if part { copy.into_part() } else { copy }));
            moved.recorded |= !part;
            moved.undo = moved.undo.map(Record::without_copy);
        }
        Ok(Some(moved))
    }

    /// Put the original in Trash, now that its verified copy has its name.
    fn retire(
        &mut self,
        source: &tree::Source,
        table: &MountTable,
        copied: &tree::Copied,
        moved: &mut Moved,
    ) -> Result<(), Presented> {
        if copied.hard_links {
            return Err(say("cross_volume.hard_links"));
        }
        if !(self.progress)(Step::Check) {
            return Err(say("cross_volume.stopped_after"));
        }
        tree::check_unchanged(source, table, copied.digest)?;
        // A symlinked or remote Home Trash must not be probed by the Trash
        // chooser; volume Trash stays available when Home storage is local.
        tree::check_trash_storage(source, &MountTable::read()?)?;
        let item = crate::trash::put_held(
            &source.parent.file,
            &source.name,
            source.file(),
            &source.logical,
            source.stamp.dev,
        )?;
        if item.problem.is_none() {
            moved.undo = tree::undo_record(source, &item, &moved.destination).ok();
        }
        moved.warning = item.problem_source();
        moved.original_in_trash = Some(item);
        Ok(())
    }

    /// Move what `source` holds into the folder already at the destination, each item with its own
    /// admission, then put the emptied folder in Trash.
    fn merge(
        &mut self,
        source: &tree::Source,
        into: &tree::Directory,
        existing: &Existing<'_>,
    ) -> Result<Moved, Presented> {
        let destination = into.logical.join(&source.name);
        let table = MountTable::read()?;
        let folder = tree::Directory::open(&source.logical, &table)?;
        if folder.stamp.object() != source.stamp.object() {
            return Err(say("cross_volume.source_changed"));
        }
        let target = tree::Directory::open(&destination, &table)?;
        if target.stamp.object() != existing.object() {
            return Err(say("cross_volume.destination_changed"));
        }
        tree::check_alias(source, &target)?;
        let mut names = std::fs::read_dir(folder.path())
            .and_then(|entries| {
                entries
                    .map(|entry| entry.map(|entry| entry.file_name()))
                    .collect::<Result<Vec<_>, _>>()
            })
            .map_err(|error| Presented::from(error.to_string()))?;
        names.sort();
        let mut merged = Moved {
            recorded: true,
            ..Moved::to(destination.clone())
        };
        let outer = self.resolver.more;
        let count = names.len();
        for (index, name) in names.iter().enumerate() {
            self.resolver.more = outer || index + 1 < count;
            let moved = move_resolved(
                &source.logical.join(name),
                &destination,
                None,
                self.progress,
                self.resolver,
                self.journal,
            );
            self.resolver.more = outer;
            let Some(mut moved) = moved? else {
                merged.left = true;
                continue;
            };
            merged.left |= moved.left;
            merged.metadata_kept &= moved.metadata_kept;
            if let Some(record) = moved.undo.take() {
                self.journal.push(record);
            } else if !moved.recorded {
                self.journal.unrecorded += 1;
            }
            if let Some(warning) = moved.warning {
                merged.left = true;
                merged.warning = Some(warning);
                return Ok(merged);
            }
        }
        if !merged.left {
            crate::moving::retire_emptied(
                &source.parent.file,
                &source.name,
                &folder.file,
                &source.logical,
                self.journal,
            );
        }
        Ok(merged)
    }
}

fn cancelled(progress: &mut Report<'_>) -> Result<(), Presented> {
    if progress(Step::Check) {
        Ok(())
    } else {
        Err(stopped())
    }
}

#[cfg(test)]
mod tests;
