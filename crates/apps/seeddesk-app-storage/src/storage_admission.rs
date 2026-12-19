//! Reads admitted by the storage they wait on.
//!
//! A read of a folder or a picture can wait as long as its storage takes to
//! answer, and nothing can make the kernel give a stalled call back. So the
//! number of such calls that may be waiting at once is bounded by where they
//! wait, not by how many were asked for: every mounted filesystem, every
//! native remote place and one shared fallback for paths nothing can classify
//! is a [`Cell`], and each cell runs at most [`ACTIVE_PER_CELL`] operations.
//!
//! - A cell is chosen from the kernel's mount table without touching any
//!   storage, and an operation that would leave its cell through a link or
//!   another mount continues in the cell it leads to, or in the fallback,
//!   without holding a second place.
//! - Waiting work is one pending intent per owner and kind of work: a newer
//!   intent from the same owner replaces an older one that has not started,
//!   and never one belonging to another owner. Owners take turns.
//! - A started operation keeps its place until it actually returns. Moving
//!   on, cancelling or closing frees only what has not started.
//!
//! So storage that stops answering can hold at most two operations of its own
//! and delay later work on that same storage, while every other drive keeps
//! its own places. Workers are started only for waiting work and end once
//! their cell has nothing more, so an idle window keeps none.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

pub const ACTIVE_PER_CELL: usize = 2;

/// Keyed by device/type/source rather than mount ID or path so detached mount ID reuse isolates
/// cells and bind mounts share one.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Cell {
    Mount {
        device: Vec<u8>,
        fs_type: Vec<u8>,
        source: Vec<u8>,
    },
    Native {
        service: String,
        id: String,
    },
    Opaque,
    /// Work that reads no storage at all, such as preparing a listing
    /// already in memory: no stalled drive can hold its places.
    Memory,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// A local path, classified by the mount it lies on.
    Path(PathBuf),
    Native {
        service: String,
        id: String,
    },
    /// Something that could not be confined to one cell, such as a path
    /// that leads through a link: it waits in the shared fallback.
    Opaque,
    Memory,
}

/// Which waiting work a cell starts first. An explicit activation goes before
/// the listing being shown, which goes before filling in details.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Priority {
    Activation,
    Base,
    Enrichment,
}

pub enum Next {
    Done,
    Continue(Target, Step),
}

pub type Step = Box<dyn FnOnce(&Admitted) -> Next + Send>;

/// One owner of admitted work: a window's file list, a picture being opened.
/// Its generation says which of its intents are still wanted.
#[derive(Clone)]
pub struct Owner {
    state: Arc<OwnerState>,
}

struct OwnerState {
    id: u64,
    generation: AtomicU64,
    closed: AtomicBool,
}

static NEXT_OWNER: AtomicU64 = AtomicU64::new(1);

impl Owner {
    #[must_use]
    pub fn new() -> Self {
        Self {
            state: Arc::new(OwnerState {
                id: NEXT_OWNER.fetch_add(1, Ordering::Relaxed),
                generation: AtomicU64::new(1),
                closed: AtomicBool::new(false),
            }),
        }
    }

    #[must_use]
    pub fn generation(&self) -> u64 {
        self.state.generation.load(Ordering::Acquire)
    }

    /// Move on: everything this owner asked for before is no longer wanted.
    /// Its waiting intents are dropped; started ones finish where they are
    /// and their answers are ignored. Other owners are not touched.
    pub fn supersede(&self) -> u64 {
        let generation = self.state.generation.fetch_add(1, Ordering::AcqRel) + 1;
        runtime()
            .scheduler
            .lock()
            .unwrap()
            .forget_stale(self.state.id);
        generation
    }

    #[must_use]
    pub fn is_current(&self, generation: u64) -> bool {
        self.state.current(generation)
    }

    /// Whether an intent of `generation` is waiting because its cell is full.
    #[must_use]
    pub fn waiting(&self, generation: u64) -> bool {
        runtime()
            .scheduler
            .lock()
            .unwrap()
            .waiting(self.state.id, generation)
    }

    /// No more work for this owner. It never waits for started work.
    pub fn close(&self) {
        self.state.closed.store(true, Ordering::Release);
        self.supersede();
    }

