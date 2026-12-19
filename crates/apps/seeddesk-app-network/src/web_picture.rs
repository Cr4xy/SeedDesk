//! Shared async picture loader with LRU memory/disk cache, negative caching until Loader::retry,
//! and stale-copy fallback on fetch failure.
//! Disk filenames use a version-stable address hash and verify the stored address on read to
//! prevent hash-collision mismatches.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime};

use crate::http::{self, Failure};
use crate::picture::{self, Limits, Picture, Unreadable};

/// How much decoded picture a loader keeps in memory unless it is told
/// otherwise: a few dozen photographs at the size a window shows them.
pub const MEMORY: usize = 48 * 1024 * 1024;

pub const DISK: u64 = 64 * 1024 * 1024;

/// The largest picture fetched unless told otherwise. A poster or a
/// photograph sized for a page is a few hundred kilobytes; this is a stop for
/// an address that answers with something else entirely.
pub const LARGEST: u64 = 8 * 1024 * 1024;

pub const KEPT_FOR: Duration = Duration::from_secs(30 * 24 * 60 * 60);

const MAGIC: &[u8; 8] = b"SDWPIC02";
const FETCH_TIME_BYTES: usize = 12;

/// The longest address kept on disk. One longer is fetched every time and
/// never written, because no service names a picture with a page of text.
const LONGEST_ADDRESS: usize = 4096;

#[derive(Clone, Debug)]
pub struct Config {
    pub client: http::Client,
    /// The directory copies are kept in, or nothing to keep none on disk.
    /// [`cache_directory`] names an app's own.
    pub cache: Option<PathBuf>,
    pub memory: usize,
    pub disk: u64,
    pub largest: u64,
    pub limits: Limits,
    /// The box every picture is scaled down to fit, keeping its shape; one
    /// smaller is kept as it is. Nothing keeps every picture at the size it
    /// arrived.
    pub fit: Option<(u32, u32)>,
    pub threads: usize,
    pub kept_for: Duration,
}

impl Config {
    #[must_use]
    pub fn new(client: http::Client) -> Self {
        Self {
            client,
            cache: None,
            memory: MEMORY,
            disk: DISK,
            largest: LARGEST,
            limits: Limits {
                max_edge: 8192,
                max_pixels: 16 * 1024 * 1024,
            },
            fit: None,
            threads: 2,
            kept_for: KEPT_FOR,
        }
    }

    #[must_use]
    pub fn cache(mut self, directory: impl Into<PathBuf>) -> Self {
        self.cache = Some(directory.into());
        self
    }

    #[must_use]
    pub fn cache_in(mut self, directory: Option<PathBuf>) -> Self {
        self.cache = directory;
        self
    }

    #[must_use]
    pub const fn memory(mut self, bytes: usize) -> Self {
        self.memory = bytes;
        self
    }

    #[must_use]
    pub const fn disk(mut self, bytes: u64) -> Self {
        self.disk = bytes;
        self
    }

    #[must_use]
    pub const fn largest(mut self, bytes: u64) -> Self {
        self.largest = bytes;
        self
    }

    #[must_use]
    pub const fn limits(mut self, limits: Limits) -> Self {
        self.limits = limits;
        self
    }

    #[must_use]
    pub const fn fit(mut self, width: u32, height: u32) -> Self {
        self.fit = Some((width, height));
        self
    }

    #[must_use]
    pub const fn threads(mut self, threads: usize) -> Self {
        self.threads = if threads == 0 { 1 } else { threads };
        self
    }

    #[must_use]
    pub const fn kept_for(mut self, kept_for: Duration) -> Self {
        self.kept_for = kept_for;
        self
    }
}

#[must_use]
pub fn cache_directory(name: &str) -> Option<PathBuf> {
    crate::homes::Home::Cache
        .app_directory(name)
        .map(|directory| directory.join("pictures"))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Trouble {
    Fetch(Failure),
    Picture(Unreadable),
}

impl fmt::Display for Trouble {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Fetch(failure) => write!(formatter, "the picture {failure}"),
            Self::Picture(unreadable) => {
                write!(formatter, "the picture is unreadable: {unreadable:?}")
            }
        }
    }
}

