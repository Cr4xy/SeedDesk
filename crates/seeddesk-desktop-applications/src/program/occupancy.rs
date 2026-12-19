//! Raw namespace occupancy from the normal bounded catalog walk.
//! This is snapshot evidence only, never ownership or authority to publish.

use std::{
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    sync::Arc,
};

/// One filesystem candidate, including nonwinning or unparseable entries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EntryOccupant {
    desktop_id: Arc<str>,
    folded_id: Arc<str>,
    root: Arc<PathBuf>,
    path: Arc<PathBuf>,
}

impl EntryOccupant {
    /// Exact case-preserving flattened ID, without the `.desktop` suffix.
    #[cfg(test)]
    pub fn desktop_id(&self) -> &str {
        &self.desktop_id
    }
    #[cfg(test)]
    pub fn root(&self) -> &Path {
        &self.root
    }
    pub fn path(&self) -> &Path {
        &self.path
    }
}

#[derive(Default)]
pub struct CatalogOccupancy {
    entries: Vec<EntryOccupant>,
    roots: Vec<Arc<PathBuf>>,
    incomplete: bool,
}

impl CatalogOccupancy {
    pub fn incomplete(&mut self) {
        self.incomplete = true;
    }

    pub fn record(&mut self, root: &Path, path: &Path, identifier: Option<String>) {
        let Some(identifier) = identifier else {
            self.incomplete();
            return;
        };
        if self.entries.len() >= super::MAX_SCANNED_ENTRIES
            || identifier.len() > super::installed_source::MAX_DESKTOP_ID_BYTES
            || [root, path].iter().any(|path| {
                path.as_os_str().as_bytes().len() > super::installed_source::MAX_SOURCE_PATH_BYTES
            })
        {
            self.incomplete();
            return;
        }
        let root = if let Some(known) = self.roots.iter().find(|known| known.as_path() == root) {
            Arc::clone(known)
        } else {
            let root = Arc::new(root.to_owned());
            self.roots.push(Arc::clone(&root));
            root
        };
        self.entries.push(EntryOccupant {
            folded_id: Arc::from(identifier.to_lowercase()),
            desktop_id: Arc::from(identifier),
            root,
            path: Arc::new(path.to_owned()),
        });
    }

    pub fn occupants(&self, id: &str) -> Option<Vec<EntryOccupant>> {
        let id = super::launch_key(id);
        if self.incomplete
            || id.is_empty()
            || id.len() > super::installed_source::MAX_DESKTOP_ID_BYTES
            || id
                .chars()
                .any(|c| c.is_control() || matches!(c, '/' | '\\'))
        {
            return None;
        }
        // Preserve the existing catalog's folded matching without conflating
        // the exact source identities or deduplicating flattened path aliases.
        let key = id.to_lowercase();
        Some(
            self.entries
                .iter()
                .filter(|entry| entry.folded_id.as_ref() == key)
                .cloned()
                .collect(),
        )
    }
}

#[cfg(test)]
#[path = "occupancy_tests.rs"]
mod tests;
