//! Bounded, conservative recovery for filesystem operations. All callers run
//! on the file worker. Names remain bytes; publication never replaces a name.
use std::collections::{HashMap, VecDeque};
use std::fs::{self, File};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::explorer_locale::{self as ui, Presented};

use rustix::fs::{open, Mode, OFlags};

/// An atomic move with no replacement, including dangling symlinks.
pub use seeddesk_app_services::files::relocate;

pub(crate) fn rename_exclusive(from: &Path, to: &Path) -> rustix::io::Result<()> {
    seeddesk_filesystem::rename_exclusive(from, to)
}

/// Resolve the parent, never the final component (which may be a symlink).
pub fn absolute(path: &Path) -> Result<PathBuf, String> {
    let name = path
        .file_name()
        .ok_or("The filesystem root cannot be moved.")?;
    let parent = path
        .parent()
        .ok_or("That location has no parent directory.")?;
    let parent = fs::canonicalize(parent)
        .map_err(|e| format!("Could not open {}: {e}", parent.display()))?;
    Ok(parent.join(name))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Identity {
    dev: u64,
    ino: u64,
    mode: u32,
    size: u64,
    mtime: (i64, i64),
    ctime: (i64, i64),
}
impl Identity {
    pub fn read(path: &Path) -> Result<Self, String> {
        Self::read_as(path, path)
    }
    pub(crate) fn read_as(path: &Path, label: &Path) -> Result<Self, String> {
        let m = fs::symlink_metadata(path)
            .map_err(|e| format!("Could not inspect {}: {e}", label.display()))?;
        Ok(Self::of(&m))
    }
    pub(crate) fn of(m: &fs::Metadata) -> Self {
        Self {
            dev: m.dev(),
            ino: m.ino(),
            mode: m.mode(),
            size: m.size(),
            mtime: (m.mtime(), m.mtime_nsec()),
            ctime: (m.ctime(), m.ctime_nsec()),
        }
    }
    pub fn same_object(&self, other: &Self) -> bool {
        self.dev == other.dev && self.ino == other.ino && self.mode == other.mode
    }
}

/// The most operations Undo remembers in one window.
const MAX_HISTORY: usize = 32;
/// Descriptors left for everything else File Explorer opens.
const RESERVED_DESCRIPTORS: u64 = 256;
/// The highest soft descriptor limit Undo raises the process to.
const DESCRIPTOR_CEILING: u64 = 65_536;

/// Hold an O_PATH descriptor while the record stands so deleting the item cannot let a new file
/// reuse its inode.
#[derive(Debug)]
pub struct Snapshot {
    root: Identity,
    _held: File,
}
impl Snapshot {
    pub fn read(path: &Path) -> Result<Self, String> {
        let held: File = open(
            path,
            OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|e| e.to_string())?
        .into();
        Self::held(held)
    }
    /// The item an operation already holds open, observed through that hold.
    /// This performs no path lookup.
    pub(crate) fn held(held: File) -> Result<Self, String> {
        let root = Identity::of(&held.metadata().map_err(|e| e.to_string())?);
        Ok(Self { root, _held: held })
    }
    pub fn check(&self, path: &Path) -> Result<(), Presented> {
        let now = fs::symlink_metadata(path).map_err(|error| {
            ui::format_presented(
                "undo.item.gone",
                &[("name", &path.display().to_string())],
                "undo.item.gone.detail",
                format!("{}\n{error}", path.display()),
            )
        })?;
        if !self.root.same_object(&Identity::of(&now)) {
            return Err(ui::format_presented(
                "undo.item.replaced",
                &[("name", &path.display().to_string())],
                "undo.item.replaced.detail",
                path.display().to_string(),
            ));
        }
        Ok(())
    }
    fn after_move(self, path: &Path) -> Result<Self, String> {
        if !self.root.same_object(&Identity::read(path)?) {
            return Err("The item changed while it was moving; no Undo record was kept. It remains at the destination.".into());
        }
        Ok(self)
    }
}

pub struct Prepared {
    original: PathBuf,
    before: Snapshot,
    parent: Identity,
    parent_handle: Arc<File>,
}

#[derive(Debug)]
pub struct Record {
    pub original: PathBuf,
    pub current: PathBuf,
    pub snapshot: Snapshot,
    parent: Identity,
    /// Shared by every record of a batch whose item came from the same folder.
    parent_handle: Arc<File>,
    pub trash: Option<crate::trash::Item>,
    retained_copy: Option<PathBuf>,
    /// A copy made here: Undo puts it in Trash, where it can still be found, and never deletes it.
    landed: bool,
    /// A part of undoing another record, which is not an item of its own to count.
    auxiliary: bool,
}
impl Record {
    pub fn prepare(path: &Path) -> Result<Prepared, String> {
        let path = absolute(path)?;
        let parent_path = path.parent().ok_or("No parent directory")?;
        let parent_handle: File = open(
            parent_path,
            OFlags::PATH | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|e| format!("Could not hold the original parent directory for Undo: {e}"))?
        .into();
        let parent = Identity::of(&parent_handle.metadata().map_err(|e| e.to_string())?);
        let before = Snapshot::read(&path)?;
        Ok(Prepared {
            original: path,
            before,
            parent,
            parent_handle: Arc::new(parent_handle),
        })
    }
    pub fn finish(
        prepared: Prepared,
        current: PathBuf,
        trash: Option<crate::trash::Item>,
    ) -> Result<Self, String> {
        let Prepared {
            original,
            before,
            parent,
            parent_handle,
        } = prepared;
        let snapshot = before.after_move(&current)?;
        Ok(Self {
            original,
            current,
            snapshot,
            parent,
            parent_handle,
            trash,
            retained_copy: None,
            landed: false,
            auxiliary: false,
        })
    }
    /// Build source recovery from held descriptors, leaving the published
    /// copy alone when the original is restored.
    pub(crate) fn from_verified_trash(
        original: PathBuf,
        parent_handle: File,
        snapshot: Snapshot,
        trash: crate::trash::Item,
        copy: PathBuf,
    ) -> Result<Self, String> {
        let parent = Identity::of(&parent_handle.metadata().map_err(|e| e.to_string())?);
        Ok(Self {
            original,
            current: trash.entry.path.clone(),
            snapshot,
            parent,
            parent_handle: Arc::new(parent_handle),
            trash: Some(trash),
            retained_copy: Some(copy),
            landed: false,
            auxiliary: false,
        })
    }
    /// What stood where a new item went, now in Trash. Undone after the new item is gone again.
    pub(crate) fn displaced(
        original: PathBuf,
        parent_handle: File,
        item: File,
        trash: crate::trash::Item,
    ) -> Result<Self, String> {
        let parent = Identity::of(&parent_handle.metadata().map_err(|e| e.to_string())?);
        Ok(Self {
            original,
            current: trash.entry.path.clone(),
            snapshot: Snapshot::held(item)?,
            parent,
            parent_handle: Arc::new(parent_handle),
            trash: Some(trash),
            retained_copy: None,
            landed: false,
            auxiliary: true,
        })
    }
    /// A new item an operation made at `path`.
    pub(crate) fn landed(path: &Path) -> Result<Self, String> {
        let prepared = Self::prepare(path)?;
        let current = prepared.original.clone();
        Ok(Self {
            landed: true,
            ..Self::finish(prepared, current, None)?
        })
    }
    /// The same record, not counted as an item of its own.
    pub(crate) fn into_part(self) -> Self {
        Self {
            auxiliary: true,
            ..self
        }
    }
    /// The same record, where Undo takes the published copy away as well.
    pub(crate) fn without_copy(self) -> Self {
        Self {
            retained_copy: None,
            ..self
        }
    }
    pub fn undo(&self) -> Result<Option<Presented>, Presented> {
        self.snapshot.check(&self.current)?;
        let parent = self
            .original
            .parent()
            .ok_or_else(|| Presented::from(ui::owned("undo.parent.missing", &[])))?;
        let shown = parent.display().to_string();
        let replaced = || {
            ui::format_presented(
                "undo.parent.replaced",
                &[("name", &shown)],
                "undo.parent.replaced.detail",
                shown.clone(),
            )
        };
        let now = fs::symlink_metadata(parent).map_err(|_| replaced())?;
        if !self.parent.same_object(&Identity::of(&now)) {
            return Err(replaced());
        }
        if self.landed {
            let item = crate::trash::put_presented(&self.current)?;
            return Ok(item.problem_source());
        }
        if let Some(item) = &self.trash {
            let mut warning = crate::trash::restore_presented(item, None)?.warning_presentation;
            if let Some(copy) = &self.retained_copy {
                let words = ui::format_presented(
                    "undo.copy.kept",
                    &[("name", &copy.display().to_string())],
                    "undo.copy.kept.detail",
                    copy.display().to_string(),
                );
                warning = Some(match warning {
                    Some(prior) => ui::combine(prior, words),
                    None => words,
                });
            }
            return Ok(warning);
        }
        rename_exclusive(&self.current, &self.original).map_err(|error| {
            let shown = self.original.display().to_string();
            if error == rustix::io::Errno::EXIST {
                ui::format_presented(
                    "undo.original.taken",
                    &[("name", &shown)],
                    "undo.original.taken.detail",
                    shown.clone(),
                )
            } else {
                Presented::with_detail(
                    ui::owned("undo.move.failed", &[]),
                    format!(
                        "{}\n{}\n{error}",
                        self.current.display(),
                        self.original.display()
                    ),
                )
            }
        })?;
        Ok(None)
    }
}

/// Descriptors a run of records holds open: one for each item, and one for
/// each folder they came from.
fn held_by<'a>(records: impl IntoIterator<Item = &'a Record>) -> usize {
    let mut parents = std::collections::HashSet::new();
    let mut items = 0;
    for record in records {
        items += 1;
        parents.insert(Arc::as_ptr(&record.parent_handle));
    }
    items + parents.len()
}