#[derive(Clone, Debug)]
pub struct Arrived {
    pub address: String,
    pub picture: Result<Arc<Picture>, Trouble>,
}

#[derive(Clone, Debug)]
pub enum Shown {
    Ready(Arc<Picture>),
    Loading,
    /// It could not be fetched or read, and is not asked for again until
    /// [`Loader::retry`].
    Unavailable,
    Unasked,
}

impl Shown {
    #[must_use]
    pub fn picture(&self) -> Option<&Picture> {
        match self {
            Self::Ready(picture) => Some(picture),
            _ => None,
        }
    }

    /// Maps Unasked to Loading because documents request figures lazily as they are painted.
    #[must_use]
    pub fn in_text(&self) -> crate::rich_text::Shown<'_> {
        match self {
            Self::Ready(picture) => crate::rich_text::Shown::Ready(picture),
            Self::Loading | Self::Unasked => crate::rich_text::Shown::Loading,
            Self::Unavailable => crate::rich_text::Shown::Unavailable,
        }
    }
}

#[derive(Debug)]
struct Held {
    picture: Arc<Picture>,
    bytes: usize,
    /// When it was last shown, on the loader's own count of showings.
    seen: u64,
}

#[derive(Debug, Default)]
struct State {
    held: HashMap<String, Held>,
    held_bytes: usize,
    /// The loader's count of showings, which orders what goes first.
    clock: u64,
    /// Asked for and not fetched yet, newest first.
    queue: VecDeque<String>,
    /// Asked for: queued, or being fetched now.
    pending: HashSet<String>,
    refused: HashMap<String, Trouble>,
    /// The pictures still wanted, when the window said; nothing says every
    /// picture asked for is.
    wanted: Option<HashSet<String>>,
    closed: bool,
}

impl State {
    /// Evicts LRU entries until within budget, never evicting the newly inserted picture.
    fn keep(&mut self, address: &str, picture: Arc<Picture>, budget: usize) {
        let bytes = size_of_picture(&picture);
        self.clock += 1;
        if let Some(old) = self.held.insert(
            address.to_owned(),
            Held {
                picture,
                bytes,
                seen: self.clock,
            },
        ) {
            self.held_bytes -= old.bytes;
        }
        self.held_bytes += bytes;
        while self.held_bytes > budget {
            let Some(oldest) = self
                .held
                .iter()
                .filter(|(kept, _)| kept.as_str() != address)
                .min_by_key(|(_, held)| held.seen)
                .map(|(kept, _)| kept.clone())
            else {
                break;
            };
            if let Some(gone) = self.held.remove(&oldest) {
                self.held_bytes -= gone.bytes;
            }
        }
    }

    fn take(&mut self) -> Option<String> {
        while let Some(address) = self.queue.pop_front() {
            let still = self
                .wanted
                .as_ref()
                .is_none_or(|wanted| wanted.contains(&address));
            if still && !self.held.contains_key(&address) {
                return Some(address);
            }
            self.pending.remove(&address);
        }
        None
    }
}

fn size_of_picture(picture: &Picture) -> usize {
    usize::try_from(picture.width())
        .unwrap_or(usize::MAX)
        .saturating_mul(usize::try_from(picture.height()).unwrap_or(usize::MAX))
        .saturating_mul(4)
}

struct Shared {
    config: Config,
    state: Mutex<State>,
    /// Serializes disk replacement, counting and pruning independently of UI state.
    disk_bytes: Mutex<Option<u64>>,
    work: Condvar,
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
    fn disk_bytes(&self) -> MutexGuard<'_, Option<u64>> {
        self.disk_bytes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

/// Fetches, decodes, and caches web pictures; dropping it stops worker threads once they finish any
/// in-flight picture.
pub struct Loader {
    shared: Arc<Shared>,
}

impl fmt::Debug for Loader {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Loader")
            .field("config", &self.shared.config)
            .finish_non_exhaustive()
    }
}

