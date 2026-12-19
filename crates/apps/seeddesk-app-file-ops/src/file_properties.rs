//! Read-only file facts with lifetime-scoped async requests; names and links retain raw bytes, and
//! links are never read or executed.
//! Directory size is the entry's own metadata size; recursive totals belong to the sizes worker.

use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    File,
    Directory,
    Symlink,
    Socket,
    Fifo,
    BlockDevice,
    CharacterDevice,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Timestamp {
    pub seconds: i64,
    pub nanoseconds: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Metadata {
    pub kind: Kind,
    pub bytes: u64,
    pub allocated_bytes: u64,
    /// Unix permission and special bits, without the file-type bits.
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
    pub device: u64,
    pub inode: u64,
    pub hard_links: u64,
    pub modified: Timestamp,
    pub accessed: Timestamp,
    /// Unix ctime is a metadata change time, never a creation time.
    pub changed: Timestamp,
    pub created: Option<std::time::SystemTime>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Properties {
    pub path: PathBuf,
    pub name: OsString,
    pub metadata: Result<Metadata, String>,
    /// The exact target as stored in a symlink, possibly relative or non-UTF8.
    pub link_target: Option<Result<PathBuf, String>>,
    /// Facts about the target, or its failure (including a dangling link).
    pub target_metadata: Option<Result<Metadata, String>>,
}

fn facts(data: fs::Metadata) -> Metadata {
    let ty = data.file_type();
    Metadata {
        kind: if ty.is_symlink() {
            Kind::Symlink
        } else if ty.is_file() {
            Kind::File
        } else if ty.is_dir() {
            Kind::Directory
        } else if ty.is_socket() {
            Kind::Socket
        } else if ty.is_fifo() {
            Kind::Fifo
        } else if ty.is_block_device() {
            Kind::BlockDevice
        } else if ty.is_char_device() {
            Kind::CharacterDevice
        } else {
            Kind::Other
        },
        bytes: data.len(),
        allocated_bytes: data.blocks().saturating_mul(512),
        mode: data.mode() & 0o7777,
        uid: data.uid(),
        gid: data.gid(),
        device: data.dev(),
        inode: data.ino(),
        hard_links: data.nlink(),
        modified: Timestamp {
            seconds: data.mtime(),
            nanoseconds: data.mtime_nsec(),
        },
        accessed: Timestamp {
            seconds: data.atime(),
            nanoseconds: data.atime_nsec(),
        },
        changed: Timestamp {
            seconds: data.ctime(),
            nanoseconds: data.ctime_nsec(),
        },
        created: data.created().ok(),
    }
}

/// Read one entry without opening its contents. Call on a worker, not an input
/// dispatch: even metadata may wait on a remote or failing filesystem.
pub fn read(path: &Path) -> Properties {
    let metadata = fs::symlink_metadata(path)
        .map(facts)
        .map_err(|e| e.to_string());
    let link = metadata
        .as_ref()
        .is_ok_and(|data| data.kind == Kind::Symlink);
    Properties {
        path: path.to_path_buf(),
        name: path.file_name().unwrap_or(path.as_os_str()).to_os_string(),
        metadata,
        link_target: link.then(|| fs::read_link(path).map_err(|e| e.to_string())),
        target_metadata: link.then(|| fs::metadata(path).map(facts).map_err(|e| e.to_string())),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    /// An application-owned dialog lifetime, unique even when the same path
    /// is requested again. Closing the dialog cancels exactly this identity.
    pub lifetime: u64,
    pub paths: Vec<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Completion {
    pub lifetime: u64,
    pub entries: Vec<Properties>,
}

/// The later GUI owns this controller and draws only `completion()`. A late
/// reply for a closed or replaced dialog can never populate its replacement.
#[derive(Default)]
pub struct Controller {
    request: Option<Request>,
    completion: Option<Completion>,
}

impl Controller {
    pub fn begin(&mut self, request: Request) -> Result<(), String> {
        if request.lifetime == 0
            || request.paths.is_empty()
            || request.paths.len() > seeddesk_ui::file_manager::MAX_PATHS
            || request
                .paths
                .iter()
                .any(|p| !seeddesk_ui::file_manager::valid_path(p.as_os_str().as_encoded_bytes()))
        {
            return Err("The properties request does not name valid local files.".into());
        }
        self.request = Some(request);
        self.completion = None;
        Ok(())
    }

    pub fn cancel(&mut self, lifetime: u64) {
        if self
            .request
            .as_ref()
            .is_some_and(|r| r.lifetime == lifetime)
        {
            self.request = None;
            self.completion = None;
        }
    }

    pub fn apply(&mut self, completion: Completion) -> bool {
        let Some(request) = &self.request else {
            return false;
        };
        if request.lifetime != completion.lifetime
            || request.paths.len() != completion.entries.len()
            || !request
                .paths
                .iter()
                .zip(&completion.entries)
                .all(|(p, e)| *p == e.path)
        {
            return false;
        }
        self.completion = Some(completion);
        true
    }

    pub fn completion(&self) -> Option<&Completion> {
        self.completion.as_ref()
    }
}

#[derive(Default)]
struct Waiting {
    latest: Option<Request>,
    active: Option<u64>,
    closed: bool,
    completion: Option<Completion>,
}

/// One metadata thread with one queued request (newer requests replace queued work) and one active
/// read; cancellation fences replies before and after each read.
/// An OS metadata syscall already in progress is uninterruptible and never blocks the cancelling
/// caller.
pub struct Worker {
    shared: Arc<(Mutex<Waiting>, Condvar)>,
}

impl Worker {
    pub fn spawn(wake: impl Fn() + Send + 'static) -> std::io::Result<Self> {
        let shared = Arc::new((Mutex::new(Waiting::default()), Condvar::new()));
        let worker = shared.clone();
        std::thread::Builder::new()
            .name("file-properties".into())
            .spawn(move || loop {
                let request = {
                    let (mutex, ready) = &*worker;
                    let mut state = mutex.lock().unwrap_or_else(|e| e.into_inner());
                    while state.latest.is_none() && !state.closed {
                        state = ready.wait(state).unwrap_or_else(|e| e.into_inner());
                    }
                    if state.closed {
                        return;
                    }
                    state.latest.take().expect("a pending request")
                };
                let current = || {
                    let state = worker.0.lock().unwrap_or_else(|e| e.into_inner());
                    !state.closed && state.active == Some(request.lifetime)
                };
                if let Some(completion) = collect(&request, current, read) {
                    let mut state = worker.0.lock().unwrap_or_else(|e| e.into_inner());
                    if !state.closed && state.active == Some(completion.lifetime) {
                        state.completion = Some(completion);
                        drop(state);
                        wake();
                    }
                }
            })?;
        Ok(Self { shared })
    }

    pub fn submit(&self, request: Request) {
        let mut state = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
        if state.closed {
            return;
        }
        state.active = Some(request.lifetime);
        state.latest = Some(request);
        state.completion = None;
        self.shared.1.notify_one();
    }

    pub fn cancel(&self, lifetime: u64) {
        let mut state = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
        if state.active == Some(lifetime) {
            state.active = None;
            state.latest = None;
            state.completion = None;
        }
    }

    pub fn poll(&self) -> Option<Completion> {
        self.shared
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .completion
            .take()
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        let mut state = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
        state.closed = true;
        state.active = None;
        state.latest = None;
        self.shared.1.notify_one();
    }
}

fn collect(
    request: &Request,
    current: impl Fn() -> bool,
    mut reader: impl FnMut(&Path) -> Properties,
) -> Option<Completion> {
    let mut entries = Vec::with_capacity(request.paths.len());
    for path in &request.paths {
        if !current() {
            return None;
        }
        entries.push(reader(path));
        if !current() {
            return None;
        }
    }
    Some(Completion {
        lifetime: request.lifetime,
        entries,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::ffi::OsStringExt;

    #[test]
    fn properties_keep_byte_names_links_and_failures_without_reading_contents() {
        let scratch = crate::test_support::Directory::new("properties-bytes");
        let name = OsString::from_vec(b"name-\xff".to_vec());
        let path = scratch.path.join(&name);
        seeddesk_atomic_file::write(&path, b"hello").unwrap();
        let data = read(&path);
        assert_eq!(data.name, name);
        assert_eq!(data.metadata.unwrap().bytes, 5);
        let link = scratch.path.join("link");
        std::os::unix::fs::symlink(&name, &link).unwrap();
        let data = read(&link);
        assert_eq!(data.metadata.unwrap().kind, Kind::Symlink);
        assert_eq!(data.link_target.unwrap().unwrap(), PathBuf::from(name));
        assert_eq!(data.target_metadata.unwrap().unwrap().bytes, 5);
        fs::remove_file(path).unwrap();
        assert!(read(&link).target_metadata.unwrap().is_err());
        assert!(read(&scratch.path.join("missing")).metadata.is_err());
    }

    #[test]
    fn replaced_closed_and_misordered_properties_never_populate_a_dialog() {
        let mut state = Controller::default();
        let one = Request {
            lifetime: 1,
            paths: vec!["/one".into()],
        };
        let two = Request {
            lifetime: 2,
            paths: vec!["/two".into()],
        };
        state.begin(one.clone()).unwrap();
        let old = collect(&one, || true, read).unwrap();
        state.begin(two.clone()).unwrap();
        assert!(!state.apply(old));
        let new = collect(&two, || true, read).unwrap();
        assert!(state.apply(new.clone()));
        state.cancel(1);
        assert!(state.completion().is_some());
        state.cancel(2);
        assert!(!state.apply(new));
    }

    #[test]
    fn cancelled_metadata_work_stops_before_the_next_path_and_after_a_read() {
        let request = Request {
            lifetime: 1,
            paths: vec!["/one".into(), "/two".into()],
        };
        let active = std::cell::Cell::new(true);
        let mut reads = 0;
        assert!(collect(
            &request,
            || active.get(),
            |path| {
                reads += 1;
                active.set(false);
                read(path)
            }
        )
        .is_none());
        assert_eq!(reads, 1);
    }
}
