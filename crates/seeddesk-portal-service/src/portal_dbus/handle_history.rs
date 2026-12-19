//! Exact one-use paths, with bounded resident history and owner-scoped spill.
//!
//! Tokens are part of the public ABI: a spent path cannot be recycled while
//! its unique bus sender exists. Large histories therefore move to anonymous
//! files, never a probabilistic filter or an admission quota. All file work
//! runs on a dedicated helper thread, outside desktop/session dispatch.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io,
    os::unix::fs::{DirBuilderExt, FileExt},
    path::{Path, PathBuf},
    sync::{mpsc, Mutex},
    thread,
};

const RESIDENT_PATHS: usize = 1024;

/// The memory-only implementation keeps existing interface fixtures small.
pub trait HandleSet {
    fn contains(&self, path: &str) -> bool;
    fn insert(&mut self, path: String) -> bool;
}
impl HandleSet for BTreeSet<String> {
    fn contains(&self, path: &str) -> bool {
        BTreeSet::contains(self, path)
    }
    fn insert(&mut self, path: String) -> bool {
        BTreeSet::insert(self, path)
    }
}

#[derive(Default)]
pub struct History(Mutex<State>);

#[derive(Default)]
struct State {
    recent: BTreeSet<String>,
    worker: Option<Worker>,
    failure: Option<String>,
    directory: Option<PathBuf>,
}

impl History {
    #[cfg(test)]
    fn at(directory: PathBuf) -> Self {
        Self(Mutex::new(State {
            directory: Some(directory),
            ..State::default()
        }))
    }

    pub fn take_error(&self) -> Option<String> {
        self.0.lock().unwrap().failure.take()
    }

    pub fn retire_sender(&mut self, sender: &str) {
        let owner = crate::dbus_endpoint::sanitize_sender_dots(sender);
        let state = self.0.get_mut().unwrap();
        state.recent.retain(|path| path_owner(path) != owner);
        if let Some(worker) = &state.worker {
            // A unique name cannot return on this bus. Late worker answers
            // are already fenced by their request's cancellation ownership.
            match worker.call(Operation::Retire(owner)) {
                Ok(true) => state.worker = None,
                Ok(false) => (),
                Err(error) => eprintln!("portal_handle_history_cleanup_failed error={error}"),
            }
        }
    }

    pub fn clear(&mut self) {
        *self.0.get_mut().unwrap() = State::default();
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        let state = self.0.lock().unwrap();
        state.recent.is_empty()
            && state
                .worker
                .as_ref()
                .is_none_or(|worker| worker.call(Operation::IsEmpty).unwrap())
    }

    pub fn extend(&mut self, paths: impl IntoIterator<Item = String>) {
        for path in paths {
            self.insert(path);
        }
    }
}

impl HandleSet for History {
    fn contains(&self, path: &str) -> bool {
        let mut state = self.0.lock().unwrap();
        let result = (|| {
            state.spill_if_needed()?;
            if state.recent.contains(path) {
                return Ok(true);
            }
            state.worker.as_ref().map_or(Ok(false), |worker| {
                worker.call(Operation::Contains(path.to_owned()))
            })
        })();
        match result {
            Ok(used) => used,
            Err(error) => {
                // Fail closed. The dispatcher replaces the ordinary duplicate
                // error with an explicit storage failure before returning it.
                state.failure = Some(error.to_string());
                true
            }
        }
    }

    fn insert(&mut self, path: String) -> bool {
        let state = self.0.get_mut().unwrap();
        // Availability checks spill before admitting work. Insertion itself
        // cannot fail after another interface has started its worker. One
        // CreateSession may add two identities after those checks.
        state.recent.insert(path)
    }
}