/// Raise soft descriptor limit within hard limit for large undo batches; spawned apps restore
/// original limit via descriptor_limit.
fn descriptor_room(wanted: usize) -> usize {
    use seeddesk_tool_sandbox::descriptor_limit;
    let room = |soft: u64| {
        usize::try_from(soft.saturating_sub(RESERVED_DESCRIPTORS)).unwrap_or(usize::MAX)
    };
    let soft = rustix::process::getrlimit(rustix::process::Resource::Nofile)
        .current
        .unwrap_or(u64::MAX);
    if room(soft) >= wanted {
        return room(soft);
    }
    room(descriptor_limit::raise(DESCRIPTOR_CEILING).unwrap_or(soft))
}

/// Undo records for one in-flight operation; each item is reserved before opening so older
/// operations evict first.
/// This batch's earliest records are dropped only when it alone needs more room than the process
/// can give.
#[derive(Debug, Default)]
pub struct Batch {
    records: VecDeque<Record>,
    parents: HashMap<(u64, u64), Arc<File>>,
    history_held: Option<usize>,
    room: usize,
    /// How many of this operation's earliest records were let go.
    pub dropped: usize,
}
impl Batch {
    fn held(&self) -> usize {
        self.records.len() + self.parents.len()
    }
    /// Make room for one more record, whose item and parent will be opened
    /// next.
    pub fn reserve(&mut self, history: &mut History) {
        loop {
            let history_held = *self
                .history_held
                .get_or_insert_with(|| held_by(history.batches.iter().flatten()));
            let wanted = history_held + self.held() + 2;
            if wanted <= self.room {
                return;
            }
            self.room = history.room(wanted);
            if wanted <= self.room {
                return;
            }
            if history.batches.pop_front().is_some() {
                self.history_held = None;
            } else if !self.drop_earliest() {
                return;
            }
        }
    }
    fn drop_earliest(&mut self) -> bool {
        let Some(record) = self.records.pop_front() else {
            return false;
        };
        let key = (record.parent.dev, record.parent.ino);
        drop(record);
        if self
            .parents
            .get(&key)
            .is_some_and(|parent| Arc::strong_count(parent) == 1)
        {
            self.parents.remove(&key);
        }
        self.dropped += 1;
        true
    }
    pub fn push(&mut self, mut record: Record) {
        let key = (record.parent.dev, record.parent.ino);
        record.parent_handle = Arc::clone(
            self.parents
                .entry(key)
                .or_insert_with(|| Arc::clone(&record.parent_handle)),
        );
        self.records.push_back(record);
    }
    pub fn len(&self) -> usize {
        self.records.len()
    }
    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }
    pub fn finish(self, history: &mut History) {
        history.push(self.records.into());
    }
}

