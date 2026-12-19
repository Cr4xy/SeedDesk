//! Ownership of one flock acquisition for `root/controller`'s typed
//! `HeldFlock` wrapper. Release the open-file description explicitly on drop
//! so an unrelated fork cannot extend a completed holder's lifetime.

use std::{fs::File, io};

#[derive(Debug)]
pub struct FlockOwnership {
    file: File,
}

impl FlockOwnership {
    #[must_use]
    pub fn new(file: File) -> Self {
        Self { file }
    }

    #[must_use]
    pub fn file(&self) -> &File {
        &self.file
    }
}

impl Drop for FlockOwnership {
    fn drop(&mut self) {
        let _ = unlock(&self.file);
    }
}

// This is the HeldFlock implementation: it ends the lock it owns.
#[allow(clippy::disallowed_methods)]
fn unlock(file: &File) -> io::Result<()> {
    rustix::fs::flock(file, rustix::fs::FlockOperation::Unlock).map_err(Into::into)
}
