//! Parent capabilities captured on the file worker before delete confirmation.
//! Clones share handles; only distinct parent paths are opened. No selected
//! inode or descendant snapshot is promised by this parent/name capability.

use crate::explorer_locale as ui;
use seeddesk_app_ui::clipboard::SharedContentRetirement;
use std::collections::HashMap;
use std::ffi::OsString;
use std::fs::File;
use std::os::fd::AsFd;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

pub use seeddesk_filesystem::remove::Watch;

/// Display paths retained across preparation and reply delivery. Request and
/// event clones share the allocation; its final owner retires the whole list.
#[derive(Clone, Debug)]
pub struct Paths(Arc<RetainedPaths>);

impl PartialEq for Paths {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}
impl Eq for Paths {}

#[derive(Debug)]
struct RetainedPaths {
    entries: Vec<PathBuf>,
    cleanup: Option<SharedContentRetirement>,
    #[cfg(any(test, feature = "test-support"))]
    retirement: Option<RetirementWitness>,
}
impl Drop for RetainedPaths {
    fn drop(&mut self) {
        let entries = std::mem::take(&mut self.entries);
        #[cfg(any(test, feature = "test-support"))]
        let entries = (entries, self.retirement.take());
        if let Some(cleanup) = self.cleanup.take() {
            cleanup.retire(entries);
        } else {
            // Legacy callers already own their vector, without export
            // admission. Preserve the shared worker's documented fallback.
            crate::owned_work::retire(entries);
        }
    }
}
impl From<Vec<PathBuf>> for Paths {
    fn from(entries: Vec<PathBuf>) -> Self {
        Self::new(entries, None)
    }
}
impl Paths {
    fn new(entries: Vec<PathBuf>, cleanup: Option<SharedContentRetirement>) -> Self {
        Self(Arc::new(RetainedPaths {
            entries,
            cleanup,
            #[cfg(any(test, feature = "test-support"))]
            retirement: None,
        }))
    }
    pub fn retained(entries: Vec<PathBuf>, cleanup: SharedContentRetirement) -> Self {
        Self::new(entries, Some(cleanup))
    }
    pub fn as_slice(&self) -> &[PathBuf] {
        &self.0.entries
    }
    #[cfg(any(test, feature = "test-support"))]
    pub fn retirement_witness(&mut self) -> std::sync::mpsc::Receiver<std::thread::ThreadId> {
        let (sent, received) = std::sync::mpsc::channel();
        Arc::get_mut(&mut self.0)
            .expect("install a retirement witness before cloning")
            .retirement = Some(RetirementWitness(sent));
        received
    }
}

#[derive(Debug)]
struct PreparationOwner {
    cancelled: Arc<AtomicBool>,
}
impl Drop for PreparationOwner {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
    }
}

/// The dialog owns this cancellation lifetime; the worker holds only its flag.
#[derive(Clone, Debug)]
pub struct Preparation {
    request: u64,
    _owner: Arc<PreparationOwner>,
}
impl PartialEq for Preparation {
    fn eq(&self, other: &Self) -> bool {
        self.request == other.request
    }
}
impl Eq for Preparation {}
impl Preparation {
    #[cfg(any(test, feature = "test-support"))]
    pub fn new(request: u64, paths: Vec<PathBuf>) -> (Self, Prepare) {
        Self::with_paths(request, paths.into())
    }
    pub fn with_paths(request: u64, paths: Paths) -> (Self, Prepare) {
        let cancelled = Arc::new(AtomicBool::new(false));
        (
            Self {
                request,
                _owner: Arc::new(PreparationOwner {
                    cancelled: cancelled.clone(),
                }),
            },
            Prepare {
                request,
                paths,
                cancelled,
            },
        )
    }
    pub fn request(&self) -> u64 {
        self.request
    }
}

#[derive(Clone, Debug)]
pub struct Prepare {
    pub request: u64,
    paths: Paths,
    cancelled: Arc<AtomicBool>,
}
impl PartialEq for Prepare {
    fn eq(&self, other: &Self) -> bool {
        self.request == other.request
    }
}
impl Eq for Prepare {}
impl Prepare {
    pub fn paths(&self) -> impl Iterator<Item = &Path> {
        self.paths.as_slice().iter().map(PathBuf::as_path)
    }
    pub fn run(self) -> (u64, Paths, Result<PreparedDeletion, ui::Presented>) {
        let result = prepare(self.request, &self.paths, &self.cancelled);
        (self.request, self.paths, result)
    }
    #[cfg(any(test, feature = "test-support"))]
    pub fn paths_retirement_witness(&mut self) -> std::sync::mpsc::Receiver<std::thread::ThreadId> {
        self.paths.retirement_witness()
    }
}

#[derive(Debug)]
pub struct Target {
    parent: Arc<File>,
    name: OsString,
    path: PathBuf,
}
impl Target {
    /// Delete the entry and everything below it, stopped and followed by `watch`.
    pub fn remove(&self, watch: &mut Watch<'_>) -> Result<(), ui::Presented> {
        seeddesk_filesystem::remove::remove_at_watched(
            self.parent.as_fd(),
            &self.name,
            &self.path,
            watch,
        )
        .map_err(|error| crate::files::deletion_error(&self.path, error))
    }
}