/// What one operation did, for Undo, as it happens.
///
/// A copy on its own leaves nothing to undo. Once it put something else aside, Undo has to take
/// every item it made away again before what stood there can come back, so from then on, and for
/// the items before, each is recorded.
pub struct Journal<'a> {
    history: &'a mut History,
    batch: Batch,
    landed: Vec<(PathBuf, Identity)>,
    displaced: bool,
    /// What the person should know about a finished operation, none of it a failure.
    pub notes: Vec<Presented>,
    /// Items that were done but cannot be undone.
    pub unrecorded: usize,
}

impl<'a> Journal<'a> {
    pub fn new(history: &'a mut History) -> Self {
        Self {
            history,
            batch: Batch::default(),
            landed: Vec::new(),
            displaced: false,
            notes: Vec::new(),
            unrecorded: 0,
        }
    }
    /// Make room for the next record before what it holds is opened.
    pub fn reserve(&mut self) {
        self.batch.reserve(self.history);
    }
    pub fn push(&mut self, record: Record) {
        self.batch.push(record);
    }
    pub fn record(&mut self, record: Result<Record, String>) {
        match record {
            Ok(record) => self.batch.push(record),
            Err(_) => self.unrecorded += 1,
        }
    }
    /// The entry that stood at `place` is in Trash now.
    pub(crate) fn displaced(&mut self, record: Result<Record, String>, place: &Path) {
        if !self.displaced {
            self.displaced = true;
            for (path, identity) in std::mem::take(&mut self.landed) {
                self.record_landed(&path, &identity);
            }
        }
        match record {
            Ok(record) => self.batch.push(record),
            // It is in Trash under its own record there, which is where to restore it from.
            Err(_) => self.notes.push(Presented::with_detail(
                ui::owned("undo.unavailable.detail", &[]),
                place.display().to_string(),
            )),
        }
    }
    /// Whether anything was put in Trash to make room.
    pub fn replaced(&self) -> bool {
        self.displaced
    }
    /// A copy made a new item at `path`.
    pub(crate) fn landed(&mut self, path: &Path) {
        let Ok(identity) = Identity::read(path) else {
            return;
        };
        if self.displaced {
            self.record_landed(path, &identity);
        } else {
            self.landed.push((path.to_owned(), identity));
        }
    }
    fn record_landed(&mut self, path: &Path, identity: &Identity) {
        self.reserve();
        match Record::landed(path) {
            Ok(record) if record.snapshot.root.same_object(identity) => self.batch.push(record),
            _ => self.unrecorded += 1,
        }
    }
    /// How many of the operation's earliest items Undo had no room for.
    pub fn dropped(&self) -> usize {
        self.batch.dropped
    }
    pub fn len(&self) -> usize {
        self.batch
            .records
            .iter()
            .filter(|record| !record.auxiliary)
            .count()
    }
    pub fn is_empty(&self) -> bool {
        self.batch.is_empty()
    }
    pub fn finish(self) {
        self.batch.finish(self.history);
    }
}

