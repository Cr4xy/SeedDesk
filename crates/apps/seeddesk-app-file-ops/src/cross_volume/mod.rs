//! Worker-only cross-filesystem move (post-consent): stages in `.seeddesk-transfer-<token>`,
//! flushes, verifies contents, publishes no-replace, re-checks original unchanged, then trashes it.
//! Before Trash, failure/stop removes stage and keeps original; crash leftovers clean up via
//! `crate::archive::remove_leftover_workspaces`.
use std::path::{Path, PathBuf};

use crate::archive::workspaces;
use crate::filesystem_scope::MountTable;

mod tree;

/// The actual completed state, including a copy whose original was kept.
#[derive(Debug)]
pub struct Moved {
    pub destination: PathBuf,
    pub original_in_trash: Option<crate::trash::Item>,
    pub warning: Option<String>,
    /// Restores the original from Trash and names the published copy left in
    /// place. None means Trash recovery is available without window Undo.
    pub undo: Option<crate::recovery::Record>,
    /// Whether the copy kept every permission and modification time of the
    /// original. A FAT, exFAT or NTFS drive cannot; the move is complete
    /// either way, since its contents were verified.
    pub metadata_kept: bool,
}

/// Advisory, read-only preflight. Execution repeats all checks. This function
/// does filesystem I/O and must run off the UI thread.
pub fn needs_copy(from: &[PathBuf], into: &Path) -> Result<bool, String> {
    let table = MountTable::read()?;
    preflight(from, into, &table)
}
fn preflight(from: &[PathBuf], into: &Path, table: &MountTable) -> Result<bool, String> {
    let into = tree::lexical(into)?;
    let destination = table
        .mount_for(&into)
        .ok_or("Could not identify the destination filesystem.")?;
    let mut needed = false;
    for path in from {
        let source = tree::lexical(path)?;
        let mount = table
            .mount_for(&source)
            .ok_or("Could not identify the source filesystem.")?;
        if mount.id != destination.id {
            if !mount.local_files() || !destination.local_files() {
                return Err("These locations are on different filesystems. Copy the item first, then decide separately how to remove the original.".into());
            }
            needed = true;
        }
    }
    Ok(needed)
}

/// Run off-UI after explicit copy-and-Trash consent; `progress` gets bytes written (0 at
/// checkpoints, `false` cancels). Pre-Trash cancel/ENOSPC keeps original; post-Trash cancel reports
/// completion; bytes/links/entries are verified and metadata preservation is reported via
/// `Moved::metadata_kept`.
pub fn move_observed(
    source: &Path,
    into: &Path,
    progress: &mut dyn FnMut(u64) -> bool,
) -> Result<Moved, String> {
    let table = MountTable::read()?;
    let logical_source = tree::lexical(source)?;
    let logical_into = tree::lexical(into)?;
    let unmoved = |destination| Moved {
        destination,
        original_in_trash: None,
        warning: None,
        undo: None,
        metadata_kept: true,
    };
    if table
        .mount_for(&logical_source)
        .zip(table.mount_for(&logical_into))
        .is_some_and(|(a, b)| a.id == b.id)
    {
        cancelled(progress)?;
        return Ok(unmoved(crate::files::move_entry(source, into)?));
    }
    let source = tree::Source::open(source, &table)?;
    let into = tree::Directory::open(into, &table)?;
    tree::check_alias(&source, &into)?;
    cancelled(progress)?;
    if source.mount == into.mount && source.stamp.dev == into.stamp.dev {
        // Keep the existing no-replacement rename, with both parents held.
        if source.parent.stamp.object() == into.stamp.object() {
            return Ok(unmoved(source.logical));
        }
        let path = crate::files::move_entry(&source.path(), &into.path())?;
        let mut moved = unmoved(
            into.logical
                .join(path.file_name().ok_or("The moved item has no name.")?),
        );
        moved.warning = source
            .parent
            .file
            .sync_all()
            .and_then(|()| into.file.sync_all())
            .err()
            .map(|e| {
                format!(
                    "Moved to {}, but the filesystem could not confirm the directory change: {e}.",
                    moved.destination.display()
                )
            });
        return Ok(moved);
    }
    let needed = tree::size(&source, &table, progress)?;
    crate::space_reserve::check_room(&into.file, needed).map_err(|reason| reason.text)?;
    let mut stage = Stage::beside(&into)?;
    let copied = stage.fill(&source, &into, &table, progress);
    let (published, kept, digest, hard_links) = match copied {
        Ok(copied) => copied,
        Err(error) => {
            stage.discard();
            return Err(if error.contains("original was kept") {
                error
            } else {
                format!("{error} The original was kept.")
            });
        }
    };
    stage.discard();
    // From publication onward the copy is in place; whatever stops the move
    // now keeps the original beside it and says so.
    let mut moved = Moved {
        destination: published,
        original_in_trash: None,
        warning: None,
        undo: None,
        metadata_kept: kept,
    };
    let keep = |moved: &mut Moved, reason: String| {
        moved.warning = Some(format!(
            "The copy is at {}. {reason} The original was kept at {}.",
            moved.destination.display(),
            source.logical.display()
        ));
    };
    if hard_links {
        keep(&mut moved, "The source contains hard links. The copy has separate files, so the original was kept.".into());
        return Ok(moved);
    }
    if !progress(0) {
        keep(
            &mut moved,
            "The move was stopped after the copy was finished.".into(),
        );
        return Ok(moved);
    }
    if let Err(reason) = tree::check_unchanged(&source, &table, digest) {
        keep(&mut moved, reason);
        return Ok(moved);
    }
    // A symlinked or remote Home Trash must not be probed by the Trash
    // chooser; volume Trash stays available when Home storage is local.
    if let Err(reason) =
        MountTable::read().and_then(|table| tree::check_trash_storage(&source, &table))
    {
        keep(&mut moved, reason);
        return Ok(moved);
    }
    match crate::trash::put_held(
        &source.parent.file,
        &source.name,
        source.file(),
        &source.logical,
        source.stamp.dev,
    ) {
        Ok(item) => {
            if item.problem.is_none() {
                moved.undo = tree::undo_record(&source, &item, &moved.destination).ok();
            }
            moved.warning = item.problem.clone();
            moved.original_in_trash = Some(item);
        }
        Err(reason) => keep(&mut moved, reason.text),
    }
    Ok(moved)
}

