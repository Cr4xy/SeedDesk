//! Ownership of one flock acquisition, shared with the repository's typed
//! HeldFlock wrapper. Release the open-file description explicitly so an
//! unrelated fork cannot extend a completed holder's lifetime.

use std::{
    fs::File,
    io,
    os::fd::{AsRawFd, RawFd},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
};

#[derive(Debug)]
pub struct FlockOwnership {
    file: Option<File>,
    children: Arc<AtomicUsize>,
}

impl FlockOwnership {
    #[must_use]
    pub fn new(file: File) -> Self {
        Self {
            file: Some(file),
            children: Arc::new(AtomicUsize::new(0)),
        }
    }
    #[must_use]
    pub fn file(&self) -> &File {
        self.file
            .as_ref()
            .expect("a flock owner keeps its descriptor")
    }
    #[must_use]
    pub fn share_with_child(&self) -> (RawFd, FlockChildShare) {
        self.children.fetch_add(1, Ordering::AcqRel);
        (
            self.file().as_raw_fd(),
            FlockChildShare(Arc::clone(&self.children)),
        )
    }
    /// End ownership by transferring a lease which intentionally ends only
    /// once every inherited description is closed.
    #[must_use]
    pub fn into_file(mut self) -> File {
        self.file.take().expect("a flock owner transfers once")
    }
    pub fn release(mut self) -> io::Result<()> {
        let file = self.file.take().expect("a flock owner releases once");
        unlock(&file)
    }
}

impl Drop for FlockOwnership {
    fn drop(&mut self) {
        if let Some(file) = self.file.take() {
            if self.children.load(Ordering::Acquire) == 0 {
                let _ = unlock(&file);
            }
        }
    }
}

#[derive(Debug)]
pub struct FlockChildShare(Arc<AtomicUsize>);
impl Drop for FlockChildShare {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

#[allow(clippy::disallowed_methods)]
// This typed wrapper is the repository's flock ownership primitive.
fn unlock(file: &File) -> io::Result<()> {
    rustix::fs::flock(file, rustix::fs::FlockOperation::Unlock).map_err(Into::into)
}