/// At most 32 operations, and as many records as the process can hold open.
#[derive(Debug, Default)]
pub struct History {
    batches: VecDeque<Vec<Record>>,
    warnings: Vec<Presented>,
    /// A fixed descriptor budget in place of the process limit.
    fixed_room: Option<usize>,
}
impl History {
    pub fn with_descriptor_room(descriptors: usize) -> Self {
        Self {
            fixed_room: Some(descriptors),
            ..Self::default()
        }
    }
    fn room(&self, wanted: usize) -> usize {
        self.fixed_room.unwrap_or_else(|| descriptor_room(wanted))
    }
    /// Drop records whose held root lost its final filesystem link, using only the held object's
    /// live metadata (no tree traversal or path lookup, as older moves may have stale paths).
    /// Call after permanent deletion attempts (including errors or cancellations); unreadable or
    /// still-linked roots are conservatively retained and order is preserved.
    pub fn retire_deleted_roots(&mut self) -> usize {
        let mut retired = 0;
        for batch in &mut self.batches {
            batch.retain(|record| {
                let deleted = record
                    .snapshot
                    ._held
                    .metadata()
                    .is_ok_and(|metadata| metadata.nlink() == 0);
                retired += usize::from(deleted);
                !deleted
            });
        }
        self.batches.retain(|batch| !batch.is_empty());
        retired
    }

