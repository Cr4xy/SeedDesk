//! Window thread owns the immutable Handle; only workers call its methods. Entries stay in raw
//! path-byte order (row id = index), with query indices, selection bitset, measured folder sizes,
//! bounded response windows, exact aggregates, and O(K) terminal selected_paths.

#[path = "listing_session.rs"]
mod session;
pub use session::{FactsSession, InputRevision};

use crate::entries::Entries;
use crate::files::{self, Column, Entry, Sort};
use std::{
    cmp::Ordering,
    collections::{HashMap, HashSet},
    fmt, io,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    sync::Arc,
};

/// A row id: the entry's place in its folder's path order.
type Id = u32;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Query {
    pub sort: Sort,
    /// Whether directories stand before files whatever `sort` says.
    pub directories_first: bool,
    /// When true, keep the source's arrival order instead of sorting by `sort`.
    pub arrival_order: bool,
    pub show_hidden: bool,
    pub kinds: files::Filter,
    pub search: crate::search::Query,
}

impl Default for Query {
    fn default() -> Self {
        Self {
            sort: Sort::default(),
            directories_first: true,
            arrival_order: false,
            show_hidden: false,
            kinds: files::Filter::everything(),
            search: crate::search::Query::default(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Configuration {
    pub page_bytes: usize,
    pub page_rows: usize,
}

impl Configuration {
    pub const fn browser() -> Self {
        Self {
            page_bytes: 128 * 1024,
            page_rows: 256,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Summary {
    pub count: u64,
    pub total: u64,
    pub bytes: u64,
    pub folders: u64,
    pub selected: u64,
    pub selected_bytes: u64,
    pub selected_folders: u64,
    pub incomplete_folders: u64,
    pub selected_incomplete_folders: u64,
    /// Folders counted at what an earlier walk found: the total is then an
    /// estimate rather than a floor.
    pub remembered_folders: u64,
    pub selected_remembered_folders: u64,
    pub unverified: u64,
    pub selected_unverified: u64,
}
impl Summary {
    pub const fn bytes_complete(&self) -> bool {
        self.incomplete_folders == 0 && self.unverified == 0
    }
    pub const fn selected_bytes_complete(&self) -> bool {
        self.selected_incomplete_folders == 0 && self.selected_unverified == 0
    }
    pub const fn bytes_remembered(&self) -> bool {
        self.remembered_folders > 0
    }
    pub const fn selected_bytes_remembered(&self) -> bool {
        self.selected_remembered_folders > 0
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SourceInfo {
    pub count: u64,
    pub unreadable: u64,
    pub pending: u64,
    pub problems: Option<String>,
}
impl SourceInfo {
    pub const fn complete(&self) -> bool {
        self.unreadable == 0
    }
}

/// One row of a listing, with its id in the folder's path order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row<T> {
    pub id: u64,
    pub value: T,
}

/// A folder's measured size, as a window shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Measurement {
    pub path: PathBuf,
    pub bytes: u64,
    /// Files and directories counted by the walk, used by size tooltips.
    pub items: u64,
    /// True when the walk finished, including a partial/unreadable result.
    /// Keep this separate from completeness so a finished partial walk does
    /// not become a still-running measurement when its row leaves a page.
    pub done: bool,
    /// True only when the walk finished and everything below it was readable.
    pub complete: bool,
    /// True while this is what an earlier walk found, shown until this
    /// folder's own walk replaces it.
    pub remembered: bool,
}

/// A measurement without its path, which the row it belongs to carries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Fact {
    bytes: u64,
    items: u64,
    done: bool,
    complete: bool,
    remembered: bool,
}

impl From<&crate::sizes::Measured> for Fact {
    fn from(value: &crate::sizes::Measured) -> Self {
        Self {
            bytes: value.bytes,
            items: value.items,
            done: value.done,
            complete: value.done && value.complete,
            remembered: value.remembered && !value.done,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Window {
    pub model: Handle,
    pub query: Query,
    pub start: u64,
    pub rows: Vec<Row<Entry>>,
    pub selected: Vec<bool>,
    pub summary: Summary,
    pub source_count: u64,
    pub source: Arc<SourceInfo>,
    pub inputs: FactsSession,
    pub inputs_revision: InputRevision,
    /// The keyboard cursor remains usable when it is outside the viewport.
    pub cursor: Option<(u64, Row<Entry>)>,
    pub anchor: Option<u64>,
    pub cursor_selected: bool,
    /// Complete only when summary.selected is at most three.
    pub selected_sample: Vec<(u64, Row<Entry>)>,
    /// First selected directory in displayed order, including outside the page.
    pub selected_directory: Option<(u64, Row<Entry>)>,
    pub automatic_selection: bool,
    pub selection_ack: Option<crate::listing_intents::SelectionAck>,
    pub measurements: Vec<Option<Measurement>>,
    pub cursor_measurement: Option<Measurement>,
    pub selected_measurements: Vec<Option<Measurement>>,
    pub cut_generation: u64,
    pub cut: Vec<bool>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectionChange {
    Only(u64),
    Toggle(u64),
    Range {
        target: u64,
        additive: bool,
    },
    /// What a box drawn over the list touches, leaving the keys on `cursor`.
    Block {
        block: Block,
        how: Combine,
        cursor: u64,
    },
    Cursor(u64),
    All,
    Clear,
}

/// How what a box touches and what was chosen before it come together.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Combine {
    /// The box alone is the choice.
    Only,
    /// What it touches changes sides.
    Toggle,
    /// What it touches joins the choice.
    Add,
}

impl Combine {
    /// Whether a row is chosen, from whether it was and whether the box touches it.
    #[must_use]
    pub const fn chosen(self, before: bool, touched: bool) -> bool {
        match self {
            Self::Only => touched,
            Self::Toggle => before != touched,
            Self::Add => before || touched,
        }
    }
}

/// The entries in a rectangle of lines and columns, first and last included, where every line
/// stands `across` entries side by side. However many they are, it is as small as this.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Block {
    pub lines: (u64, u64),
    pub columns: (u64, u64),
    pub across: u64,
}

impl Block {
    #[must_use]
    pub const fn contains(&self, index: u64) -> bool {
        let across = if self.across == 0 { 1 } else { self.across };
        let (line, column) = (index / across, index % across);
        self.lines.0 <= line
            && line <= self.lines.1
            && self.columns.0 <= column
            && column <= self.columns.1
    }

    /// The runs of neighbouring entries in it, of a list of `count`.
    pub fn runs(self, count: u64) -> impl Iterator<Item = std::ops::Range<u64>> {
        let across = self.across.max(1);
        (self.lines.0..=self.lines.1)
            .map(move |line| {
                let start = line.saturating_mul(across);
                start.saturating_add(self.columns.0).min(count)
                    ..start
                        .saturating_add(self.columns.1.min(across - 1) + 1)
                        .min(count)
            })
            .take_while(|run| !run.is_empty())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PathFilter {
    Everything,
    Directories,
    Files,
}

/// The paths a cut took, compared by their components so that `a//b` and
/// `a/./b` mark the same row as `a/b`. The clipboard keeps its own order.
#[derive(Clone)]
pub struct CutContext(Arc<CutPaths>);
struct CutPaths(HashSet<PathBuf>);
impl Drop for CutPaths {
    fn drop(&mut self) {
        crate::owned_work::retire(std::mem::take(&mut self.0));
    }
}
impl PartialEq for CutContext {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}
impl Eq for CutContext {}
impl fmt::Debug for CutContext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("CutSelection")
            .field(&Arc::as_ptr(&self.0))
            .finish()
    }
}
impl CutContext {
    fn new(paths: &[PathBuf]) -> io::Result<Self> {
        let mut keys = HashSet::new();
        keys.try_reserve(paths.len()).map_err(io::Error::other)?;
        keys.extend(paths.iter().map(|path| cut_key(path)));
        Ok(Self(Arc::new(CutPaths(keys))))
    }
    pub fn flags(&self, rows: &[Row<Entry>]) -> Vec<bool> {
        rows.iter()
            .map(|row| self.0 .0.contains(&cut_key(&row.value.path)))
            .collect()
    }
}
fn cut_key(path: &Path) -> PathBuf {
    path.components().collect()
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WindowContext {
    pub cut_generation: u64,
    pub cut: Option<CutContext>,
}

#[derive(Clone)]
pub struct Handle(Arc<Model>);

impl fmt::Debug for Handle {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_tuple("ListingModel")
            .field(&Arc::as_ptr(&self.0))
            .finish()
    }
}
impl PartialEq for Handle {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}
impl Eq for Handle {}

/// One selection bit per row id.
#[derive(Clone, Default)]
struct Bits {
    words: Vec<u64>,
    count: u64,
}
impl Bits {
    fn new(len: usize) -> Self {
        Self {
            words: vec![0; len.div_ceil(64)],
            count: 0,
        }
    }
    fn all(len: usize) -> Self {
        let mut words = vec![u64::MAX; len.div_ceil(64)];
        if let Some(last) = words.last_mut() {
            if !len.is_multiple_of(64) {
                *last = (1 << (len % 64)) - 1;
            }
        }
        Self {
            words,
            count: len as u64,
        }
    }
    fn extend_zeros(&mut self, len: usize) {
        let needed = len.div_ceil(64);
        if self.words.len() < needed {
            self.words.resize(needed, 0);
        }
    }
    fn contains(&self, id: Id) -> bool {
        self.words
            .get(id as usize / 64)
            .is_some_and(|word| word & (1 << (id % 64)) != 0)
    }
    fn set(&mut self, id: Id, on: bool) {
        let word = &mut self.words[id as usize / 64];
        let bit = 1 << (id % 64);
        if (*word & bit != 0) != on {
            *word ^= bit;
            if on {
                self.count += 1;
            } else {
                self.count -= 1;
            }
        }
    }
}

/// A folder's entries in raw path order (or BFS arrival order for search
/// results), read once and shared by every view.
#[derive(Default)]
struct Source {
    entries: Entries,
    info: Arc<SourceInfo>,
    sorted_by_path: bool,
}
/// How many unreadable entries are named; the rest are counted.
const PROBLEMS_NAMED: u64 = 8;

impl SourceInfo {
    fn take_in(&mut self, entry: &Entry) {
        self.count += 1;
        match &entry.facts {
            files::Facts::Known => {}
            files::Facts::Pending => self.pending += 1,
            files::Facts::Unreadable(reason) => {
                if self.unreadable < PROBLEMS_NAMED {
                    let problem = format!("{}: {reason}", entry.path.display());
                    match &mut self.problems {
                        Some(problems) => {
                            problems.push('\n');
                            problems.push_str(&problem);
                        }
                        None => self.problems = Some(problem),
                    }
                }
                self.unreadable += 1;
            }
        }
    }

    fn of<'a>(entries: impl IntoIterator<Item = &'a Entry>) -> Self {
        let mut info = Self::default();
        for entry in entries {
            info.take_in(entry);
        }
        info
    }
}

impl Source {
    fn new(entries: Vec<Entry>) -> io::Result<Self> {
        Self::with_order(entries, true)
    }
    fn from_arrival(entries: Vec<Entry>) -> io::Result<Self> {
        Self::with_order(entries, false)
    }
    fn with_order(entries: Vec<Entry>, sorted_by_path: bool) -> io::Result<Self> {
        Self::admit(entries.len())?;
        Ok(Self {
            info: Arc::new(SourceInfo::of(&entries)),
            entries: Entries::new(entries)?,
            sorted_by_path,
        })
    }
    fn admit(count: usize) -> io::Result<()> {
        if Id::try_from(count).is_err() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "This folder holds more entries than a listing can show",
            ));
        }
        Ok(())
    }
    /// The same source with `entries` behind what it holds, in the order they
    /// came, which is no longer the order of their paths.
    fn with_arrivals(&self, entries: Vec<Entry>) -> io::Result<Self> {
        let count = self
            .len()
            .checked_add(entries.len())
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "Too many entries"))?;
        Self::admit(count)?;
        let mut info = (*self.info).clone();
        for entry in &entries {
            info.take_in(entry);
        }
        let mut held = self.entries.clone();
        held.extend(entries)?;
        Ok(Self {
            entries: held,
            info: Arc::new(info),
            sorted_by_path: false,
        })
    }
    /// The same source with each entry of `replaced` in the place of the one
    /// whose id it comes with.
    fn with_replaced(&self, replaced: Vec<(Id, Entry)>) -> Self {
        let mut info = (*self.info).clone();
        let mut held = self.entries.clone();
        let mut recount = false;
        for (id, entry) in replaced {
            let pending = |entry: &Entry| u64::from(entry.facts == files::Facts::Pending);
            let unreadable = |entry: &Entry| matches!(entry.facts, files::Facts::Unreadable(_));
            info.pending += pending(&entry);
            recount |= unreadable(&entry);
            let before = held.replace(id as usize, entry);
            info.pending -= pending(&before);
            recount |= unreadable(&before);
        }
        if recount {
            // Which problems are named depends on every entry before them.
            info = SourceInfo::of(held.iter());
        }
        Self {
            entries: held,
            info: Arc::new(info),
            sorted_by_path: self.sorted_by_path,
        }
    }
    fn len(&self) -> usize {
        self.entries.len()
    }
    fn find(&self, path: &Path) -> Option<Id> {
        let wanted = path.as_os_str().as_bytes();
        if self.sorted_by_path {
            self.entries
                .binary_search_by(|entry| entry.path.as_os_str().as_bytes().cmp(wanted))
                .map(|id| id as Id)
        } else {
            self.entries
                .iter()
                .position(|entry| entry.path.as_os_str().as_bytes() == wanted)
                .map(|id| id as Id)
        }
    }
}

struct Model {
    inputs: FactsSession,
    inputs_revision: InputRevision,
    source: Arc<Source>,
    facts: Arc<HashMap<Id, Fact>>,
    /// Row ids the query offers, in displayed order.
    view: Arc<Vec<Id>>,
    selection: Arc<Bits>,
    query: Query,
    configuration: Configuration,
    summary: Summary,
    cursor: Option<(u64, Row<Entry>)>,
    anchor: Option<(u64, u64, PathBuf)>,
    sample: Vec<(u64, Row<Entry>)>,
    first_directory: Option<(u64, Row<Entry>)>,
    selected_directory: Option<(u64, Row<Entry>)>,
    automatic_selection: bool,
    selection_ack: Option<crate::listing_intents::SelectionAck>,
}

impl Drop for Model {
    /// The last owner of a large folder can be the window thread, which must
    /// not stop to free it: the retirement worker frees it instead.
    fn drop(&mut self) {
        if Arc::strong_count(&self.source) == 1
            || Arc::strong_count(&self.view) == 1
            || Arc::strong_count(&self.facts) == 1
        {
            crate::owned_work::retire((
                std::mem::take(&mut self.source),
                std::mem::take(&mut self.view),
                std::mem::take(&mut self.facts),
                std::mem::take(&mut self.selection),
            ));
        }
    }
}

/// What a rebuilt view keeps from the one it replaces.
#[derive(Default)]
struct Keep {
    inputs: Option<(FactsSession, InputRevision)>,
    cursor_path: Option<PathBuf>,
    anchor_path: Option<PathBuf>,
    had_selection: bool,
    had_rows: bool,
    selection_ack: Option<crate::listing_intents::SelectionAck>,
}

/// Displayed order: the query's sort, then row id.
struct Order<'a> {
    entries: &'a Entries,
    rooms: Option<Vec<u64>>,
    sort: Sort,
    directories_first: bool,
}
impl<'a> Order<'a> {
    fn new(source: &'a Source, facts: &HashMap<Id, Fact>, query: &Query) -> Self {
        let sort = query.sort;
        let rooms = (sort.column == Column::Size).then(|| {
            source
                .entries
                .iter()
                .enumerate()
                .map(|(id, entry)| entry.room_with(total(entry, facts, id as Id)))
                .collect()
        });
        Self {
            entries: &source.entries,
            rooms,
            sort,
            directories_first: query.directories_first,
        }
    }
    fn compare(&self, left: Id, right: Id) -> Ordering {
        let room = |id: Id| self.rooms.as_ref().map_or(0, |rooms| rooms[id as usize]);
        files::compare_rooms(
            &self.entries[left as usize],
            room(left),
            &self.entries[right as usize],
            room(right),
            self.sort,
            self.directories_first,
        )
        .then(left.cmp(&right))
    }
    fn sort(&self, ids: &mut [Id], cancelled: &mut dyn FnMut() -> bool) -> io::Result<()> {
        check(cancelled)?;
        ids.sort_unstable_by(|left, right| self.compare(*left, *right));
        check(cancelled)
    }
}

fn total(entry: &Entry, facts: &HashMap<Id, Fact>, id: Id) -> Option<u64> {
    match entry.is_directory().then(|| facts.get(&id)).flatten() {
        Some(fact) => Some(fact.bytes),
        None => entry.total,
    }
}

fn shown(source: &Source, facts: &HashMap<Id, Fact>, id: Id) -> Row<Entry> {
    let mut value = source.entries[id as usize].clone();
    value.total = total(&value, facts, id);
    Row {
        id: u64::from(id),
        value,
    }
}

fn offered(query: &Query, entry: &Entry) -> bool {
    visible(query, entry) && query.kinds.offers(entry) && query.search.matches(&entry.name)
}

fn visible(query: &Query, entry: &Entry) -> bool {
    query.show_hidden || !entry.hidden()
}

fn raw(path: &Path) -> &[u8] {
    path.as_os_str().as_bytes()
}

pub struct PendingLinks {
    source: Arc<Source>,
    index: usize,
}
impl PendingLinks {
    pub fn next(&mut self, cancelled: &mut dyn FnMut() -> bool) -> io::Result<Option<PathBuf>> {
        while let Some(entry) = self.source.entries.get(self.index) {
            check(cancelled)?;
            self.index += 1;
            if entry.link && entry.facts == files::Facts::Pending {
                return Ok(Some(entry.path.clone()));
            }
        }
        Ok(None)
    }
}

pub struct ReadSource<'a> {
    pub reader: &'a mut dyn files::DirectoryReader,
    pub links: files::LinkPolicy,
}

