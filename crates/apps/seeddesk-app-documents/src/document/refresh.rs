//! Refresh reads a clean file without superseding an Open, keeping the same path and omitting it
//! from the recent list.
//! It takes a new revision so a late save cannot mark it saved, and is refused while Close/Open/New
//! or an unresolved save is pending.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::{Flow, Step};

#[derive(Clone, Debug)]
pub struct RefreshReceipt {
    owner: Arc<()>,
    epoch: u64,
    revision: u64,
    path: PathBuf,
}

impl RefreshReceipt {
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl<T: Clone> Flow<T> {
    /// Start re-reading the document's own file. Nothing when the document
    /// has no file, has anything to lose, waits to leave, or has a save
    /// unresolved. Unlike [`Flow::begin_read`], this supersedes no other read.
    #[must_use]
    pub fn begin_refresh(&self) -> Option<RefreshReceipt> {
        let path = self.path.clone()?;
        self.may_refresh().then(|| RefreshReceipt {
            owner: Arc::clone(&self.owner),
            epoch: self.epoch,
            revision: self.revision,
            path,
        })
    }

    /// Whether `receipt` may still install what it read: the same clean
    /// document, file and revision, with nothing waiting to leave and no save
    /// unresolved.
    #[must_use]
    pub fn refresh_is_current(&self, receipt: &RefreshReceipt) -> bool {
        Arc::ptr_eq(&self.owner, &receipt.owner)
            && receipt.epoch == self.epoch
            && receipt.revision == self.revision
            && self.path.as_deref() == Some(receipt.path.as_path())
            && self.may_refresh()
    }

    pub fn refreshed_for(&mut self, receipt: &RefreshReceipt, path: &Path) -> Option<Step<T>> {
        if path != receipt.path || !self.refresh_is_current(receipt) {
            return None;
        }
        self.revision = self.revision.wrapping_add(1);
        self.unsaved = false;
        self.autosave.clear();
        Some(Step::Nothing)
    }

    fn may_refresh(&self) -> bool {
        !self.unsaved
            && !self.external_unsaved
            && self.then.is_none()
            && !self.leave_save_requested
            && !self.standing()
            && !self.saves.pending()
    }
}