    pub fn push(&mut self, records: Vec<Record>) {
        if records.is_empty() {
            return;
        }
        self.batches.push_back(records);
        while self.batches.len() > MAX_HISTORY {
            self.batches.pop_front();
        }
    }
    pub fn take_warnings(&mut self) -> Vec<Presented> {
        std::mem::take(&mut self.warnings)
    }
    pub fn available(&self) -> bool {
        !self.batches.is_empty()
    }
    pub fn undo(&mut self, mut progress: impl FnMut(usize, usize)) -> Result<usize, Presented> {
        let Some(batch) = self.batches.back() else {
            return Err(ui::owned("undo.nothing", &[]).into());
        };
        let total = batch.iter().filter(|record| !record.auxiliary).count();
        let mut completed = 0;
        while let Some(record) = self.batches.back().and_then(|b| b.last()) {
            progress(completed, total);
            match record.undo() {
                Ok(warning) => self.warnings.extend(warning),
                Err(reason) => {
                    return Err(ui::contextual(
                        ui::counted(
                            "undo.stopped",
                            total,
                            &[("completed", &crate::regional::integer(completed))],
                        ),
                        reason,
                    ))
                }
            }
            completed += usize::from(!record.auxiliary);
            self.batches.back_mut().and_then(Vec::pop);
        }
        self.batches.pop_back();
        Ok(completed)
    }
}