impl Handle {
    pub fn facts_session(&self) -> FactsSession {
        self.0.inputs.clone()
    }

    pub fn inputs_updated(
        &self,
        session: &FactsSession,
        cancelled: &mut dyn FnMut() -> bool,
    ) -> io::Result<Self> {
        session.apply(self, cancelled)
    }

    #[cfg(test)]
    pub fn selected(
        &self,
        change: SelectionChange,
        cancelled: &mut dyn FnMut() -> bool,
    ) -> io::Result<Self> {
        let mut model = self.0.transaction();
        model.change(change, cancelled)?;
        Ok(Self(Arc::new(model)))
    }

    /// Apply the full cumulative intent against its original immutable view.
    /// A replaced request therefore cannot lose an earlier accepted toggle.
    pub fn desired(
        &self,
        desired: &crate::listing_intents::DesiredSelection,
        cancelled: &mut dyn FnMut() -> bool,
    ) -> io::Result<Self> {
        use crate::listing_intents::Base;
        if self != desired.origin() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "The selection belongs to an earlier folder view",
            ));
        }
        let mut model = self.0.transaction();
        match desired.base {
            Base::Published => {}
            Base::None => model.change(SelectionChange::Clear, cancelled)?,
            Base::All => model.change(SelectionChange::All, cancelled)?,
            Base::Range(range) => {
                model.anchor = None;
                model.cursor = None;
                model.change(SelectionChange::Only(range.first), cancelled)?;
                if range.last != range.first {
                    model.change(
                        SelectionChange::Range {
                            target: range.last,
                            additive: false,
                        },
                        cancelled,
                    )?;
                }
            }
        }
        for edits in std::iter::once(&desired.edits).chain(&desired.boxed) {
            if let Some((block, how, cursor)) = edits.boxed {
                model.change(SelectionChange::Block { block, how, cursor }, cancelled)?;
            }
            for range in &edits.added {
                let row = model.row_at(range.first)?;
                model.anchor = Some((range.first, row.id, row.value.path));
                model.change(
                    SelectionChange::Range {
                        target: range.last,
                        additive: true,
                    },
                    cancelled,
                )?;
            }
            for index in &edits.flipped {
                model.change(SelectionChange::Toggle(*index), cancelled)?;
            }
        }
        if let Some(index) = desired.cursor {
            model.change(SelectionChange::Cursor(index), cancelled)?;
        } else {
            model.cursor = None;
        }
        model.anchor = match desired.anchor {
            Some(index) => {
                let row = model.row_at(index)?;
                Some((index, row.id, row.value.path))
            }
            None => None,
        };
        model.selection_ack = Some(desired.ack());
        Ok(Self(Arc::new(model)))
    }

    /// Read a folder into memory. A previous model of the same folder lends
    /// its selection, focus and measured sizes to the rows still there.
    pub fn read(
        directory: &Path,
        query: Query,
        configuration: Configuration,
        previous: Option<&Self>,
        cancelled: &mut dyn FnMut() -> bool,
    ) -> io::Result<Self> {
        Self::read_with_facts(directory, query, configuration, previous, true, cancelled)
    }

    pub(crate) fn read_with_facts(
        directory: &Path,
        query: Query,
        configuration: Configuration,
        previous: Option<&Self>,
        keep_facts: bool,
        cancelled: &mut dyn FnMut() -> bool,
    ) -> io::Result<Self> {
        Self::read_from(
            ReadSource {
                reader: &mut files::LocalReader,
                links: files::LinkPolicy::Follow,
            },
            directory,
            query,
            configuration,
            previous,
            keep_facts,
            cancelled,
        )
    }

    pub fn read_from(
        source: ReadSource<'_>,
        directory: &Path,
        query: Query,
        configuration: Configuration,
        previous: Option<&Self>,
        keep_facts: bool,
        cancelled: &mut dyn FnMut() -> bool,
    ) -> io::Result<Self> {
        let mut entries = Vec::new();
        let cancellation = std::cell::RefCell::new(cancelled);
        let result = files::scan_with_reader(
            source.reader,
            directory,
            source.links,
            &mut || (cancellation.borrow_mut())(),
            &mut |entry| {
                entries.try_reserve(1).map_err(io::Error::other)?;
                entries.push(entry);
                Ok(())
            },
        )?;
        if result == files::ScanOutcome::Cancelled {
            return Err(cancelled_error());
        }
        Self::from_source_with_facts(
            entries,
            query,
            configuration,
            previous,
            keep_facts,
            cancellation.into_inner(),
        )
    }

    /// A model of entries already read, in any order.
    pub fn from_source(
        entries: Vec<Entry>,
        query: Query,
        configuration: Configuration,
        previous: Option<&Self>,
        cancelled: &mut dyn FnMut() -> bool,
    ) -> io::Result<Self> {
        Self::from_source_with_facts(entries, query, configuration, previous, true, cancelled)
    }

    fn from_source_with_facts(
        mut entries: Vec<Entry>,
        query: Query,
        configuration: Configuration,
        previous: Option<&Self>,
        keep_facts: bool,
        cancelled: &mut dyn FnMut() -> bool,
    ) -> io::Result<Self> {
        check(cancelled)?;
        entries.sort_unstable_by(|left, right| raw(&left.path).cmp(raw(&right.path)));
        check(cancelled)?;
        let source = Source::new(entries)?;
        let mut selection = Bits::new(source.len());
        let mut facts = HashMap::new();
        let mut keep = Keep::default();
        if let Some(previous) = previous {
            let old = &previous.0;
            keep = old.keep();
            keep.inputs = None;
            let keep_facts = keep_facts && !old.facts.is_empty();
            // Both folders are in raw path order: one merge finds every row
            // that is still there.
            let mut old_id = 0;
            let old_entries = &old.source.entries;
            for (id, entry) in source.entries.iter().enumerate() {
                let path = raw(&entry.path);
                while old_entries
                    .get(old_id)
                    .is_some_and(|old| raw(&old.path) < path)
                {
                    check(cancelled)?;
                    old_id += 1;
                }
                check(cancelled)?;
                if old_entries
                    .get(old_id)
                    .is_some_and(|old| old.path == entry.path)
                {
                    if old.selection.contains(old_id as Id) {
                        selection.set(id as Id, true);
                    }
                    if keep_facts {
                        if let Some(fact) = old.facts.get(&(old_id as Id)) {
                            facts.insert(id as Id, *fact);
                        }
                    }
                }
            }
        }
        Model::build(
            Arc::new(source),
            Arc::new(facts),
            query,
            configuration,
            selection,
            keep,
            cancelled,
        )
    }

    /// A model of entries kept in exact arrival order (such as BFS search hits).
    pub fn from_arrival(
        entries: Vec<Entry>,
        query: Query,
        configuration: Configuration,
        previous: Option<&Self>,
        cancelled: &mut dyn FnMut() -> bool,
    ) -> io::Result<Self> {
        check(cancelled)?;
        let source = Source::from_arrival(entries)?;
        let mut selection = Bits::new(source.len());
        let mut keep = Keep::default();
        if let Some(previous) = previous {
            let old = &previous.0;
            keep = old.keep();
            keep.inputs = None;
            if old.selection.count != 0 {
                let mut chosen = HashSet::new();
                for (old_id, entry) in old.source.entries.iter().enumerate() {
                    check(cancelled)?;
                    if old.selection.contains(old_id as Id) {
                        chosen.insert(entry.path.as_os_str().as_bytes());
                    }
                }
                for (id, entry) in source.entries.iter().enumerate() {
                    check(cancelled)?;
                    if chosen.contains(entry.path.as_os_str().as_bytes()) {
                        selection.set(id as Id, true);
                    }
                }
            }
        }
        Model::build(
            Arc::new(source),
            Arc::new(HashMap::new()),
            query,
            configuration,
            selection,
            keep,
            cancelled,
        )
    }

    /// Append newly arrived entries without moving already visible rows when
    /// `arrival_order` is active, or merge them into the active column sort.
    pub fn append_arrival(
        &self,
        entries: Vec<Entry>,
        cancelled: &mut dyn FnMut() -> bool,
    ) -> io::Result<Self> {
        if entries.is_empty() {
            return Ok(self.clone());
        }
        let old = &self.0;
        let old_len = old.source.len();
        let source = Arc::new(old.source.with_arrivals(entries)?);
        let new_len = source.len();
        let mut selection = (*old.selection).clone();
        selection.extend_zeros(new_len);

        let query = &old.query;
        let mut total = old.summary.total;
        let mut added = Vec::new();
        for id in old_len..new_len {
            check(cancelled)?;
            let id = id as Id;
            let entry = &source.entries[id as usize];
            total += u64::from(visible(query, entry));
            if offered(query, entry) {
                added.push(id);
            }
        }

        let view = if added.is_empty() {
            Arc::clone(&old.view)
        } else if query.arrival_order {
            let mut next_view = Vec::new();
            next_view
                .try_reserve_exact(old.view.len() + added.len())
                .map_err(io::Error::other)?;
            next_view.extend_from_slice(&old.view);
            next_view.extend(added);
            Arc::new(next_view)
        } else {
            let order = Order::new(&source, &old.facts, query);
            order.sort(&mut added, cancelled)?;
            let mut next_view = Vec::new();
            next_view
                .try_reserve_exact(old.view.len() + added.len())
                .map_err(io::Error::other)?;
            let mut added = added.into_iter().peekable();
            for &id in old.view.iter() {
                while let Some(next) = added.next_if(|next| order.compare(*next, id).is_lt()) {
                    next_view.push(next);
                }
                next_view.push(id);
            }
            next_view.extend(added);
            drop(order);
            Arc::new(next_view)
        };

        let mut model = Model {
            inputs: FactsSession::new(new_len as u64),
            inputs_revision: InputRevision::default(),
            source,
            facts: Arc::clone(&old.facts),
            view,
            selection: Arc::new(selection),
            query: query.clone(),
            configuration: old.configuration.clone(),
            summary: Summary {
                total,
                ..Summary::default()
            },
            cursor: None,
            anchor: None,
            sample: Vec::new(),
            first_directory: None,
            selected_directory: None,
            automatic_selection: false,
            selection_ack: old.selection_ack,
        };
        model.derive(&old.keep(), cancelled)?;
        Ok(Self(Arc::new(model)))
    }

    /// Remove or replace entries in place (used for live rename, delete, and
    /// content-search refinement without dropping the current view).
    pub fn mutate_entries(
        &self,
        remove: &[PathBuf],
        replace: &[(PathBuf, Entry)],
        cancelled: &mut dyn FnMut() -> bool,
    ) -> io::Result<Self> {
        if remove.is_empty() && replace.is_empty() {
            return Ok(self.clone());
        }
        let old = &self.0;
        let remove_set: HashSet<&[u8]> = remove.iter().map(|p| raw(p)).collect();
        let replace_map: HashMap<&[u8], &Entry> =
            replace.iter().map(|(from, to)| (raw(from), to)).collect();

        let mut entries = Vec::new();
        entries
            .try_reserve(old.source.len())
            .map_err(io::Error::other)?;
        let mut selected_new_ids = Vec::new();
        for (old_id, entry) in old.source.entries.iter().enumerate() {
            check(cancelled)?;
            let key = raw(&entry.path);
            if remove_set.contains(key) {
                continue;
            }
            let updated = replace_map.get(key).copied().unwrap_or(entry);
            let new_id = entries.len() as Id;
            entries.push(updated.clone());
            if old.selection.contains(old_id as Id) {
                selected_new_ids.push(new_id);
            }
        }
        let source = if old.source.sorted_by_path {
            let mut keyed: Vec<(Entry, bool)> = entries
                .into_iter()
                .enumerate()
                .map(|(i, e)| (e, selected_new_ids.binary_search(&(i as Id)).is_ok()))
                .collect();
            keyed.sort_unstable_by(|a, b| raw(&a.0.path).cmp(raw(&b.0.path)));
            selected_new_ids.clear();
            let mut sorted_entries = Vec::with_capacity(keyed.len());
            for (i, (e, was_selected)) in keyed.into_iter().enumerate() {
                if was_selected {
                    selected_new_ids.push(i as Id);
                }
                sorted_entries.push(e);
            }
            Source::new(sorted_entries)?
        } else {
            Source::from_arrival(entries)?
        };
        let mut selection = Bits::new(source.len());
        for id in selected_new_ids {
            selection.set(id, true);
        }
        let mut keep = old.keep();
        keep.inputs = None;
        if let Some(path) = keep.cursor_path.as_ref() {
            if let Some(updated) = replace_map.get(raw(path)) {
                keep.cursor_path = Some(updated.path.clone());
            }
        }
        if let Some(path) = keep.anchor_path.as_ref() {
            if let Some(updated) = replace_map.get(raw(path)) {
                keep.anchor_path = Some(updated.path.clone());
            }
        }
        Model::build(
            Arc::new(source),
            Arc::new(HashMap::new()),
            old.query.clone(),
            old.configuration.clone(),
            selection,
            keep,
            cancelled,
        )
    }

    pub fn query(&self, query: Query, cancelled: &mut dyn FnMut() -> bool) -> io::Result<Self> {
        let model = &self.0;
        Model::build(
            Arc::clone(&model.source),
            Arc::clone(&model.facts),
            query,
            model.configuration.clone(),
            (*model.selection).clone(),
            model.keep(),
            cancelled,
        )
    }

    pub fn pending_links(&self) -> PendingLinks {
        PendingLinks {
            source: Arc::clone(&self.0.source),
            index: 0,
        }
    }

    /// Bring newer observations into the rows they belong to, without
    /// rebuilding the rest: replaced entries keep their ids, and only the
    /// changed rows move in the view when the order depends on them.
    fn updated(
        &self,
        entries: &[Entry],
        facts: &[(u64, Fact)],
        revision: InputRevision,
        cancelled: &mut dyn FnMut() -> bool,
    ) -> io::Result<Self> {
        let old = &self.0;
        let query = &old.query;
        let mut affected = Vec::new();
        let mut total = old.summary.total;
        let source = if entries.is_empty() {
            Arc::clone(&old.source)
        } else {
            let mut replaced = Vec::new();
            for entry in entries {
                check(cancelled)?;
                if let Some(id) = old.source.find(&entry.path) {
                    // Its path and so its name stay, and with them whether it
                    // is hidden.
                    total = total + u64::from(visible(query, entry))
                        - u64::from(visible(query, old.entry(id)));
                    replaced.push((id, entry.clone()));
                    affected.push(id);
                }
            }
            Arc::new(old.source.with_replaced(replaced))
        };
        let measured = if facts.is_empty() {
            Arc::clone(&old.facts)
        } else {
            let mut measured = (*old.facts).clone();
            for (row, fact) in facts {
                if let Some(id) = Id::try_from(*row)
                    .ok()
                    .filter(|id| (*id as usize) < source.len())
                {
                    measured.insert(id, *fact);
                    affected.push(id);
                }
            }
            Arc::new(measured)
        };
        affected.sort_unstable();
        affected.dedup();
        let mut model = Model {
            inputs: old.inputs.clone(),
            inputs_revision: revision,
            source,
            facts: measured,
            view: Arc::clone(&old.view),
            selection: Arc::clone(&old.selection),
            query: query.clone(),
            configuration: old.configuration.clone(),
            summary: Summary {
                total,
                ..Summary::default()
            },
            cursor: None,
            anchor: None,
            sample: Vec::new(),
            first_directory: None,
            selected_directory: None,
            automatic_selection: false,
            selection_ack: old.selection_ack,
        };
        if !affected.is_empty()
            && (!entries.is_empty() || (!query.arrival_order && query.sort.column == Column::Size))
        {
            if query.arrival_order {
                let mut view = Vec::new();
                view.try_reserve_exact(old.view.len())
                    .map_err(io::Error::other)?;
                for &id in old.view.iter() {
                    if offered(query, model.entry(id)) {
                        view.push(id);
                    } else if model.selection.contains(id) {
                        Arc::make_mut(&mut model.selection).set(id, false);
                    }
                }
                model.view = Arc::new(view);
            } else {
                let mut moved = Bits::new(model.source.len());
                for id in &affected {
                    moved.set(*id, true);
                }
                let mut kept = Vec::new();
                kept.try_reserve_exact(old.view.len())
                    .map_err(io::Error::other)?;
                kept.extend(old.view.iter().filter(|id| !moved.contains(**id)));
                let mut returning = Vec::new();
                for id in affected {
                    if offered(query, model.entry(id)) {
                        returning.push(id);
                    } else if model.selection.contains(id) {
                        Arc::make_mut(&mut model.selection).set(id, false);
                    }
                }
                let order = Order::new(&model.source, &model.facts, query);
                order.sort(&mut returning, cancelled)?;
                let mut view = Vec::new();
                view.try_reserve_exact(kept.len() + returning.len())
                    .map_err(io::Error::other)?;
                let mut returning = returning.into_iter().peekable();
                for id in kept {
                    while let Some(next) =
                        returning.next_if(|next| order.compare(*next, id).is_lt())
                    {
                        view.push(next);
                    }
                    view.push(id);
                }
                view.extend(returning);
                drop(order);
                model.view = Arc::new(view);
            }
        }
        model.derive(&old.keep(), cancelled)?;
        Ok(Self(Arc::new(model)))
    }

    pub(crate) fn reveal_paths(
        &self,
        paths: &[PathBuf],
        multiple: bool,
        cancelled: &mut dyn FnMut() -> bool,
    ) -> io::Result<(Self, Vec<PathBuf>)> {
        let mut model = self.0.transaction();
        let mut selection = Bits::new(model.source.len());
        // As in the Host contract, parents compare with Rust's lexical Path
        // equality: repeated separators and interior `.` are equivalent, `..`
        // stays significant, and nothing is canonicalized on disk.
        let parent = model
            .source
            .entries
            .first()
            .and_then(|entry| entry.path.parent())
            .map(Path::to_path_buf);
        let mut first = None;
        let mut missing = Vec::new();
        for path in paths {
            check(cancelled)?;
            let found = if model.source.sorted_by_path {
                parent
                    .as_deref()
                    .filter(|parent| path.parent() == Some(*parent))
                    .zip(path.file_name())
                    .and_then(|(parent, name)| model.source.find(&parent.join(name)))
            } else {
                model.source.find(path)
            }
            .filter(|id| offered(&model.query, model.entry(*id)));
            match found {
                Some(id) => {
                    first.get_or_insert(id);
                    if multiple {
                        selection.set(id, true);
                    }
                }
                None => {
                    missing.try_reserve(1).map_err(io::Error::other)?;
                    missing.push(path.clone());
                }
            }
        }
        if let (Some(id), false) = (first, multiple) {
            selection.set(id, true);
        }
        model.selection = Arc::new(selection);
        model.cursor = None;
        model.anchor = None;
        model.sample.clear();
        model.selected_directory = None;
        model.summary.selected_unverified = 0;
        model.summary.selected_bytes = 0;
        model.summary.selected_folders = 0;
        model.summary.selected_incomplete_folders = 0;
        model.summary.selected_remembered_folders = 0;
        let view = Arc::clone(&model.view);
        let (source, facts) = (Arc::clone(&model.source), Arc::clone(&model.facts));
        for (index, id) in view.iter().enumerate() {
            check(cancelled)?;
            let (index, id) = (index as u64, *id);
            if model.selection.contains(id) {
                model.count(id, true);
                let directory = source.entries[id as usize].is_directory();
                cache_selected(&mut model.sample, index, true, || {
                    shown(&source, &facts, id)
                });
                cache_directory(
                    &mut model.selected_directory,
                    index,
                    directory,
                    true,
                    || shown(&source, &facts, id),
                );
            }
            if first == Some(id) {
                model.cursor = Some((index, model.row(id)));
            }
        }
        model.summary.selected = model.selection.count;
        if model.summary.selected != 0 && model.cursor.is_none() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "The requested selection does not match the current folder view",
            ));
        }
        model.anchor = model
            .cursor
            .as_ref()
            .map(|(index, row)| (*index, row.id, row.value.path.clone()));
        model.automatic_selection = false;
        Ok((Self(Arc::new(model)), missing))
    }

    pub(crate) fn cursor_index(&self) -> Option<u64> {
        self.0.cursor.as_ref().map(|(index, _)| *index)
    }

    pub fn window(&self, start: u64, cancelled: &mut dyn FnMut() -> bool) -> io::Result<Window> {
        self.window_range(start, self.0.configuration.page_rows, cancelled)
    }

    /// Count is a requested window, never a content limit; the byte budget
    /// can return a short continuation and the caller retains its exact range.
    /// One exceptionally large row is returned alone rather than omitted.
    pub fn window_range(
        &self,
        start: u64,
        count: usize,
        cancelled: &mut dyn FnMut() -> bool,
    ) -> io::Result<Window> {
        let model = &self.0;
        let mut rows = Vec::new();
        let mut held = 0_usize;
        let first = usize::try_from(start).unwrap_or(usize::MAX);
        for id in model.view.iter().skip(first).take(count) {
            check(cancelled)?;
            let row = model.row(*id);
            held = held.saturating_add(size_of::<Row<Entry>>() + row.value.heap_bytes());
            rows.try_reserve_exact(1).map_err(io::Error::other)?;
            rows.push(row);
            if held >= model.configuration.page_bytes {
                break;
            }
        }
        let selected = rows
            .iter()
            .map(|row| model.selection.contains(row.id as Id))
            .collect();
        let measurements = rows.iter().map(|row| model.measurement(row)).collect();
        let small = model.summary.selected <= 3;
        Ok(Window {
            cut_generation: 0,
            cut: vec![false; rows.len()],
            measurements,
            cursor_measurement: model
                .cursor
                .as_ref()
                .and_then(|(_, row)| model.measurement(row)),
            selected_measurements: if small {
                model
                    .sample
                    .iter()
                    .map(|(_, row)| model.measurement(row))
                    .collect()
            } else {
                Vec::new()
            },
            model: self.clone(),
            query: model.query.clone(),
            start,
            rows,
            selected,
            summary: model.summary,
            source_count: model.source.len() as u64,
            source: Arc::clone(&model.source.info),
            inputs: model.inputs.clone(),
            inputs_revision: model.inputs_revision,
            cursor: model.cursor.clone(),
            anchor: model.anchor.as_ref().map(|(index, _, _)| *index),
            cursor_selected: model
                .cursor
                .as_ref()
                .is_some_and(|(_, row)| model.selection.contains(row.id as Id)),
            selected_sample: if small {
                model.sample.clone()
            } else {
                Vec::new()
            },
            selected_directory: model.selected_directory.clone(),
            automatic_selection: model.automatic_selection,
            selection_ack: model.selection_ack,
        })
    }

    /// Terminal return materializes only the requested output API, in displayed
    /// order. Selection itself remains a bitset, including across view changes.
    pub fn selected_paths(
        &self,
        filter: PathFilter,
        cancelled: &mut dyn FnMut() -> bool,
    ) -> io::Result<Vec<PathBuf>> {
        self.selected_output(filter, false, cancelled)
            .map(|(paths, _)| paths)
    }

    pub(crate) fn selected_output(
        &self,
        filter: PathFilter,
        cut: bool,
        cancelled: &mut dyn FnMut() -> bool,
    ) -> io::Result<(Vec<PathBuf>, Option<CutContext>)> {
        let model = &self.0;
        let mut paths = Vec::new();
        for id in model.view.iter() {
            check(cancelled)?;
            if !model.selection.contains(*id) {
                continue;
            }
            let entry = model.entry(*id);
            if filter != PathFilter::Everything && !entry.facts_known() {
                return Err(io::Error::other(match &entry.facts {
                    files::Facts::Unreadable(reason) => {
                        format!("{}: {reason}", entry.path.display())
                    }
                    _ => crate::diagnostics::text(
                        "The selected file is still being checked. Try again when it is ready.",
                    )
                    .into(),
                }));
            }
            let offered = match filter {
                PathFilter::Everything => true,
                PathFilter::Directories => entry.is_directory(),
                PathFilter::Files => !entry.is_directory(),
            };
            if offered {
                paths.try_reserve(1).map_err(io::Error::other)?;
                paths.push(entry.path.clone());
            }
        }
        let cut = cut.then(|| CutContext::new(&paths)).transpose()?;
        Ok((paths, cut))
    }
}