impl Loader {
    /// Start the loader's threads. Every picture that finishes is said to
    /// `arrived` — the channel the window's loop wakes on — and a thread
    /// whose `arrived` answers that nobody listens stops.
    #[must_use]
    pub fn spawn(
        config: Config,
        arrived: impl Fn(Arrived) -> bool + Send + Sync + 'static,
    ) -> Self {
        let threads = config.threads.max(1);
        let shared = Arc::new(Shared {
            config,
            state: Mutex::new(State::default()),
            disk_bytes: Mutex::new(None),
            work: Condvar::new(),
        });
        let arrived = Arc::new(arrived);
        for index in 0..threads {
            let shared = Arc::clone(&shared);
            let arrived = Arc::clone(&arrived);
            let started = std::thread::Builder::new()
                .name(format!("web-picture-{index}"))
                .spawn(move || run(&shared, arrived.as_ref()));
            if let Err(error) = started {
                // One thread fewer is a slower window, not a broken one.
                eprintln!("web pictures: cannot start a fetching thread: {error}");
            }
        }
        Self { shared }
    }

    /// The picture at `address` when it is here, counted as shown just now.
    #[must_use]
    pub fn picture(&self, address: &str) -> Option<Arc<Picture>> {
        let mut state = self.shared.state();
        state.clock += 1;
        let clock = state.clock;
        state.held.get_mut(address).map(|held| {
            held.seen = clock;
            Arc::clone(&held.picture)
        })
    }

    /// Where the picture at `address` stands, counted as shown just now when
    /// it is here.
    #[must_use]
    pub fn shown(&self, address: &str) -> Shown {
        if let Some(picture) = self.picture(address) {
            return Shown::Ready(picture);
        }
        let state = self.shared.state();
        if state.refused.contains_key(address) {
            Shown::Unavailable
        } else if state.pending.contains(address) {
            Shown::Loading
        } else {
            Shown::Unasked
        }
    }

    #[must_use]
    pub fn trouble(&self, address: &str) -> Option<Trouble> {
        self.shared.state().refused.get(address).cloned()
    }

    /// Ask for every picture in `addresses` that is not here, not being
    /// fetched and not refused, ahead of everything asked for before, in the
    /// order given.
    pub fn want<S: AsRef<str>>(&self, addresses: impl IntoIterator<Item = S>) {
        let mut state = self.shared.state();
        let mut fresh = Vec::new();
        for address in addresses {
            let address = address.as_ref();
            if let Some(wanted) = state.wanted.as_mut() {
                wanted.insert(address.to_owned());
            }
            if state.held.contains_key(address)
                || state.refused.contains_key(address)
                || fresh.iter().any(|kept: &String| kept == address)
            {
                continue;
            }
            if state.pending.contains(address) {
                if !state.queue.iter().any(|queued| queued == address) {
                    // Being fetched right now: it arrives without asking.
                    continue;
                }
                // Asked again: it moves to the front with the rest.
                state.queue.retain(|queued| queued != address);
            }
            fresh.push(address.to_owned());
        }
        if fresh.is_empty() {
            return;
        }
        for address in fresh.into_iter().rev() {
            state.pending.insert(address.clone());
            state.queue.push_front(address);
        }
        drop(state);
        self.shared.work.notify_all();
    }

    /// Prioritizes addresses like Loader::want and drops other queued-but-not-yet-started requests.
    /// Already-in-flight fetches still complete, and already-held decoded pictures remain until
    /// memory eviction.
    pub fn want_only<S: AsRef<str>>(&self, addresses: impl IntoIterator<Item = S>) {
        let addresses: Vec<String> = addresses
            .into_iter()
            .map(|address| address.as_ref().to_owned())
            .collect();
        {
            let mut state = self.shared.state();
            state.wanted = Some(addresses.iter().cloned().collect());
        }
        self.want(addresses);
    }

