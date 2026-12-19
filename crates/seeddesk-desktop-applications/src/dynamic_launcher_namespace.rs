//! Scanner collision evidence only (not a reservation or ownership proof) for the single
//! desktop-file writer.
//! The input thread fences it before dispatch; the rooted store independently proves owned
//! replacement and exclusively publishes the destination.

use crate::{
    dynamic_launcher::store::{InstallationId, OwnedStore, Phase, Revision},
    program,
};
use std::path::{Component, Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    Unavailable,
    Conflict,
}

pub struct NamespaceSnapshot {
    revision: u64,
    root: PathBuf,
    desktop_file_id: String,
    occupants: Vec<program::occupancy::EntryOccupant>,
    replacement: bool,
}
impl NamespaceSnapshot {
    /// Input-loop metadata only, from the existing completed scanner. Preserve
    /// malformed, hidden, lower-layer and flattened aliases as collisions.
    pub fn capture(root: &Path, desktop_file_id: &str, replacement: bool) -> Result<Self, Failure> {
        if !root.is_absolute()
            || !root
                .components()
                .all(|part| matches!(part, Component::RootDir | Component::Normal(_)))
            || root.as_os_str().len() > 2048
            || desktop_file_id.len() > 255
            || !desktop_file_id.ends_with(".desktop")
            || desktop_file_id
                .as_bytes()
                .first()
                .is_none_or(|b| !b.is_ascii_alphanumeric())
            || !desktop_file_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        {
            return Err(Failure::Conflict);
        }
        let occupants =
            program::cached_entry_occupants(desktop_file_id).ok_or(Failure::Unavailable)?;
        let destination = root.join("applications").join(desktop_file_id);
        if occupants
            .iter()
            .any(|entry| !replacement || entry.path() != destination)
            || occupants.len() > 1
        {
            return Err(Failure::Conflict);
        }
        Ok(Self {
            revision: program::catalog_revision(),
            root: root.into(),
            desktop_file_id: desktop_file_id.into(),
            occupants,
            replacement,
        })
    }

    /// Call again immediately before handing a mutation to the IO worker.
    /// This publication counter fences results only; it is not source authority.
    pub fn current(&self) -> bool {
        self.revision == program::catalog_revision()
            && program::cached_entry_occupants(&self.desktop_file_id).as_ref()
                == Some(&self.occupants)
    }

    /// Worker-only. The store was opened against the same trusted root by its
    /// sole writer. This read proves an existing export and revision; path
    /// equality from a catalog scan alone never authorizes replacement.
    pub fn verify_owned(
        &self,
        store: &OwnedStore,
        id: InstallationId<'_>,
        expected: Option<&Revision>,
    ) -> Result<(), Failure> {
        if store.data_root() != self.root
            || id.desktop_file_id != self.desktop_file_id
            || (expected.is_some() && !self.replacement)
        {
            return Err(Failure::Conflict);
        }
        match expected {
            Some(expected) => {
                let owned = store.read(id).map_err(|_| Failure::Conflict)?;
                if owned.phase != Phase::Published || &owned.revision != expected {
                    return Err(Failure::Conflict);
                }
            }
            None if !self.occupants.is_empty() => return Err(Failure::Conflict),
            None => (),
        }
        // Initial absence is checked atomically by OwnedStore::install. A new
        // unscanned object at the destination can only make publication refuse.
        Ok(())
    }

    /// Recovery can publish the original private export. Its policy caller
    /// separately validates the full bundle and current native recipe. This
    /// only reconfirms root, namespace occupancy and the exact store revision.
    pub fn verify_recovery(
        &self,
        store: &OwnedStore,
        id: InstallationId<'_>,
        expected: &Revision,
    ) -> Result<(), Failure> {
        if store.data_root() != self.root || id.desktop_file_id != self.desktop_file_id {
            return Err(Failure::Conflict);
        }
        let owned = store.describe(id).map_err(|_| Failure::Conflict)?;
        if owned.revision != *expected
            || owned.phase == Phase::Removed
            || (owned.phase == Phase::Prepared && !self.occupants.is_empty())
        {
            return Err(Failure::Conflict);
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "dynamic_launcher_namespace_tests.rs"]
mod tests;