impl State {
    fn spill_if_needed(&mut self) -> io::Result<()> {
        if self.recent.len() < RESIDENT_PATHS {
            return Ok(());
        }
        if self.worker.is_none() {
            let directory = self.directory.clone().map_or_else(
                || {
                    seeddesk_printing::cache_directory("seeddesk-desktop/portal-handles")
                        .map_err(|error| io::Error::other(error.to_string()))
                },
                Ok,
            )?;
            self.worker = Some(Worker::start(directory)?);
        }
        let worker = self.worker.as_ref().unwrap();
        let mut owners = BTreeMap::<String, Vec<String>>::new();
        for path in &self.recent {
            owners
                .entry(path_owner(path).into())
                .or_default()
                .push(path.clone());
        }
        for (owner, paths) in owners {
            worker.call(Operation::Spill(owner, paths.clone()))?;
            for path in paths {
                self.recent.remove(&path);
            }
        }
        Ok(())
    }
}

fn path_owner(path: &str) -> &str {
    // .../request/SENDER/TOKEN and .../session/SENDER/TOKEN share one owner.
    path.rsplit('/').nth(1).unwrap_or("")
}

enum Operation {
    Contains(String),
    Spill(String, Vec<String>),
    Retire(String),
    #[cfg(test)]
    IsEmpty,
}
type Job = (Operation, mpsc::SyncSender<io::Result<bool>>);
struct Worker {
    jobs: Option<mpsc::SyncSender<Job>>,
    thread: Option<thread::JoinHandle<()>>,
}
impl Worker {
    fn start(directory: PathBuf) -> io::Result<Self> {
        let (jobs, arrived) = mpsc::sync_channel::<Job>(0);
        let thread = thread::Builder::new()
            .name("portal-handles".into())
            .spawn(move || {
                let mut owners = BTreeMap::<String, Ledger>::new();
                while let Ok((operation, answer)) = arrived.recv() {
                    let result = match operation {
                        Operation::Contains(path) => owners
                            .get(path_owner(&path))
                            .map_or(Ok(false), |ledger| ledger.contains(&path)),
                        Operation::Spill(owner, paths) => owners
                            .entry(owner)
                            .or_default()
                            .spill(&paths, &directory)
                            .map(|()| false),
                        Operation::Retire(owner) => {
                            owners.remove(&owner);
                            Ok(owners.is_empty())
                        }
                        #[cfg(test)]
                        Operation::IsEmpty => Ok(owners.is_empty()),
                    };
                    let _ = answer.send(result);
                }
            })?;
        Ok(Self {
            jobs: Some(jobs),
            thread: Some(thread),
        })
    }