    /// Ask again for pictures that could not be shown: the one at `address`,
    /// or every one when nothing is named. They are fetched again the next
    /// time they are wanted.
    pub fn retry(&self, address: Option<&str>) {
        let mut state = self.shared.state();
        match address {
            Some(address) => {
                state.refused.remove(address);
            }
            None => state.refused.clear(),
        }
    }

    /// Let go of the picture at `address` in memory; its copy on disk stays.
    pub fn forget(&self, address: &str) {
        let mut state = self.shared.state();
        if let Some(gone) = state.held.remove(address) {
            state.held_bytes -= gone.bytes;
        }
    }

    #[must_use]
    pub fn held_bytes(&self) -> usize {
        self.shared.state().held_bytes
    }
}

#[cfg(any(test, feature = "test-support"))]
impl Loader {
    /// A loader that fetches nothing: what is asked of it stays queued for a
    /// test to look at ([`Loader::queued`]), and a picture arrives when the
    /// test hands it over ([`Loader::arrive`]).
    #[must_use]
    pub fn idle(config: Config) -> Self {
        Self {
            shared: Arc::new(Shared {
                config,
                state: Mutex::new(State::default()),
                disk_bytes: Mutex::new(None),
                work: Condvar::new(),
            }),
        }
    }

    /// The pictures asked for and not fetched yet, in the order they would
    /// be, leaving out those no longer wanted.
    #[must_use]
    pub fn queued(&self) -> Vec<String> {
        let state = self.shared.state();
        state
            .queue
            .iter()
            .filter(|address| {
                state
                    .wanted
                    .as_ref()
                    .is_none_or(|wanted| wanted.contains(*address))
            })
            .cloned()
            .collect()
    }

    pub fn arrive(&self, address: &str, picture: Picture) {
        let mut state = self.shared.state();
        state.queue.retain(|queued| queued != address);
        state.pending.remove(address);
        state.refused.remove(address);
        let budget = self.shared.config.memory;
        state.keep(address, Arc::new(picture), budget);
    }

    pub fn refuse(&self, address: &str, trouble: Trouble) {
        let mut state = self.shared.state();
        state.queue.retain(|queued| queued != address);
        state.pending.remove(address);
        state.refused.insert(address.to_owned(), trouble);
    }
}

impl Drop for Loader {
    fn drop(&mut self) {
        self.shared.state().closed = true;
        self.shared.work.notify_all();
    }
}

fn run(shared: &Shared, arrived: &(impl Fn(Arrived) -> bool + ?Sized)) {
    loop {
        let address = {
            let mut state = shared.state();
            loop {
                if state.closed {
                    return;
                }
                if let Some(address) = state.take() {
                    break address;
                }
                state = shared
                    .work
                    .wait(state)
                    .unwrap_or_else(PoisonError::into_inner);
            }
        };
        let picture = load(shared, &address).map(Arc::new);
        {
            let mut state = shared.state();
            state.pending.remove(&address);
            match &picture {
                Ok(picture) => {
                    state.refused.remove(&address);
                    state.keep(&address, Arc::clone(picture), shared.config.memory);
                }
                Err(trouble) => {
                    state.refused.insert(address.clone(), trouble.clone());
                }
            }
        }
        if !arrived(Arrived { address, picture }) {
            return;
        }
    }
}

/// The picture at `address`: from a copy on disk when there is a fresh one,
/// fetched otherwise, and from a stale copy when the fetch fails.
fn load(shared: &Shared, address: &str) -> Result<Picture, Trouble> {
    load_with(shared, address, SystemTime::now, || {
        shared
            .config
            .client
            .get(address)
            .limit(shared.config.largest)
            .accept("image/*")
            .bytes()
    })
}