impl Model {
    fn build(
        source: Arc<Source>,
        facts: Arc<HashMap<Id, Fact>>,
        query: Query,
        configuration: Configuration,
        mut selection: Bits,
        keep: Keep,
        cancelled: &mut dyn FnMut() -> bool,
    ) -> io::Result<Handle> {
        let (inputs, inputs_revision) = keep.inputs.clone().unwrap_or_else(|| {
            (
                FactsSession::new(source.len() as u64),
                InputRevision::default(),
            )
        });
        let mut view = Vec::new();
        view.try_reserve_exact(source.len())
            .map_err(io::Error::other)?;
        let mut total = 0;
        for (id, entry) in source.entries.iter().enumerate() {
            check(cancelled)?;
            let id = id as Id;
            total += u64::from(visible(&query, entry));
            if offered(&query, entry) {
                view.push(id);
            } else if selection.count != 0 {
                selection.set(id, false);
            }
        }
        if !query.arrival_order {
            Order::new(&source, &facts, &query).sort(&mut view, cancelled)?;
        }
        let mut model = Self {
            inputs,
            inputs_revision,
            source,
            facts,
            view: Arc::new(view),
            selection: Arc::new(selection),
            query,
            configuration,
            summary: Summary {
                total,
                ..Summary::default()
            },
            cursor: None,
            anchor: None,
            sample: Vec::new(),
            first_directory: None,
            selected_directory: None,
            automatic_selection: false,
            selection_ack: keep.selection_ack,
        };
        model.derive(&keep, cancelled)?;
        Ok(Handle(Arc::new(model)))
    }