    /// Ask for `step` to run in the cell `target` belongs to, under
    /// `generation`. A same-kind intent of this owner that has not started is
    /// replaced, except details, which are filled in by several at once.
    pub fn submit(&self, generation: u64, target: &Target, priority: Priority, step: Step) {
        if !self.state.current(generation) {
            return;
        }
        let (cell, anchor) = classify(target);
        let pending = Pending {
            owner: Arc::clone(&self.state),
            generation,
            priority,
            anchor,
            step,
        };
        runtime().submit(cell, pending);
    }
}

impl Default for Owner {
    fn default() -> Self {
        Self::new()
    }
}

impl OwnerState {
    fn current(&self, generation: u64) -> bool {
        !self.closed.load(Ordering::Acquire)
            && self.generation.load(Ordering::Acquire) == generation
    }
}

/// Runs one read of `path` in its cell; the receiver disconnects without an answer if superseded
/// before start or unstartable.
/// `work` receives an fd-held path via [`Admitted::reach`] in mounted cells (immune to later
/// link/mount swaps) or the raw path in fallback, plus `stop` to abort between steps.
pub fn read<T: Send + 'static>(
    owner: &Owner,
    path: PathBuf,
    work: impl FnOnce(&Stop, &Path) -> T + Send + 'static,
) -> std::sync::mpsc::Receiver<T> {
    let (send, receive) = std::sync::mpsc::channel();
    let generation = owner.generation();
    let target = Target::Path(path.clone());
    owner.submit(
        generation,
        &target,
        Priority::Base,
        Box::new(move |admitted: &Admitted| match admitted.reach(&path) {
            Reach::Held(held) => {
                let _ = send.send(work(admitted.stop(), &held.path()));
                Next::Done
            }
            Reach::Unconfined => {
                let _ = send.send(work(admitted.stop(), &path));
                Next::Done
            }
            Reach::Fallback => Next::Continue(
                Target::Opaque,
                Box::new(move |admitted: &Admitted| {
                    let _ = send.send(work(admitted.stop(), &path));
                    Next::Done
                }),
            ),
        }),
    );
    receive
}

pub enum Reach {
    /// Reached on the classified mount without following links or crossing mounts, verified against
    /// mount replacement; [`Held::path`] acts on that exact object.
    Held(Held),
    /// Not provably on this cell's mount (link, submount, replaced mount, or unreachable); work
    /// falls back to the shared fallback acting on the path itself.
    Fallback,
    /// A cell that confines nothing — the fallback itself or a native place:
    /// act on the path itself.
    Unconfined,
}

pub struct Held {
    descriptor: std::os::fd::OwnedFd,
}

impl Held {
    /// A name for exactly the held object, valid while this lives. Opening
    /// it reopens that object; listing it lists that directory.
    #[must_use]
    pub fn path(&self) -> PathBuf {
        use std::os::fd::AsRawFd;
        // descriptor-path: in-process storage workers reopen or list their own held object
        PathBuf::from(format!("/proc/self/fd/{}", self.descriptor.as_raw_fd()))
    }
}

pub struct Stop {
    owner: Arc<OwnerState>,
    generation: u64,
}

impl Stop {
    #[must_use]
    pub fn stopped(&self) -> bool {
        !self.owner.current(self.generation)
    }
}

pub struct Admitted {
    cell: Cell,
    anchor: Option<Anchor>,
    stop: Stop,
}

/// The mount a target was classified under: where it is mounted and which
/// mount it was, by the kernel's mount ID at that moment.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Anchor {
    point: PathBuf,
    mount: u64,
}

impl Admitted {
    #[must_use]
    pub fn stop(&self) -> &Stop {
        &self.stop
    }

    #[must_use]
    pub fn stopped(&self) -> bool {
        self.stop.stopped()
    }

    #[must_use]
    pub const fn cell(&self) -> &Cell {
        &self.cell
    }

    /// Walks `path` in this cell from the opened mount point without following links or crossing
    /// mounts, verifying mount and device still match classification.
    /// Returns [`Reach::Fallback`] on mount replacement, links, submounts, unreachable paths, or
    /// kernel query failure.
    #[must_use]
    pub fn reach(&self, path: &Path) -> Reach {
        let (
            Some(anchor),
            Cell::Mount {
                device,
                fs_type,
                source,
            },
        ) = (&self.anchor, &self.cell)
        else {
            return Reach::Unconfined;
        };
        reach_beneath(anchor, device, fs_type, source, path)
    }
}