    fn call(&self, operation: Operation) -> io::Result<bool> {
        let (answer, arrived) = mpsc::sync_channel(0);
        self.jobs
            .as_ref()
            .unwrap()
            .send((operation, answer))
            .map_err(|_| io::Error::other("portal handle worker stopped"))?;
        arrived
            .recv()
            .map_err(|_| io::Error::other("portal handle worker stopped"))?
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        self.jobs.take();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Binary levels retain at most one sorted run of each size. Membership is
/// indexed, and merging holds only two records plus one output at a time.
#[derive(Default)]
struct Ledger {
    levels: Vec<Option<Run>>,
    #[cfg(test)]
    written: u64,
}
impl Ledger {
    fn contains(&self, path: &str) -> io::Result<bool> {
        for run in self.levels.iter().flatten() {
            if run.contains(path)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn spill(&mut self, paths: &[String], directory: &Path) -> io::Result<()> {
        let mut merged = Run::from_sorted(paths, directory)?;
        #[cfg(test)]
        let mut written = merged.end;
        let mut level = 0;
        while let Some(Some(run)) = self.levels.get(level) {
            merged = Run::merge(run, &merged, directory)?;
            #[cfg(test)]
            {
                written += merged.end;
            }
            level += 1;
        }
        // Commit only after every write succeeded; failures keep every old
        // run intact and the caller retains its complete in-memory batch.
        if self.levels.len() <= level {
            self.levels.resize_with(level + 1, || None);
        }
        for old in &mut self.levels[..level] {
            *old = None;
        }
        self.levels[level] = Some(merged);
        #[cfg(test)]
        {
            self.written += written;
        }
        Ok(())
    }
}

struct Run {
    file: File,
    count: u64,
    end: u64,
    longest: usize,
    #[cfg(test)]
    reads: std::cell::Cell<usize>,
}
impl Run {
    fn new(count: u64, directory: &Path) -> io::Result<Self> {
        // Use the account's cache filesystem rather than its runtime tmpfs.
        // Anonymous files disappear even if the portal helper is killed.
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(directory)?;
        let file = tempfile::tempfile_in(directory)?;
        let end = count
            .checked_mul(8)
            .ok_or_else(|| io::Error::other("portal history offset overflow"))?;
        file.set_len(end)?;
        Ok(Self {
            file,
            count,
            end,
            longest: 0,
            #[cfg(test)]
            reads: std::cell::Cell::new(0),
        })
    }

    fn from_sorted(paths: &[String], directory: &Path) -> io::Result<Self> {
        let mut run = Self::new(paths.len() as u64, directory)?;
        for (index, path) in paths.iter().enumerate() {
            run.push(index as u64, path)?;
        }
        Ok(run)
    }

    fn push(&mut self, index: u64, path: &str) -> io::Result<()> {
        self.longest = self.longest.max(path.len());
        let length = u32::try_from(path.len())
            .map_err(|_| io::Error::other("portal history record overflow"))?;
        self.file.write_all_at(&self.end.to_le_bytes(), index * 8)?;
        self.file.write_all_at(&length.to_le_bytes(), self.end)?;
        self.file.write_all_at(path.as_bytes(), self.end + 4)?;
        self.end = self
            .end
            .checked_add(4 + u64::from(length))
            .ok_or_else(|| io::Error::other("portal history offset overflow"))?;
        Ok(())
    }

    fn record(&self, index: u64) -> io::Result<String> {
        #[cfg(test)]
        self.reads.set(self.reads.get() + 1);
        let mut offset = [0; 8];
        self.file.read_exact_at(&mut offset, index * 8)?;
        let offset = u64::from_le_bytes(offset);
        let mut length = [0; 4];
        self.file.read_exact_at(&mut length, offset)?;
        let length = u32::from_le_bytes(length) as usize;
        if length > self.longest
            || offset
                .checked_add(4 + length as u64)
                .is_none_or(|end| end > self.end)
        {
            return Err(io::Error::other("portal history record is invalid"));
        }
        let mut path = vec![0; length];
        self.file.read_exact_at(&mut path, offset + 4)?;
        String::from_utf8(path).map_err(|error| io::Error::other(error.to_string()))
    }

    fn contains(&self, path: &str) -> io::Result<bool> {
        let (mut low, mut high) = (0, self.count);
        while low < high {
            let middle = low + (high - low) / 2;
            match self.record(middle)?.as_str().cmp(path) {
                std::cmp::Ordering::Equal => return Ok(true),
                std::cmp::Ordering::Less => low = middle + 1,
                std::cmp::Ordering::Greater => high = middle,
            }
        }
        Ok(false)
    }

    fn merge(left: &Self, right: &Self, directory: &Path) -> io::Result<Self> {
        let count = left
            .count
            .checked_add(right.count)
            .ok_or_else(|| io::Error::other("portal history record overflow"))?;
        let mut result = Self::new(count, directory)?;
        let (mut a, mut b) = (0, 0);
        let mut x = (a < left.count).then(|| left.record(a)).transpose()?;
        let mut y = (b < right.count).then(|| right.record(b)).transpose()?;
        for index in 0..count {
            if x.as_ref()
                .is_some_and(|x| y.as_ref().is_none_or(|y| x <= y))
            {
                result.push(index, x.as_ref().unwrap())?;
                a += 1;
                x = (a < left.count).then(|| left.record(a)).transpose()?;
            } else {
                result.push(index, y.as_ref().unwrap())?;
                b += 1;
                y = (b < right.count).then(|| right.record(b)).transpose()?;
            }
        }
        Ok(result)
    }
}

#[cfg(test)]
mod tests;