    /// Work out the totals, the cached rows and the focus of a fresh view in
    /// one pass. A view whose selection emptied falls back to its first row.
    fn derive(&mut self, keep: &Keep, cancelled: &mut dyn FnMut() -> bool) -> io::Result<()> {
        let cursor_id = keep
            .cursor_path
            .as_deref()
            .and_then(|path| self.source.find(path));
        let anchor_id = keep
            .anchor_path
            .as_deref()
            .and_then(|path| self.source.find(path));
        let mut summary = Summary {
            total: self.summary.total,
            count: self.view.len() as u64,
            ..Summary::default()
        };
        let mut cursor = None;
        let mut anchor = None;
        let mut first_selected = None;
        let mut sample = Vec::new();
        let mut first_directory = None;
        let mut selected_directory = None;
        for (index, id) in self.view.iter().enumerate() {
            check(cancelled)?;
            let (index, id) = (index as u64, *id);
            let entry = self.entry(id);
            let room = self.room(id);
            let incomplete = self.incomplete(id);
            let remembered = self.remembered(id);
            let directory = entry.is_directory();
            summary.bytes = summary.bytes.saturating_add(room);
            summary.folders += u64::from(directory);
            summary.unverified += u64::from(!entry.facts_known());
            summary.incomplete_folders += u64::from(incomplete);
            summary.remembered_folders += u64::from(remembered);
            cache_directory(&mut first_directory, index, directory, true, || {
                self.row(id)
            });
            if self.selection.contains(id) {
                cache_selected(&mut sample, index, true, || self.row(id));
                cache_directory(&mut selected_directory, index, directory, true, || {
                    self.row(id)
                });
                summary.selected_bytes = summary.selected_bytes.saturating_add(room);
                summary.selected_folders += u64::from(directory);
                summary.selected_unverified += u64::from(!entry.facts_known());
                summary.selected_incomplete_folders += u64::from(incomplete);
                summary.selected_remembered_folders += u64::from(remembered);
                if first_selected.is_none() {
                    first_selected = Some((index, self.row(id)));
                }
            }
            if cursor_id == Some(id) {
                cursor = Some((index, self.row(id)));
            }
            if anchor_id == Some(id) {
                anchor = Some((index, u64::from(id), entry.path.clone()));
            }
        }
        cursor = cursor.or(first_selected);
        let mut automatic_selection = false;
        if self.selection.count == 0 && (keep.had_selection || !keep.had_rows) {
            cursor = self.view.first().map(|id| (0, self.row(*id)));
            if let Some((index, row)) = &cursor {
                let id = row.id as Id;
                automatic_selection = true;
                cache_selected(&mut sample, *index, true, || row.clone());
                cache_directory(
                    &mut selected_directory,
                    *index,
                    row.value.is_directory(),
                    true,
                    || row.clone(),
                );
                Arc::make_mut(&mut self.selection).set(id, true);
                summary.selected_bytes = self.room(id);
                summary.selected_folders = u64::from(row.value.is_directory());
                summary.selected_unverified = u64::from(!row.value.facts_known());
                summary.selected_incomplete_folders = u64::from(self.incomplete(id));
                summary.selected_remembered_folders = u64::from(self.remembered(id));
            }
        }
        summary.selected = self.selection.count;
        self.anchor = anchor.or_else(|| {
            cursor
                .as_ref()
                .map(|(index, row)| (*index, row.id, row.value.path.clone()))
        });
        self.cursor = cursor;
        self.summary = summary;
        self.sample = sample;
        self.first_directory = first_directory;
        self.selected_directory = selected_directory;
        self.automatic_selection = automatic_selection;
        Ok(())
    }