#[derive(Debug)]
struct RetainedTargets {
    entries: Vec<Target>,
    cleanup: Option<SharedContentRetirement>,
    #[cfg(any(test, feature = "test-support"))]
    retirement: Option<RetirementWitness>,
}
impl Drop for RetainedTargets {
    fn drop(&mut self) {
        // Arc runs this once, for the final owner. Moving the allocation keeps
        // N records and P potentially blocking closes off the window thread.
        let entries = std::mem::take(&mut self.entries);
        #[cfg(any(test, feature = "test-support"))]
        let entries = (entries, self.retirement.take());
        if let Some(cleanup) = self.cleanup.take() {
            cleanup.retire(entries);
        } else {
            crate::owned_work::retire(entries);
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
#[derive(Debug)]
struct RetirementWitness(std::sync::mpsc::Sender<std::thread::ThreadId>);
#[cfg(any(test, feature = "test-support"))]
impl Drop for RetirementWitness {
    fn drop(&mut self) {
        // The retired tuple drops entries before this witness.
        let _ = self.0.send(std::thread::current().id());
    }
}

/// A parent/name capability. Cloning does not open or duplicate descriptors.
/// Final release hands the complete payload to the shared retirement worker.
#[derive(Clone, Debug)]
pub struct PreparedDeletion {
    request: u64,
    targets: Arc<RetainedTargets>,
    parents: usize,
}
impl PartialEq for PreparedDeletion {
    fn eq(&self, other: &Self) -> bool {
        self.request == other.request
    }
}
impl Eq for PreparedDeletion {}
impl PreparedDeletion {
    pub fn paths(&self) -> impl Iterator<Item = &Path> {
        self.targets
            .entries
            .iter()
            .map(|target| target.path.as_path())
    }
    pub fn targets(&self) -> &[Target] {
        &self.targets.entries
    }
    /// Live kernel handles, excluding shared references and traversal streams.
    pub fn parent_count(&self) -> usize {
        self.parents
    }
    #[cfg(any(test, feature = "test-support"))]
    pub fn parent_witness(&self) -> std::sync::Weak<File> {
        Arc::downgrade(&self.targets.entries[0].parent)
    }
    #[cfg(any(test, feature = "test-support"))]
    pub fn retirement_witness(&mut self) -> std::sync::mpsc::Receiver<std::thread::ThreadId> {
        let (sent, received) = std::sync::mpsc::channel();
        Arc::get_mut(&mut self.targets)
            .expect("install a retirement witness before cloning")
            .retirement = Some(RetirementWitness(sent));
        received
    }
}

#[cfg(any(test, feature = "test-support"))]
pub fn prepare_for_test(paths: Vec<PathBuf>) -> PreparedDeletion {
    let (_owner, command) = Preparation::new(
        seeddesk_app_ui::request_id::allocate_listing_request(),
        paths,
    );
    command.run().2.expect("prepare owned test paths")
}

fn prepare(
    request: u64,
    paths: &Paths,
    cancelled: &AtomicBool,
) -> Result<PreparedDeletion, ui::Presented> {
    let mut parents = HashMap::<PathBuf, Arc<File>>::new();
    let mut targets = Vec::with_capacity(paths.as_slice().len());
    for path in paths.as_slice() {
        check_cancelled(cancelled)?;
        let name = path.file_name().ok_or_else(|| {
            ui::Presented::from(ui::owned("The root directory cannot be deleted.", &[]))
        })?;
        let parent_path = path
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let parent = match parents.get(parent_path) {
            Some(parent) => Arc::clone(parent),
            None => {
                let held = rustix::fs::open(
                    parent_path,
                    rustix::fs::OFlags::PATH
                        | rustix::fs::OFlags::DIRECTORY
                        | rustix::fs::OFlags::CLOEXEC,
                    rustix::fs::Mode::empty(),
                )
                .map_err(|error| {
                    crate::files::deletion_error(
                        path,
                        seeddesk_filesystem::remove::Error::Io {
                            path: parent_path.to_owned(),
                            source: error.into(),
                        },
                    )
                })?;
                check_cancelled(cancelled)?;
                let held = Arc::new(File::from(held));
                parents.insert(parent_path.to_owned(), Arc::clone(&held));
                held
            }
        };
        targets.push(Target {
            parent,
            name: name.to_owned(),
            path: path.clone(),
        });
    }
    check_cancelled(cancelled)?;
    Ok(PreparedDeletion {
        request,
        targets: Arc::new(RetainedTargets {
            entries: targets,
            cleanup: paths.0.cleanup.clone(),
            #[cfg(any(test, feature = "test-support"))]
            retirement: None,
        }),
        parents: parents.len(),
    })
}

fn check_cancelled(cancelled: &AtomicBool) -> Result<(), ui::Presented> {
    if cancelled.load(Ordering::Acquire) {
        Err(ui::owned("delete.preparation_cancelled", &[]).into())
    } else {
        Ok(())
    }
}