/// The hidden folder a move copies into, recorded so that one a crash left
/// is removed when File Explorer next starts.
struct Stage {
    claim: Option<workspaces::Claim>,
    file: std::fs::File,
}

impl Stage {
    fn beside(into: &tree::Directory) -> Result<Self, String> {
        let records = workspaces::records()
            .ok_or("The session has no place to keep track of unfinished moves.")?;
        let folder = into
            .file
            .try_clone()
            .map_err(|error| format!("Could not prepare the move: {error}"))?;
        let mut claim = workspaces::Claim::in_folder(&records, "transfer", folder, &into.logical)
            .map_err(|error| format!("Could not prepare the move: {error}"))?;
        match claim.make_on_any_filesystem() {
            Ok(file) => {
                tree::restrict_stage(&file);
                Ok(Self {
                    claim: Some(claim),
                    file,
                })
            }
            Err(error) => {
                if claim.may_hold_workspace() {
                    claim.keep();
                }
                Err(format!("Could not prepare the move: {error}"))
            }
        }
    }

    fn fill(
        &mut self,
        source: &tree::Source,
        into: &tree::Directory,
        table: &MountTable,
        progress: &mut dyn FnMut(u64) -> bool,
    ) -> Result<(PathBuf, bool, u64, bool), String> {
        let payload = tree::anchor(&self.file).join("payload");
        let copied = tree::copy(source, &payload, table, progress)?;
        tree::verify(source, &payload, table, copied.digest, progress)?;
        cancelled(progress)?;
        tree::check_directory(into)?;
        let name = crate::files::unique_raw_destination(&into.path(), &source.name)
            .ok_or("There are already too many copies of that name here.")?;
        let name = name.file_name().ok_or("The copy has no name.")?.to_owned();
        crate::recovery::rename_exclusive(&payload, &into.path().join(&name)).map_err(|e| {
            format!("Could not give the copy its name: {e}. No existing item was replaced.")
        })?;
        self.file
            .sync_all()
            .and_then(|()| into.file.sync_all())
            .map_err(|e| format!("The filesystem could not confirm the copy: {e}."))?;
        // The name the destination has now, wherever it was moved meanwhile.
        let destination = std::fs::read_link(into.path())
            .map(|parent| parent.join(&name))
            .unwrap_or_else(|_| into.logical.join(&name));
        Ok((destination, copied.kept, copied.digest, copied.hard_links))
    }

    /// Remove the stage and whatever is left in it; one that cannot be
    /// removed now keeps its record for the next start.
    fn discard(&mut self) {
        if let Some(claim) = self.claim.take() {
            if claim.remove().is_err() {
                claim.keep();
            }
        }
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        self.discard();
    }
}

fn cancelled(progress: &mut dyn FnMut(u64) -> bool) -> Result<(), String> {
    if progress(0) {
        Ok(())
    } else {
        Err("Cancelled; the original was kept.".into())
    }
}

#[cfg(test)]
mod tests;