fn fresh(fetched: Option<SystemTime>, now: SystemTime, kept_for: Duration) -> bool {
    kept_for == Duration::MAX
        || fetched.is_some_and(|fetched| {
            fetched > now || now.duration_since(fetched).is_ok_and(|age| age <= kept_for)
        })
}

fn load_with(
    shared: &Shared,
    address: &str,
    now: impl Fn() -> SystemTime,
    fetch: impl FnOnce() -> Result<Vec<u8>, crate::http::Failure>,
) -> Result<Picture, Trouble> {
    let config = &shared.config;
    let file = config
        .cache
        .as_deref()
        .filter(|_| address.len() <= LONGEST_ADDRESS)
        .map(|directory| directory.join(file_name(address)));
    let most = ((MAGIC.len() + 4 + LONGEST_ADDRESS + FETCH_TIME_BYTES) as u64)
        .saturating_add(config.largest);
    let kept = file
        .as_deref()
        .and_then(|file| read_copy(file, address, most));
    let mut stale = None;
    if let Some((bytes, modified)) = kept {
        let fresh = fresh(modified, now(), config.kept_for);
        match decode(config, &bytes) {
            Ok(picture) if fresh => {
                if let Some(file) = file.as_deref() {
                    touch(file, now());
                }
                return Ok(picture);
            }
            Ok(picture) => stale = Some(picture),
            // A copy that does not decode is no copy at all.
            Err(_) => {
                if let Some(file) = file.as_deref() {
                    let _ = fs::remove_file(file);
                }
            }
        }
    }
    let fetched = fetch();
    let bytes = match fetched {
        Ok(bytes) => bytes,
        Err(failure) => return stale.ok_or(Trouble::Fetch(failure)),
    };
    let picture = decode(config, &bytes).map_err(Trouble::Picture)?;
    if let (Some(file), Some(directory)) = (file.as_deref(), config.cache.as_deref()) {
        write_copy(shared, directory, file, address, &bytes, now());
    }
    Ok(picture)
}

fn decode(config: &Config, bytes: &[u8]) -> Result<Picture, Unreadable> {
    let picture = picture::decode(bytes, config.limits)?;
    Ok(match config.fit {
        Some((width, height)) => picture.fitted_within(
            i32::try_from(width).unwrap_or(i32::MAX),
            i32::try_from(height).unwrap_or(i32::MAX),
        ),
        None => picture,
    })
}

/// 64-bit FNV-1a hex hash (chosen over DefaultHasher for cross-version disk cache stability).
fn file_name(address: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in address.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}.picture")
}

/// Returns bytes and immutable fetch timestamp (separate from mtime used for LRU).
/// Returns None if missing, oversized (> most), wrong magic, or stored address mismatches (hash
/// collision).
fn read_copy(file: &Path, address: &str, most: u64) -> Option<(Vec<u8>, Option<SystemTime>)> {
    let metadata = fs::symlink_metadata(file).ok()?;
    if !metadata.is_file() || metadata.len() > most {
        return None;
    }
    let mut contents = Vec::new();
    std::io::Read::read_to_end(
        &mut std::io::Read::take(fs::File::open(file).ok()?, most),
        &mut contents,
    )
    .ok()?;
    let rest = contents.strip_prefix(MAGIC.as_slice())?;
    let (length, rest) = rest.split_first_chunk::<4>()?;
    let length = usize::try_from(u32::from_le_bytes(*length)).ok()?;
    if rest.len() < length || &rest[..length] != address.as_bytes() {
        return None;
    }
    let rest = &rest[length..];
    let (seconds, rest) = rest.split_first_chunk::<8>()?;
    let (nanos, rest) = rest.split_first_chunk::<4>()?;
    let nanos = u32::from_le_bytes(*nanos);
    if nanos >= 1_000_000_000 {
        return None;
    }
    let fetched =
        SystemTime::UNIX_EPOCH.checked_add(Duration::new(u64::from_le_bytes(*seconds), nanos))?;
    Some((rest.to_vec(), Some(fetched)))
}