fn pinned_mount_matches_cell(
    anchor: &Anchor,
    device: &[u8],
    fs_type: &[u8],
    source: &[u8],
    dev_major: u32,
    dev_minor: u32,
    read_table: impl FnOnce() -> Option<seeddesk_filesystem::mounts::MountTable>,
) -> bool {
    if format!("{dev_major}:{dev_minor}").as_bytes() == device {
        return true;
    }
    // Btrfs assigns each subvolume its own anonymous `0:<minor>` st_dev while
    // `/proc/self/mountinfo` reports the superblock's `0:<minor>` device.
    // While the caller holds an open `O_PATH` descriptor on `anchor.mount`,
    // the kernel cannot recycle that mount ID, so re-checking the mountinfo
    // row for `anchor.mount` proves the pinned mount still belongs to the
    // classified filesystem.
    if fs_type != b"btrfs" || dev_major != 0 {
        return false;
    }
    let Some(table) = read_table() else {
        return false;
    };
    table.mounts().iter().any(|mount| {
        mount.id == anchor.mount
            && mount.fs_type == fs_type
            && mount.device == device
            && mount.source == source
    })
}

fn reach_beneath(
    anchor: &Anchor,
    device: &[u8],
    fs_type: &[u8],
    source: &[u8],
    path: &Path,
) -> Reach {
    use rustix::fs::{openat2, statx, AtFlags, Mode, OFlags, ResolveFlags, StatxFlags, CWD};
    let Ok(rest) = path.strip_prefix(&anchor.point) else {
        return Reach::Fallback;
    };
    let Ok(base) = openat2(
        CWD,
        &anchor.point,
        OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
        ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_MAGICLINKS,
    ) else {
        return Reach::Fallback;
    };
    // The point may now hold another mount than the one classified: only the
    // same mount on the same device is this cell's.
    let Ok(seen) = statx(
        &base,
        "",
        AtFlags::EMPTY_PATH,
        StatxFlags::MNT_ID | StatxFlags::BASIC_STATS,
    ) else {
        return Reach::Fallback;
    };
    if seen.stx_mask & StatxFlags::MNT_ID.bits() == 0
        || seen.stx_mnt_id != anchor.mount
        || !pinned_mount_matches_cell(
            anchor,
            device,
            fs_type,
            source,
            seen.stx_dev_major,
            seen.stx_dev_minor,
            || seeddesk_filesystem::mounts::MountTable::read_native().ok(),
        )
    {
        return Reach::Fallback;
    }
    let rest = if rest.as_os_str().is_empty() {
        Path::new(".")
    } else {
        rest
    };
    match openat2(
        &base,
        rest,
        OFlags::PATH | OFlags::CLOEXEC,
        Mode::empty(),
        ResolveFlags::BENEATH
            | ResolveFlags::NO_XDEV
            | ResolveFlags::NO_SYMLINKS
            | ResolveFlags::NO_MAGICLINKS,
    ) {
        Ok(descriptor) => Reach::Held(Held { descriptor }),
        Err(_) => Reach::Fallback,
    }
}

/// The cell `target` waits in, and the mount it was found under, read from
/// the kernel's mount table alone.
fn classify(target: &Target) -> (Cell, Option<Anchor>) {
    let table = match target {
        Target::Path(_) => seeddesk_filesystem::mounts::MountTable::read_native().ok(),
        _ => None,
    };
    cell_for(table.as_ref(), target)
}

fn cell_for(
    table: Option<&seeddesk_filesystem::mounts::MountTable>,
    target: &Target,
) -> (Cell, Option<Anchor>) {
    match target {
        Target::Native { service, id } => (
            Cell::Native {
                service: service.clone(),
                id: id.clone(),
            },
            None,
        ),
        Target::Opaque => (Cell::Opaque, None),
        Target::Memory => (Cell::Memory, None),
        Target::Path(path) => table.and_then(|table| table.mount_for(path).ok()).map_or(
            (Cell::Opaque, None),
            |mount| {
                (
                    Cell::Mount {
                        device: mount.device.clone(),
                        fs_type: mount.fs_type.clone(),
                        source: mount.source.clone(),
                    },
                    Some(Anchor {
                        point: mount.mount_point.clone(),
                        mount: mount.id,
                    }),
                )
            },
        ),
    }
}

struct Pending {
    owner: Arc<OwnerState>,
    generation: u64,
    priority: Priority,
    anchor: Option<Anchor>,
    step: Step,
}

impl Pending {
    fn current(&self) -> bool {
        self.owner.current(self.generation)
    }
}

#[derive(Default)]
struct CellState {
    active: usize,
    queue: Vec<Pending>,
    last_owner: Option<u64>,
}