    fn keep(&self) -> Keep {
        Keep {
            inputs: Some((self.inputs.clone(), self.inputs_revision)),
            cursor_path: self.cursor.as_ref().map(|(_, row)| row.value.path.clone()),
            anchor_path: self.anchor.as_ref().map(|(_, _, path)| path.clone()),
            had_selection: self.selection.count != 0,
            had_rows: !self.view.is_empty(),
            selection_ack: self.selection_ack,
        }
    }

    fn transaction(&self) -> Self {
        Self {
            inputs: self.inputs.clone(),
            inputs_revision: self.inputs_revision,
            source: Arc::clone(&self.source),
            facts: Arc::clone(&self.facts),
            view: Arc::clone(&self.view),
            selection: Arc::clone(&self.selection),
            query: self.query.clone(),
            configuration: self.configuration.clone(),
            summary: self.summary,
            cursor: self.cursor.clone(),
            anchor: self.anchor.clone(),
            sample: self.sample.clone(),
            first_directory: self.first_directory.clone(),
            selected_directory: self.selected_directory.clone(),
            automatic_selection: false,
            selection_ack: self.selection_ack,
        }
    }

    fn entry(&self, id: Id) -> &Entry {
        &self.source.entries[id as usize]
    }

    fn room(&self, id: Id) -> u64 {
        let entry = self.entry(id);
        entry.room_with(total(entry, &self.facts, id))
    }