/// Mark `file` as used just now, which keeps it from being given back
/// before copies nobody has used for longer.
fn touch(file: &Path, now: SystemTime) {
    if let Ok(opened) = fs::File::options().write(true).open(file) {
        let _ = opened.set_modified(now);
    }
}

/// Keep `bytes` for `address` in `file`, then give back the copies used
/// longest ago until the directory fits [`Config::disk`]. A copy that cannot
/// be written costs the next showing a fetch, and nothing else.
fn write_copy(
    shared: &Shared,
    directory: &Path,
    file: &Path,
    address: &str,
    bytes: &[u8],
    fetched: SystemTime,
) {
    let Ok(fetched) = fetched.duration_since(SystemTime::UNIX_EPOCH) else {
        return;
    };
    let mut disk_bytes = shared.disk_bytes();
    let replaced = fs::symlink_metadata(file)
        .ok()
        .filter(|m| m.is_file())
        .map_or(0, |m| m.len());
    let length = u32::try_from(address.len()).unwrap_or(u32::MAX);
    let mut contents =
        Vec::with_capacity(MAGIC.len() + 4 + address.len() + FETCH_TIME_BYTES + bytes.len());
    contents.extend_from_slice(MAGIC);
    contents.extend_from_slice(&length.to_le_bytes());
    contents.extend_from_slice(address.as_bytes());
    contents.extend_from_slice(&fetched.as_secs().to_le_bytes());
    contents.extend_from_slice(&fetched.subsec_nanos().to_le_bytes());
    contents.extend_from_slice(bytes);
    let written =
        fs::create_dir_all(directory).and_then(|()| seeddesk_atomic_file::write(file, &contents));
    if let Err(error) = written {
        eprintln!("web pictures: cannot keep a copy: {error}");
        return;
    }
    let budget = shared.config.disk;
    let total = match *disk_bytes {
        Some(total) => total
            .saturating_sub(replaced)
            .saturating_add(contents.len() as u64),
        None => {
            #[cfg(test)]
            observe_disk_accounting(shared);
            directory_bytes(directory)
        }
    };
    *disk_bytes = Some(if total > budget {
        #[cfg(test)]
        observe_disk_accounting(shared);
        prune(directory, budget, file)
    } else {
        total
    });
}

#[cfg(test)]
type DiskObserver = Box<dyn Fn(&Shared)>;

#[cfg(test)]
thread_local! {
    static DISK_OBSERVER: std::cell::RefCell<Option<DiskObserver>> = const { std::cell::RefCell::new(None) };
}
#[cfg(test)]
fn observe_disk_accounting(shared: &Shared) {
    DISK_OBSERVER.with(|observer| {
        if let Some(observer) = observer.borrow().as_ref() {
            observer(shared);
        }
    });
}

fn copies(directory: &Path) -> Vec<(PathBuf, u64, SystemTime)> {
    let Ok(entries) = fs::read_dir(directory) else {
        return Vec::new();
    };
    entries
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let path = entry.path();
            if path.extension().and_then(|extension| extension.to_str()) != Some("picture") {
                return None;
            }
            let metadata = fs::symlink_metadata(&path).ok()?;
            metadata.is_file().then(|| {
                (
                    path,
                    metadata.len(),
                    metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH),
                )
            })
        })
        .collect()
}

fn directory_bytes(directory: &Path) -> u64 {
    copies(directory).iter().map(|(_, bytes, _)| bytes).sum()
}

fn prune(directory: &Path, budget: u64, keep: &Path) -> u64 {
    let mut copies = copies(directory);
    copies.sort_by_key(|(_, _, used)| *used);
    let mut total: u64 = copies.iter().map(|(_, bytes, _)| bytes).sum();
    for (path, bytes, _) in copies {
        if total <= budget {
            break;
        }
        if path == keep {
            continue;
        }
        if fs::remove_file(&path).is_ok() {
            total = total.saturating_sub(bytes);
        }
    }
    total
}

#[cfg(test)]
mod tests;