/// Which operation runs where, kept apart from threads so it can be tested
/// step by step.
#[derive(Default)]
struct Scheduler {
    cells: HashMap<Cell, CellState>,
}

impl Scheduler {
    /// Queue `pending` in `cell`; answers whether a new worker must start.
    fn submit(&mut self, cell: Cell, pending: Pending) -> bool {
        let state = self.cells.entry(cell).or_default();
        if pending.priority != Priority::Enrichment {
            state.queue.retain(|queued| {
                queued.owner.id != pending.owner.id || queued.priority != pending.priority
            });
        }
        state.queue.push(pending);
        if state.active < ACTIVE_PER_CELL {
            state.active += 1;
            true
        } else {
            false
        }
    }

    /// The next operation for a worker of `cell`, or none, in which case the
    /// worker has given its place back and must end.
    fn next_or_retire(&mut self, cell: &Cell) -> Option<Pending> {
        let state = self.cells.get_mut(cell)?;
        state.queue.retain(Pending::current);
        let chosen = state
            .queue
            .iter()
            .map(|pending| pending.priority)
            .min()
            .and_then(|best| {
                let last = state.last_owner;
                state
                    .queue
                    .iter()
                    .position(|pending| pending.priority == best && Some(pending.owner.id) != last)
                    .or_else(|| {
                        state
                            .queue
                            .iter()
                            .position(|pending| pending.priority == best)
                    })
            });
        match chosen {
            Some(index) => {
                let pending = state.queue.remove(index);
                state.last_owner = Some(pending.owner.id);
                Some(pending)
            }
            None => {
                state.active -= 1;
                if state.active == 0 {
                    self.cells.remove(cell);
                }
                None
            }
        }
    }

    /// A worker for `cell` could not be started: give its place back. With
    /// no worker left, what waited there is dropped and its owners hear that
    /// it ended unanswered, rather than waiting on a worker that never came.
    fn start_failed(&mut self, cell: &Cell) {
        let Some(state) = self.cells.get_mut(cell) else {
            return;
        };
        state.active -= 1;
        if state.active == 0 {
            self.cells.remove(cell);
        }
    }

    fn forget_stale(&mut self, owner: u64) {
        for state in self.cells.values_mut() {
            state
                .queue
                .retain(|pending| pending.owner.id != owner || pending.current());
        }
    }

    fn waiting(&self, owner: u64, generation: u64) -> bool {
        self.cells.values().any(|state| {
            state.active >= ACTIVE_PER_CELL
                && state
                    .queue
                    .iter()
                    .any(|pending| pending.owner.id == owner && pending.generation == generation)
        })
    }

    #[cfg(test)]
    fn active(&self, cell: &Cell) -> usize {
        self.cells.get(cell).map_or(0, |state| state.active)
    }
}

struct Runtime {
    scheduler: Mutex<Scheduler>,
}

fn runtime() -> &'static Runtime {
    static RUNTIME: OnceLock<Runtime> = OnceLock::new();
    RUNTIME.get_or_init(|| Runtime {
        scheduler: Mutex::new(Scheduler::default()),
    })
}

impl Runtime {
    fn submit(&'static self, cell: Cell, pending: Pending) {
        if !self.scheduler.lock().unwrap().submit(cell.clone(), pending) {
            return;
        }
        let worker_cell = cell.clone();
        let started = std::thread::Builder::new()
            .name("storage-read".into())
            .spawn(move || self.work(&worker_cell));
        if started.is_err() {
            self.scheduler.lock().unwrap().start_failed(&cell);
        }
    }

    fn work(&'static self, cell: &Cell) {
        loop {
            let Some(pending) = self.scheduler.lock().unwrap().next_or_retire(cell) else {
                return;
            };
            let Pending {
                owner,
                generation,
                priority,
                anchor,
                step,
            } = pending;
            let admitted = Admitted {
                cell: cell.clone(),
                anchor,
                stop: Stop {
                    owner: Arc::clone(&owner),
                    generation,
                },
            };
            // A step that panics has still returned: its place is free again.
            let next = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| step(&admitted)))
                .unwrap_or(Next::Done);
            if let Next::Continue(target, step) = next {
                if owner.current(generation) {
                    let (cell, anchor) = classify(&target);
                    self.submit(
                        cell,
                        Pending {
                            owner,
                            generation,
                            priority,
                            anchor,
                            step,
                        },
                    );
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "storage_admission/tests.rs"]
mod tests;