    fn incomplete(&self, id: Id) -> bool {
        self.entry(id).is_directory()
            && !self
                .facts
                .get(&id)
                .is_some_and(|fact| fact.done && fact.complete)
    }

    fn remembered(&self, id: Id) -> bool {
        self.entry(id).is_directory() && self.facts.get(&id).is_some_and(|fact| fact.remembered)
    }

    fn row(&self, id: Id) -> Row<Entry> {
        shown(&self.source, &self.facts, id)
    }

    fn row_at(&self, index: u64) -> io::Result<Row<Entry>> {
        usize::try_from(index)
            .ok()
            .and_then(|index| self.view.get(index))
            .map(|id| self.row(*id))
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "The row is no longer in this folder view",
                )
            })
    }

    fn measurement(&self, row: &Row<Entry>) -> Option<Measurement> {
        if !row.value.is_directory() {
            return None;
        }
        let fact = self.facts.get(&Id::try_from(row.id).ok()?)?;
        Some(Measurement {
            path: row.value.path.clone(),
            bytes: fact.bytes,
            items: fact.items,
            done: fact.done,
            complete: fact.complete,
            remembered: fact.remembered,
        })
    }

    fn reset_selection(&mut self, all: bool) {
        let len = self.source.len();
        self.selection = Arc::new(if all { Bits::all(len) } else { Bits::new(len) });
        self.sample.clear();
        self.selected_directory = if all {
            self.first_directory.clone()
        } else {
            None
        };
        let summary = &mut self.summary;
        summary.selected = self.selection.count;
        summary.selected_bytes = if all { summary.bytes } else { 0 };
        summary.selected_folders = if all { summary.folders } else { 0 };
        summary.selected_unverified = if all { summary.unverified } else { 0 };
        summary.selected_incomplete_folders = if all { summary.incomplete_folders } else { 0 };
        summary.selected_remembered_folders = if all { summary.remembered_folders } else { 0 };
    }

    fn choose(&mut self, index: u64, row: &Row<Entry>, selected: bool) {
        let id = row.id as Id;
        if self.selection.contains(id) != selected {
            Arc::make_mut(&mut self.selection).set(id, selected);
            cache_selected(&mut self.sample, index, selected, || row.clone());
            cache_directory(
                &mut self.selected_directory,
                index,
                row.value.is_directory(),
                selected,
                || row.clone(),
            );
            self.count(id, selected);
        }
        self.summary.selected = self.selection.count;
    }

    fn count(&mut self, id: Id, selected: bool) {
        let entry = self.entry(id);
        let (room, directory, unverified) = (
            self.room(id),
            u64::from(entry.is_directory()),
            u64::from(!entry.facts_known()),
        );
        let incomplete = u64::from(self.incomplete(id));
        let remembered = u64::from(self.remembered(id));
        let summary = &mut self.summary;
        if selected {
            summary.selected_bytes = summary.selected_bytes.saturating_add(room);
            summary.selected_folders += directory;
            summary.selected_unverified += unverified;
            summary.selected_incomplete_folders += incomplete;
            summary.selected_remembered_folders += remembered;
        } else {
            summary.selected_bytes = summary.selected_bytes.saturating_sub(room);
            summary.selected_folders -= directory;
            summary.selected_unverified -= unverified;
            summary.selected_incomplete_folders -= incomplete;
            summary.selected_remembered_folders -= remembered;
        }
    }

    fn change(
        &mut self,
        change: SelectionChange,
        cancelled: &mut dyn FnMut() -> bool,
    ) -> io::Result<()> {
        check(cancelled)?;
        let target = match change {
            SelectionChange::Only(index)
            | SelectionChange::Toggle(index)
            | SelectionChange::Cursor(index)
            | SelectionChange::Range { target: index, .. }
            | SelectionChange::Block { cursor: index, .. } => Some(index),
            SelectionChange::All => Some(self.cursor.as_ref().map_or(0, |(index, _)| *index)),
            SelectionChange::Clear => None,
        };
        if self.view.is_empty() {
            self.cursor = None;
            self.anchor = None;
            return Ok(());
        }
        let Some(index) = target else {
            self.reset_selection(false);
            self.cursor = None;
            self.anchor = None;
            return Ok(());
        };
        let row = self.row_at(index)?;
        match change {
            SelectionChange::Only(_) => {
                self.reset_selection(false);
                self.choose(index, &row, true);
            }
            SelectionChange::Toggle(_) => {
                let selected = !self.selection.contains(row.id as Id);
                self.choose(index, &row, selected);
            }
            SelectionChange::Cursor(_) | SelectionChange::Clear => {}
            SelectionChange::Block { block, how, .. } => {
                if how == Combine::Only {
                    self.reset_selection(false);
                }
                let view = Arc::clone(&self.view);
                for run in block.runs(view.len() as u64) {
                    for position in run {
                        check(cancelled)?;
                        let id = view[position as usize];
                        let before = self.selection.contains(id);
                        let chosen = how.chosen(before, true);
                        if chosen != before {
                            Arc::make_mut(&mut self.selection).set(id, chosen);
                            self.count(id, chosen);
                        }
                    }
                }
                self.summary.selected = self.selection.count;
                // Rows came and went anywhere among them, so the first few are found anew below.
                self.sample.clear();
                self.selected_directory = None;
            }
            SelectionChange::Range { additive, .. } => {
                let anchor = self
                    .anchor
                    .get_or_insert_with(|| {
                        self.cursor
                            .as_ref()
                            .map_or((index, row.id, row.value.path.clone()), |(index, row)| {
                                (*index, row.id, row.value.path.clone())
                            })
                    })
                    .0;
                if !additive {
                    self.reset_selection(false);
                }
                let view = Arc::clone(&self.view);
                let (source, facts) = (Arc::clone(&self.source), Arc::clone(&self.facts));
                for position in anchor.min(index)..=anchor.max(index) {
                    check(cancelled)?;
                    let id = *usize::try_from(position)
                        .ok()
                        .and_then(|position| view.get(position))
                        .ok_or_else(|| {
                            io::Error::new(
                                io::ErrorKind::UnexpectedEof,
                                "The selected range is incomplete",
                            )
                        })?;
                    if !self.selection.contains(id) {
                        let directory = source.entries[id as usize].is_directory();
                        cache_selected(&mut self.sample, position, true, || {
                            shown(&source, &facts, id)
                        });
                        cache_directory(
                            &mut self.selected_directory,
                            position,
                            directory,
                            true,
                            || shown(&source, &facts, id),
                        );
                        Arc::make_mut(&mut self.selection).set(id, true);
                        self.count(id, true);
                    }
                }
                self.summary.selected = self.selection.count;
            }
            SelectionChange::All => {
                if self.view.len() == self.source.len() {
                    self.reset_selection(true);
                } else {
                    self.reset_selection(false);
                    let mut selection = Bits::new(self.source.len());
                    for id in self.view.iter() {
                        check(cancelled)?;
                        selection.set(*id, true);
                    }
                    self.selection = Arc::new(selection);
                    let summary = &mut self.summary;
                    summary.selected = self.selection.count;
                    summary.selected_bytes = summary.bytes;
                    summary.selected_folders = summary.folders;
                    summary.selected_unverified = summary.unverified;
                    summary.selected_incomplete_folders = summary.incomplete_folders;
                    summary.selected_remembered_folders = summary.remembered_folders;
                    self.selected_directory = self.first_directory.clone();
                }
            }
        }
        if !matches!(change, SelectionChange::Range { .. }) {
            self.anchor = Some((index, row.id, row.value.path.clone()));
        }
        self.cursor = Some((index, row));
        self.automatic_selection = false;
        let wanted = self.selection.count.min(4) as usize;
        if self.sample.len() < wanted {
            let start = self.sample.last().map_or(0, |(index, _)| index + 1);
            let view = Arc::clone(&self.view);
            let (source, facts) = (Arc::clone(&self.source), Arc::clone(&self.facts));
            let mut position = start;
            while self.sample.len() < wanted {
                check(cancelled)?;
                let id = *usize::try_from(position)
                    .ok()
                    .and_then(|position| view.get(position))
                    .ok_or_else(|| {
                        io::Error::new(
                            io::ErrorKind::InvalidData,
                            "Selection storage does not match its folder view",
                        )
                    })?;
                if self.selection.contains(id) {
                    cache_selected(&mut self.sample, position, true, || {
                        shown(&source, &facts, id)
                    });
                }
                position += 1;
            }
        }
        if self.selected_directory.is_none() && self.summary.selected_folders != 0 {
            // Removing the representative may expose another selected folder.
            // Refill in this cancellable worker transaction, never on a page read.
            let view = Arc::clone(&self.view);
            for (position, id) in view.iter().enumerate() {
                check(cancelled)?;
                if self.selection.contains(*id) && self.entry(*id).is_directory() {
                    self.selected_directory = Some((position as u64, self.row(*id)));
                    break;
                }
            }
            if self.selected_directory.is_none() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "The selected folders do not match their folder view",
                ));
            }
        }
        Ok(())
    }
}