#[cfg(test)]
mod retirement_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::trash::tests::Fixture;

    fn move_record(from: &Path, to: &Path) -> Record {
        let prepared = Record::prepare(from).unwrap();
        relocate(from, to).unwrap();
        Record::finish(prepared, to.to_owned(), None).unwrap()
    }

    fn too_deep(root: &Path) {
        let mut deepest = root.to_owned();
        for _ in 0..66 {
            deepest.push("d");
        }
        fs::create_dir_all(&deepest).unwrap();
        seeddesk_atomic_file::write(deepest.join("leaf"), b"leaf").unwrap();
    }

    fn files(root: &Path, prefix: &str, count: usize) -> Vec<PathBuf> {
        (0..count)
            .map(|n| {
                let path = root.join(format!("{prefix}{n}"));
                seeddesk_atomic_file::write(&path, path.file_name().unwrap().as_encoded_bytes())
                    .unwrap();
                path
            })
            .collect()
    }

    fn rename_batch(history: &mut History, paths: &[PathBuf]) -> Batch {
        let mut batch = Batch::default();
        for path in paths {
            batch.reserve(history);
            let mut renamed = path.as_os_str().to_owned();
            renamed.push(" renamed");
            batch.push(move_record(path, Path::new(&renamed)));
        }
        batch
    }

    #[test]
    fn undo_renames_moves_conflicts_folders_raw_names_trash_and_partial_batches() {
        let f = Fixture::new("undo-core");
        let (a, b, dir) = (f.root.join("a"), f.root.join("b"), f.root.join("folder"));
        fs::create_dir(&dir).unwrap();
        let c = dir.join("c");
        seeddesk_atomic_file::write(&a, b"same").unwrap();
        let mut history = History::default();
        history.push(vec![move_record(&a, &b)]);
        history.push(vec![move_record(&b, &c)]);
        history.undo(|_, _| ()).unwrap();
        assert!(b.exists());
        history.undo(|_, _| ()).unwrap();
        assert_eq!(fs::read(&a).unwrap(), b"same");
        assert!(!history.available());

        let f = Fixture::new("undo-conflicts");
        let (a, b) = (f.root.join("a"), f.root.join("b"));
        seeddesk_atomic_file::write(&a, b"original").unwrap();
        let mut history = History::default();
        history.push(vec![move_record(&a, &b)]);
        seeddesk_atomic_file::write(&a, b"collision").unwrap();
        assert!(history.undo(|_, _| ()).is_err() && fs::read(&a).unwrap() == b"collision");
        fs::remove_file(&a).unwrap();
        seeddesk_atomic_file::write(&b, b"edited").unwrap();
        assert!(history.undo(|_, _| ()).is_err());
        fs::remove_file(&b).unwrap();
        seeddesk_atomic_file::write(&b, b"original").unwrap();
        assert!(history.undo(|_, _| ()).is_err() && !a.exists());

        // Renamed small and deep (>64-level) folders unwind even after internal edits; replaced dirs refused.
        let f = Fixture::new("undo-folders");
        let small = f.root.join("small");
        fs::create_dir(&small).unwrap();
        seeddesk_atomic_file::write(small.join("child"), b"one").unwrap();
        let deep = f.root.join("deep");
        too_deep(&deep);
        for folder in [small, deep] {
            let renamed = f.root.join("renamed");
            let record = move_record(&folder, &renamed);
            seeddesk_atomic_file::write(renamed.join("child"), b"saved after the rename").unwrap();
            fs::create_dir(renamed.join("new folder")).unwrap();
            assert_eq!(record.undo().unwrap(), None);
            assert_eq!(
                fs::read(folder.join("child")).unwrap(),
                b"saved after the rename"
            );
            assert!(folder.join("new folder").is_dir() && !renamed.exists());
        }
        let dir = f.root.join("dir");
        fs::create_dir(&dir).unwrap();
        let dest = f.root.join("replaced-dir");
        let record = move_record(&dir, &dest);
        fs::remove_dir(&dest).unwrap();
        fs::create_dir(&dest).unwrap();
        assert!(record.undo().unwrap_err().text.contains("replaced"));
        assert!(dest.exists() && !dir.exists());
        let parent = f.root.join("parent");
        fs::create_dir(&parent).unwrap();
        let pf = parent.join("a");
        seeddesk_atomic_file::write(&pf, b"a").unwrap();
        let record = move_record(&pf, &f.root.join("b"));
        fs::remove_dir(&parent).unwrap();
        fs::create_dir(&parent).unwrap();
        assert!(record.undo().unwrap_err().text.contains("replaced"));
        assert!(f.root.join("b").exists());

        // Raw non-UTF-8 names survive copy, move, rename, and undo; Trash undo restores and cleans info.
        use std::os::unix::ffi::OsStringExt;
        let f = Fixture::new("undo-raw-and-trash");
        let raw = std::ffi::OsString::from_vec(b"name\xff\n%".to_vec());
        let a = f.root.join(&raw);
        let folder = f.root.join("folder");
        fs::create_dir(&folder).unwrap();
        seeddesk_atomic_file::write(&a, b"kept").unwrap();
        assert_eq!(crate::files::rename(&a, &raw.to_string_lossy()).unwrap(), a);
        let copy = crate::files::copy(&a, &folder).unwrap();
        assert_eq!(copy.file_name(), Some(raw.as_os_str()));
        fs::remove_file(copy).unwrap();
        let prepared = Record::prepare(&a).unwrap();
        let moved = crate::files::move_entry(&a, &folder).unwrap();
        assert_eq!(moved.file_name(), Some(raw.as_os_str()));
        Record::finish(prepared, moved, None)
            .unwrap()
            .undo()
            .unwrap();
        let prepared = Record::prepare(&a).unwrap();
        let renamed = crate::files::rename(&a, "readable").unwrap();
        Record::finish(prepared, renamed, None)
            .unwrap()
            .undo()
            .unwrap();
        assert_eq!(fs::read(&a).unwrap(), b"kept");

        let path = f.root.join("file");
        seeddesk_atomic_file::write(&path, b"kept").unwrap();
        let prepared = Record::prepare(&path).unwrap();
        let item = f.put(&path).unwrap();
        Record::finish(prepared, item.entry.path.clone(), Some(item))
            .unwrap()
            .undo()
            .unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"kept");
        assert!(f.list().is_empty());

        // Failed batch undo retains only the unresolved prefix.
        let (a, b) = (f.root.join("ba"), f.root.join("bb"));
        seeddesk_atomic_file::write(&a, b"a").unwrap();
        seeddesk_atomic_file::write(&b, b"b").unwrap();
        let mut h = History::default();
        h.push(vec![
            move_record(&a, &f.root.join("baa")),
            move_record(&b, &f.root.join("bbb")),
        ]);
        seeddesk_atomic_file::write(&a, b"collision").unwrap();
        let error = h.undo(|_, _| ()).unwrap_err();
        assert!(
            error.text.contains("1 of 2") && b.exists(),
            "{}",
            error.text
        );
        fs::remove_file(&a).unwrap();
        assert_eq!(h.undo(|_, _| ()).unwrap(), 1);
        assert!(a.exists() && !h.available());
    }

    #[test]
    fn undo_batch_descriptors_room_eviction_and_history_bounds() {
        // One descriptor per item plus one per parent folder.
        let f = Fixture::new("undo-batch-descriptors");
        let (one, two) = (f.root.join("one"), f.root.join("two"));
        fs::create_dir(&one).unwrap();
        fs::create_dir(&two).unwrap();
        let mut paths = files(&one, "a", 300);
        paths.extend(files(&two, "b", 3));
        let mut history = History::default();
        let batch = rename_batch(&mut history, &paths);
        assert_eq!((batch.dropped, held_by(&batch.records)), (0, 303 + 2));
        batch.finish(&mut history);
        assert_eq!(history.undo(|_, _| ()).unwrap(), 303);
        assert!(paths.iter().all(|p| p.exists()));

        // Older operations evict before a new batch drops its own items.
        let f = Fixture::new("undo-batch-room");
        let older = files(&f.root, "older", 2);
        let newer = files(&f.root, "newer", 20);
        let mut history = History::with_descriptor_room(12);
        rename_batch(&mut history, &older).finish(&mut history);
        assert!(history.available());
        let batch = rename_batch(&mut history, &newer);
        assert_eq!((batch.len(), batch.dropped), (10, 10));
        batch.finish(&mut history);
        assert_eq!(history.batches.len(), 1);
        assert_eq!(history.undo(|_, _| ()).unwrap(), 10);
        assert!(newer[10..].iter().all(|p| p.exists()) && newer[..10].iter().all(|p| !p.exists()));
        assert!(!history.available());

        // History evicts batches past MAX_HISTORY without touching files.
        let f = Fixture::new("undo-bound");
        let mut h = History::default();
        for n in 0..40 {
            let a = f.root.join(format!("a{n}"));
            seeddesk_atomic_file::write(&a, b"a").unwrap();
            h.push(vec![move_record(&a, &f.root.join(format!("b{n}")))]);
        }
        assert_eq!(h.batches.len(), MAX_HISTORY);
        for _ in 0..MAX_HISTORY {
            h.undo(|_, _| ()).unwrap();
        }
        assert!(f.root.join("b0").exists() && !h.available());
    }
}