fn cache_directory(
    cached: &mut Option<(u64, Row<Entry>)>,
    index: u64,
    directory: bool,
    selected: bool,
    row: impl FnOnce() -> Row<Entry>,
) {
    if !directory {
        return;
    }
    if selected {
        if cached.as_ref().is_none_or(|(first, _)| index < *first) {
            *cached = Some((index, row()));
        }
    } else if cached.as_ref().is_some_and(|(first, _)| index == *first) {
        *cached = None;
    }
}

/// Keep 4 payloads (one past the 3-item sample limit) for a cheap transition back into the cache.
fn cache_selected(
    sample: &mut Vec<(u64, Row<Entry>)>,
    index: u64,
    selected: bool,
    row: impl FnOnce() -> Row<Entry>,
) {
    sample.retain(|(existing, _)| *existing != index);
    if selected && (sample.len() < 4 || sample.last().is_some_and(|(last, _)| index < *last)) {
        sample.push((index, row()));
        sample.sort_by_key(|(index, _)| *index);
        sample.truncate(4);
    }
}

fn check(cancelled: &mut dyn FnMut() -> bool) -> io::Result<()> {
    if cancelled() {
        Err(cancelled_error())
    } else {
        Ok(())
    }
}

fn cancelled_error() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "Directory listing cancelled")
}

#[cfg(test)]
#[path = "listing_model_tests.rs"]
mod tests;
