//! On-demand breadth-first search across local folders, with no background index.
//!
//! Names are searched as text while paths remain exact raw filesystem bytes.
//! The walker opens one directory at a time relative to the verified root
//! descriptor, streams bounded batches in breadth-first order (closest folders
//! first) and supports in-place query refinement without restarting from disk.
//!
//! When `include_contents` is enabled, regular text files whose names did not
//! match are also searched for the same query words (filename OR contents):
//! the first [`TEXT_PROBE`] bytes are checked for a zero byte before reading
//! further, text is streamed in bounded chunks up to [`CONTENT_BYTES`], and
//! files [`crate::privacy::withheld`] marks as private are never opened.

use std::collections::VecDeque;
use std::ffi::{OsStr, OsString};
use std::io::Read;
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};

use crate::files::{Entry, Facts, Filter, FilterEntry, Kind, PreviewRevision};
use crate::search::Query;

/// What kept part of a search from being read: SeedDesk's own sentence,
/// shown in the window's language whenever it is drawn, or the system's
/// words exactly as it gave them.
pub type Problem = crate::diagnostics::Presented;

fn about(key: &'static str, path: &Path, error: impl std::fmt::Display) -> Problem {
    let name = path.display().to_string();
    let error = error.to_string();
    crate::diagnostics::format_presented(
        key,
        &[("name", &name), ("error", &error)],
        "search.problem",
        format!("{name}\n{error}"),
    )
}

fn naming(key: &'static str, path: &Path) -> Problem {
    let name = path.display().to_string();
    crate::diagnostics::format_presented(key, &[("name", &name)], "search.problem", name.clone())
}

fn because(key: &'static str, error: impl std::fmt::Display) -> Problem {
    let error = error.to_string();
    crate::diagnostics::format_presented(key, &[("error", &error)], "search.problem", error.clone())
}

fn said(key: &'static str) -> Problem {
    crate::diagnostics::owned(key, &[]).into()
}

pub const BATCH_SIZE: usize = 64;
/// How many directory entries one step examines before yielding progress.
pub const PROGRESS_WORK: usize = 512;
/// How much of one file's beginning a search inside files reads.
pub const CONTENT_BYTES: usize = 4 * 1024 * 1024;
/// How far into a file a zero byte says it is not text.
pub const TEXT_PROBE: usize = 8 * 1024;
const CONTENT_CHUNK: usize = 64 * 1024;
/// How much file text one step reads before yielding progress to the window.
const PROGRESS_BYTES: usize = 8 * 1024 * 1024;
/// Paths under this use one openat2; longer ones step by component to avoid ENAMETOOLONG.
const SINGLE_OPEN_MAX_BYTES: usize = 3800;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Options {
    pub query: Query,
    /// When true, match filename OR regular text file contents.
    pub include_contents: bool,
    /// When false, skip dotfiles/dotdirs unless the query starts with `.`.
    pub show_hidden: bool,
    pub kinds: Filter,
}

impl Options {
    pub fn names(query: Query) -> Self {
        Self {
            query,
            include_contents: false,
            show_hidden: false,
            kinds: Filter::everything(),
        }
    }

    pub fn wants_hidden(&self) -> bool {
        self.show_hidden || self.query.words().iter().any(|word| word.starts_with('.'))
    }

    /// True when every possible match of `self` is guaranteed to also have
    /// matched `earlier`, so the active walk can tighten in place without
    /// restarting from disk.
    pub fn refines(&self, earlier: &Self) -> bool {
        if earlier.query.is_empty() || self.query.is_empty() {
            return false;
        }
        if self.kinds != earlier.kinds {
            return false;
        }
        if (self.include_contents && !earlier.include_contents)
            || (!self.include_contents && earlier.include_contents)
        {
            return false;
        }
        if self.wants_hidden() && !earlier.wants_hidden() {
            return false;
        }
        earlier.query.words().iter().all(|old_word| {
            self.query
                .words()
                .iter()
                .any(|new_word| new_word.contains(old_word.as_str()))
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Coverage {
    pub examined: u64,
    pub matches: u64,
    pub skipped: u64,
    pub links: u64,
    pub unreadable: u64,
    /// Files whose text a search inside files read.
    pub read: u64,
    /// Files a search inside files left alone because they are not text.
    pub not_text: u64,
    /// Files a search inside files did not open because their names say they
    /// are private.
    pub withheld: u64,
    /// The most recent problem, bounded independently of the tree's size.
    pub problem: Option<Problem>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Batch {
    pub entries: Vec<Entry>,
    /// Paths within `entries` that matched only through file contents (empty
    /// when `include_contents` is false). Used to prune on in-place refinement.
    pub content_only: Vec<PathBuf>,
    pub coverage: Coverage,
    pub complete: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DirEntryKind {
    Directory,
    File,
    Symlink,
    Other,
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DirItem {
    pub name: OsString,
    pub kind: DirEntryKind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum AccessError {
    /// Entry vanished or stopped being a directory between readdir and open.
    NotFound,
    /// A mount boundary was hit during lookup (`EXDEV`).
    Boundary(Problem),
    Other(Problem),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ContentCheck {
    Found { entry: Entry, bytes: usize },
    NotFound { bytes: usize },
    NotText { bytes: usize },
}

/// Small pre-stat filter probe using `d_type` + lossy name before touching disk.
struct Candidate<'a> {
    name: &'a str,
    kind: DirEntryKind,
}

impl FilterEntry for Candidate<'_> {
    fn is_directory(&self) -> bool {
        self.kind == DirEntryKind::Directory
    }
    fn is_unresolved_link(&self) -> bool {
        self.kind == DirEntryKind::Symlink
    }
    fn name(&self) -> &str {
        self.name
    }
}

/// Filesystem observations can be injected without permissions or real mounts.
pub(crate) trait Source {
    type Cursor;
    /// Open directory at `rel_dir` relative to the search root (empty for root).
    fn open_dir(&mut self, rel_dir: &Path) -> Result<Self::Cursor, AccessError>;
    fn next(&mut self, cursor: &mut Self::Cursor) -> Option<Result<DirItem, Problem>>;
    fn entry(
        &mut self,
        parent: &Self::Cursor,
        rel_path: &Path,
        name: &OsStr,
    ) -> Result<Entry, AccessError>;
    /// True if `rel_path` crosses onto another mount (checked without statting).
    fn boundary(&self, rel_path: &Path) -> bool;
    /// Full logical path shown to the user for `rel_path`.
    fn logical_path(&self, rel_path: &Path) -> PathBuf;
    /// Open regular file `name` inside `parent`, probe `TEXT_PROBE` for NUL
    /// bytes, stream up to `limit` bytes matching `query`, and return its
    /// `Entry` if matched.
    fn check_contents(
        &mut self,
        _parent: &Self::Cursor,
        rel_path: &Path,
        _name: &OsStr,
        _query: &Query,
        _limit: usize,
    ) -> Result<ContentCheck, AccessError> {
        Err(AccessError::Other(naming(
            "Could not read {name}",
            &self.logical_path(rel_path),
        )))
    }
    /// Re-verify whether an already-matched content file at logical `path`
    /// still matches a tightened `query`.
    fn recheck_contents(&mut self, _path: &Path, _query: &Query, _limit: usize) -> bool {
        false
    }
}

pub(crate) struct Walker<S: Source> {
    source: S,
    queue: VecDeque<PathBuf>,
    current: Option<(PathBuf, S::Cursor)>,
    options: Options,
    coverage: Coverage,
    complete: bool,
}

impl<S: Source> Walker<S> {
    pub(crate) fn new(mut source: S, options: Options) -> Result<Self, Problem> {
        let root_cursor = match source.open_dir(Path::new("")) {
            Ok(cursor) => cursor,
            Err(AccessError::Boundary(problem) | AccessError::Other(problem)) => {
                return Err(problem);
            }
            Err(AccessError::NotFound) => {
                return Err(naming(
                    "Could not read {name}",
                    &source.logical_path(Path::new("")),
                ));
            }
        };
        Ok(Self {
            source,
            queue: VecDeque::new(),
            current: Some((PathBuf::new(), root_cursor)),
            options,
            coverage: Coverage::default(),
            complete: false,
        })
    }

    /// Tighten the active query in place while keeping the BFS cursor intact.
    pub(crate) fn refine(&mut self, query: Query) {
        self.options.query = query;
    }

    pub(crate) fn coverage(&self) -> &Coverage {
        &self.coverage
    }

    pub(crate) fn still_matches_contents(&mut self, path: &Path) -> bool {
        if self.options.query.is_empty() {
            return true;
        }
        if crate::privacy::withheld(path) {
            return false;
        }
        self.source
            .recheck_contents(path, &self.options.query, CONTENT_BYTES)
    }

    fn abandon(&mut self) {
        self.current = None;
        self.queue.clear();
    }

    pub(crate) fn step(&mut self, cancelled: &mut impl FnMut() -> bool) -> Option<Batch> {
        let mut entries = Vec::new();
        let mut content_only = Vec::new();
        let mut work = 0usize;
        let mut bytes_budget = PROGRESS_BYTES;

        while work < PROGRESS_WORK && bytes_budget > 0 && entries.len() < BATCH_SIZE {
            if cancelled() {
                self.abandon();
                return None;
            }
            if self.current.is_none() {
                let Some(next_dir) = self.queue.pop_front() else {
                    self.complete = true;
                    break;
                };
                if self.source.boundary(&next_dir) {
                    let logical = self.source.logical_path(&next_dir);
                    self.coverage.skipped += 1;
                    self.coverage.problem =
                        Some(naming("Skipped mounted folder: {name}", &logical));
                    continue;
                }
                match self.source.open_dir(&next_dir) {
                    Ok(cursor) => self.current = Some((next_dir, cursor)),
                    Err(AccessError::NotFound) => continue,
                    Err(AccessError::Boundary(problem)) => {
                        self.coverage.skipped += 1;
                        self.coverage.problem = Some(problem);
                        continue;
                    }
                    Err(AccessError::Other(problem)) => {
                        self.coverage.unreadable += 1;
                        self.coverage.problem = Some(problem);
                        continue;
                    }
                }
            }

            let Some((rel_dir, cursor)) = self.current.as_mut() else {
                continue;
            };
            let item = match self.source.next(cursor) {
                None => {
                    self.current = None;
                    continue;
                }
                Some(Err(reason)) => {
                    self.coverage.unreadable += 1;
                    self.coverage.problem = Some(reason);
                    self.current = None;
                    continue;
                }
                Some(Ok(item)) => item,
            };

            if item.name == OsStr::new(".") || item.name == OsStr::new("..") {
                continue;
            }
            let hidden = item.name.as_bytes().starts_with(b".");
            if hidden && !self.options.wants_hidden() {
                continue;
            }

            self.coverage.examined += 1;
            work += 1;

            let rel_path = if rel_dir.as_os_str().is_empty() {
                PathBuf::from(&item.name)
            } else {
                rel_dir.join(&item.name)
            };
            // Check mount boundaries before any stat or directory open.
            if self.source.boundary(&rel_path) {
                let logical = self.source.logical_path(&rel_path);
                self.coverage.skipped += 1;
                self.coverage.problem = Some(naming("Skipped mounted folder: {name}", &logical));
                continue;
            }

            let lossy_name = item.name.to_string_lossy();
            let name_matches = self.options.query.matches(&lossy_name);

            match item.kind {
                DirEntryKind::Directory => {
                    self.queue.push_back(rel_path.clone());
                    if name_matches
                        && self.options.kinds.offers(&Candidate {
                            name: &lossy_name,
                            kind: DirEntryKind::Directory,
                        })
                    {
                        let Some((_, cursor)) = self.current.as_ref() else {
                            continue;
                        };
                        match self.source.entry(cursor, &rel_path, &item.name) {
                            Ok(entry) => {
                                self.coverage.matches += 1;
                                entries.push(entry);
                            }
                            Err(AccessError::NotFound) => {}
                            Err(AccessError::Boundary(problem)) => {
                                self.coverage.skipped += 1;
                                self.coverage.problem = Some(problem);
                            }
                            Err(AccessError::Other(problem)) => {
                                self.coverage.unreadable += 1;
                                self.coverage.problem = Some(problem);
                            }
                        }
                    }
                }
                DirEntryKind::File => {
                    if !self.options.kinds.offers(&Candidate {
                        name: &lossy_name,
                        kind: DirEntryKind::File,
                    }) {
                        continue;
                    }
                    if name_matches {
                        let Some((_, cursor)) = self.current.as_ref() else {
                            continue;
                        };
                        match self.source.entry(cursor, &rel_path, &item.name) {
                            Ok(entry) => {
                                self.coverage.matches += 1;
                                entries.push(entry);
                            }
                            Err(AccessError::NotFound) => {}
                            Err(AccessError::Boundary(problem)) => {
                                self.coverage.skipped += 1;
                                self.coverage.problem = Some(problem);
                            }
                            Err(AccessError::Other(problem)) => {
                                self.coverage.unreadable += 1;
                                self.coverage.problem = Some(problem);
                            }
                        }
                    } else if self.options.include_contents && !self.options.query.is_empty() {
                        let logical = self.source.logical_path(&rel_path);
                        if crate::privacy::withheld(&logical) {
                            self.coverage.withheld += 1;
                            continue;
                        }
                        let Some((_, cursor)) = self.current.as_ref() else {
                            continue;
                        };
                        match self.source.check_contents(
                            cursor,
                            &rel_path,
                            &item.name,
                            &self.options.query,
                            CONTENT_BYTES,
                        ) {
                            Ok(ContentCheck::Found { entry, bytes }) => {
                                bytes_budget = bytes_budget.saturating_sub(bytes.max(1));
                                self.coverage.read += 1;
                                self.coverage.matches += 1;
                                content_only.push(entry.path.clone());
                                entries.push(entry);
                            }
                            Ok(ContentCheck::NotFound { bytes }) => {
                                bytes_budget = bytes_budget.saturating_sub(bytes.max(1));
                                self.coverage.read += 1;
                            }
                            Ok(ContentCheck::NotText { bytes }) => {
                                bytes_budget = bytes_budget.saturating_sub(bytes.max(1));
                                self.coverage.not_text += 1;
                            }
                            Err(AccessError::NotFound) => {}
                            Err(AccessError::Boundary(problem)) => {
                                self.coverage.skipped += 1;
                                self.coverage.problem = Some(problem);
                            }
                            Err(AccessError::Other(problem)) => {
                                self.coverage.unreadable += 1;
                                self.coverage.problem = Some(problem);
                            }
                        }
                    }
                }
                DirEntryKind::Symlink => {
                    self.coverage.links += 1;
                    if name_matches
                        && self.options.kinds.offers(&Candidate {
                            name: &lossy_name,
                            kind: DirEntryKind::Symlink,
                        })
                    {
                        let Some((_, cursor)) = self.current.as_ref() else {
                            continue;
                        };
                        match self.source.entry(cursor, &rel_path, &item.name) {
                            Ok(entry) => {
                                self.coverage.matches += 1;
                                entries.push(entry);
                            }
                            Err(AccessError::NotFound) => {}
                            Err(AccessError::Boundary(problem)) => {
                                self.coverage.skipped += 1;
                                self.coverage.problem = Some(problem);
                            }
                            Err(AccessError::Other(problem)) => {
                                self.coverage.unreadable += 1;
                                self.coverage.problem = Some(problem);
                            }
                        }
                    }
                }
                DirEntryKind::Other => {
                    if name_matches
                        && self.options.kinds.offers(&Candidate {
                            name: &lossy_name,
                            kind: DirEntryKind::Other,
                        })
                    {
                        let Some((_, cursor)) = self.current.as_ref() else {
                            continue;
                        };
                        match self.source.entry(cursor, &rel_path, &item.name) {
                            Ok(entry) => {
                                self.coverage.matches += 1;
                                entries.push(entry);
                            }
                            Err(AccessError::NotFound) => {}
                            Err(AccessError::Boundary(problem)) => {
                                self.coverage.skipped += 1;
                                self.coverage.problem = Some(problem);
                            }
                            Err(AccessError::Other(problem)) => {
                                self.coverage.unreadable += 1;
                                self.coverage.problem = Some(problem);
                            }
                        }
                    }
                }
                DirEntryKind::Unknown => {
                    let Some((_, cursor)) = self.current.as_ref() else {
                        continue;
                    };
                    let entry = match self.source.entry(cursor, &rel_path, &item.name) {
                        Ok(entry) => entry,
                        Err(AccessError::NotFound) => continue,
                        Err(AccessError::Boundary(problem)) => {
                            self.coverage.skipped += 1;
                            self.coverage.problem = Some(problem);
                            continue;
                        }
                        Err(AccessError::Other(problem)) => {
                            self.coverage.unreadable += 1;
                            self.coverage.problem = Some(problem);
                            continue;
                        }
                    };
                    if entry.link {
                        self.coverage.links += 1;
                    } else if entry.is_directory() {
                        self.queue.push_back(rel_path.clone());
                    }
                    if !self.options.kinds.offers(&entry) {
                        continue;
                    }
                    if name_matches {
                        self.coverage.matches += 1;
                        entries.push(entry);
                    } else if self.options.include_contents
                        && !self.options.query.is_empty()
                        && entry.kind == Kind::File
                        && !entry.link
                    {
                        if crate::privacy::withheld(&entry.path) {
                            self.coverage.withheld += 1;
                            continue;
                        }
                        let Some((_, cursor)) = self.current.as_ref() else {
                            continue;
                        };
                        match self.source.check_contents(
                            cursor,
                            &rel_path,
                            &item.name,
                            &self.options.query,
                            CONTENT_BYTES,
                        ) {
                            Ok(ContentCheck::Found { entry, bytes }) => {
                                bytes_budget = bytes_budget.saturating_sub(bytes.max(1));
                                self.coverage.read += 1;
                                self.coverage.matches += 1;
                                content_only.push(entry.path.clone());
                                entries.push(entry);
                            }
                            Ok(ContentCheck::NotFound { bytes }) => {
                                bytes_budget = bytes_budget.saturating_sub(bytes.max(1));
                                self.coverage.read += 1;
                            }
                            Ok(ContentCheck::NotText { bytes }) => {
                                bytes_budget = bytes_budget.saturating_sub(bytes.max(1));
                                self.coverage.not_text += 1;
                            }
                            Err(AccessError::NotFound) => {}
                            Err(AccessError::Boundary(problem)) => {
                                self.coverage.skipped += 1;
                                self.coverage.problem = Some(problem);
                            }
                            Err(AccessError::Other(problem)) => {
                                self.coverage.unreadable += 1;
                                self.coverage.problem = Some(problem);
                            }
                        }
                    }
                }
            }
        }

        if cancelled() {
            self.abandon();
            return None;
        }
        Some(Batch {
            entries,
            content_only,
            coverage: self.coverage.clone(),
            complete: self.complete,
        })
    }
}

/// Probe up to `TEXT_PROBE` bytes for NUL bytes, then stream up to `limit`
/// bytes in chunks matching every folded word of `query`.
pub(crate) fn stream_matches_query<R: Read>(
    reader: &mut R,
    query: &Query,
    limit: usize,
) -> std::io::Result<StreamMatch> {
    let probe_limit = TEXT_PROBE.min(limit);
    let mut probe = Vec::with_capacity(probe_limit.min(CONTENT_CHUNK));
    read_up_to(reader, &mut probe, probe_limit)?;
    if probe.contains(&0) {
        return Ok(StreamMatch::NotText { bytes: probe.len() });
    }
    let words = query.words();
    if words.is_empty() {
        return Ok(StreamMatch::Found { bytes: probe.len() });
    }

    let mut matched = vec![false; words.len()];
    let mut remaining = words.len();
    let overlap = words
        .iter()
        .map(String::len)
        .max()
        .unwrap_or(0)
        .saturating_mul(4)
        .clamp(64, 4096);

    let mut total_bytes = probe.len();
    let mut window = probe;
    check_chunk(&window, words, &mut matched, &mut remaining);
    if remaining == 0 {
        return Ok(StreamMatch::Found { bytes: total_bytes });
    }

    let mut scratch = Vec::with_capacity(CONTENT_CHUNK);
    while total_bytes < limit {
        let to_read = CONTENT_CHUNK.min(limit - total_bytes);
        scratch.clear();
        read_up_to(reader, &mut scratch, to_read)?;
        if scratch.is_empty() {
            break;
        }
        total_bytes += scratch.len();
        let keep = window.len().min(overlap);
        let tail_start = window.len() - keep;
        window.drain(..tail_start);
        window.extend_from_slice(&scratch);
        check_chunk(&window, words, &mut matched, &mut remaining);
        if remaining == 0 {
            return Ok(StreamMatch::Found { bytes: total_bytes });
        }
    }

    Ok(StreamMatch::NotFound { bytes: total_bytes })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StreamMatch {
    NotText { bytes: usize },
    Found { bytes: usize },
    NotFound { bytes: usize },
}

fn read_up_to<R: Read>(reader: &mut R, out: &mut Vec<u8>, limit: usize) -> std::io::Result<()> {
    let mut buf = [0u8; 8192];
    while out.len() < limit {
        let want = buf.len().min(limit - out.len());
        match reader.read(&mut buf[..want]) {
            Ok(0) => break,
            Ok(n) => out.extend_from_slice(&buf[..n]),
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

fn check_chunk(bytes: &[u8], words: &[String], matched: &mut [bool], remaining: &mut usize) {
    let text = String::from_utf8_lossy(bytes);
    let folded = crate::search::fold(&text);
    let joined = folded.contains('-').then(|| folded.replace('-', ""));
    let apart = folded.replace('-', " ");
    for (index, word) in words.iter().enumerate() {
        if matched[index] {
            continue;
        }
        if apart.contains(word.as_str())
            || joined
                .as_deref()
                .is_some_and(|text| text.contains(word.as_str()))
        {
            matched[index] = true;
            *remaining -= 1;
            if *remaining == 0 {
                break;
            }
        }
    }
}

pub(crate) struct Local {
    mounts: crate::filesystem_scope::MountTable,
    mount: u64,
    logical_root: PathBuf,
    resolved_root: PathBuf,
    root_fd: Option<rustix::fd::OwnedFd>,
}

impl Local {
    pub(crate) fn new(root: &Path) -> Result<Self, Problem> {
        if !root.is_absolute() || root.components().any(|c| matches!(c, Component::ParentDir)) {
            return Err(said("Choose an absolute local folder path without '..'."));
        }
        let mounts = crate::filesystem_scope::MountTable::read()?;
        // Refuse an obviously remote, virtual, or automounted root or ancestor
        // before touching the filesystem at all.
        Self::validate_ancestors(root, &mounts)?;
        let (resolved_root, root_fd, mount) = Self::open_and_verify_root(root, &mounts)?;
        Ok(Self {
            mounts,
            mount,
            logical_root: root.to_path_buf(),
            resolved_root,
            root_fd: Some(root_fd),
        })
    }

    fn validate_ancestors(
        root: &Path,
        mounts: &crate::filesystem_scope::MountTable,
    ) -> Result<(), Problem> {
        for ancestor in root.ancestors() {
            if !mounts.mount_for(ancestor).is_some_and(|m| m.local_files()) {
                return Err(said(
                    "Search subfolders supports local folders only. Network, virtual, portal and automatically mounted folders cannot be searched here.",
                ));
            }
        }
        Ok(())
    }

    #[cfg(test)]
    fn with_mounts(
        root: &Path,
        mounts: crate::filesystem_scope::MountTable,
    ) -> Result<Self, Problem> {
        Self::validate_ancestors(root, &mounts)?;
        let mount = mounts.mount_for(root).unwrap().id;
        Ok(Self {
            mounts,
            mount,
            logical_root: root.to_path_buf(),
            resolved_root: root.to_path_buf(),
            root_fd: None,
        })
    }

    fn checked_mount_in(
        mounts: &crate::filesystem_scope::MountTable,
        path: &Path,
        observed: Option<u64>,
    ) -> Result<u64, Problem> {
        match mounts.mount_for(path) {
            Some(m) if m.local_files() && observed == Some(m.id) => Ok(m.id),
            _ => Err(said(
                "This folder's mount changed or could not be checked. Choose the folder again.",
            )),
        }
    }

    #[cfg(test)]
    fn checked_mount(&self, path: &Path, observed: Option<u64>) -> Result<(), Problem> {
        Self::checked_mount_in(&self.mounts, path, observed).map(|_| ())
    }

    fn check_fd_in(
        mounts: &crate::filesystem_scope::MountTable,
        path: &Path,
        fd: &rustix::fd::OwnedFd,
    ) -> Result<u64, Problem> {
        let stat = rustix::fs::statx(
            fd,
            "",
            rustix::fs::AtFlags::EMPTY_PATH,
            rustix::fs::StatxFlags::MNT_ID,
        )
        .map_err(|e| because("Could not check this folder's mount: {error}", e))?;
        Self::checked_mount_in(
            mounts,
            path,
            (stat.stx_mask & rustix::fs::StatxFlags::MNT_ID.bits() != 0).then_some(stat.stx_mnt_id),
        )
    }

    /// Resolve the person-chosen root directory once (allowing symlinks on the
    /// way to the root itself, such as `~/Projects -> /data/projects` or
    /// `/home -> /var/home`), then verify its real mount before any descent.
    fn open_and_verify_root(
        logical_root: &Path,
        mounts: &crate::filesystem_scope::MountTable,
    ) -> Result<(PathBuf, rustix::fd::OwnedFd, u64), Problem> {
        use rustix::fs::{openat2, Mode, OFlags, ResolveFlags, CWD};
        use std::os::fd::AsRawFd;

        let path_fd = openat2(
            CWD,
            logical_root,
            OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
            ResolveFlags::NO_MAGICLINKS,
        )
        .map_err(|e| about("Could not check {name}: {error}", logical_root, e))?;

        // descriptor-path: in-process readlink resolves the opened root descriptor inside this process only.
        let resolved = std::fs::read_link(format!("/proc/self/fd/{}", path_fd.as_raw_fd()))
            .map_err(|e| about("Could not check {name}: {error}", logical_root, e))?;
        Self::validate_ancestors(&resolved, mounts)?;
        Self::check_fd_in(mounts, &resolved, &path_fd)?;

        let root_fd = openat2(
            &path_fd,
            ".",
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
            ResolveFlags::BENEATH
                | ResolveFlags::NO_XDEV
                | ResolveFlags::NO_SYMLINKS
                | ResolveFlags::NO_MAGICLINKS,
        )
        .map_err(|e| about("Could not read {name}: {error}", logical_root, e))?;
        let mount = Self::check_fd_in(mounts, &resolved, &root_fd)?;
        Ok((resolved, root_fd, mount))
    }

    fn map_open_error(
        &self,
        key: &'static str,
        rel_path: &Path,
        err: rustix::io::Errno,
    ) -> AccessError {
        let logical = self.logical_path(rel_path);
        match err {
            rustix::io::Errno::NOENT | rustix::io::Errno::NOTDIR => AccessError::NotFound,
            rustix::io::Errno::XDEV => {
                AccessError::Boundary(naming("Skipped mounted folder: {name}", &logical))
            }
            _ => AccessError::Other(about(key, &logical, err)),
        }
    }

    fn open_rel_dir_fd(&self, rel_dir: &Path) -> Result<rustix::fd::OwnedFd, AccessError> {
        use rustix::fs::{openat2, Mode, OFlags, ResolveFlags};
        let root_fd = self.root_fd.as_ref().ok_or_else(|| {
            AccessError::Other(naming("Could not read {name}", &self.logical_path(rel_dir)))
        })?;
        let resolve = ResolveFlags::BENEATH
            | ResolveFlags::NO_XDEV
            | ResolveFlags::NO_SYMLINKS
            | ResolveFlags::NO_MAGICLINKS;
        if rel_dir.as_os_str().is_empty() {
            return openat2(
                root_fd,
                ".",
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
                Mode::empty(),
                resolve,
            )
            .map_err(|e| self.map_open_error("Could not read {name}: {error}", rel_dir, e));
        }
        if rel_dir.as_os_str().as_bytes().len() < SINGLE_OPEN_MAX_BYTES {
            return openat2(
                root_fd,
                rel_dir,
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW,
                Mode::empty(),
                resolve,
            )
            .map_err(|e| self.map_open_error("Could not read {name}: {error}", rel_dir, e));
        }
        // Very deep relative path: step component-by-component with O(1) FDs.
        let mut current = openat2(
            root_fd,
            ".",
            OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
            resolve,
        )
        .map_err(|e| self.map_open_error("Could not read {name}: {error}", rel_dir, e))?;
        let mut walked = PathBuf::new();
        for component in rel_dir.components() {
            let Component::Normal(name) = component else {
                continue;
            };
            walked.push(name);
            current = openat2(
                &current,
                name,
                OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW,
                Mode::empty(),
                resolve,
            )
            .map_err(|e| self.map_open_error("Could not read {name}: {error}", &walked, e))?;
        }
        openat2(
            &current,
            ".",
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
            resolve,
        )
        .map_err(|e| self.map_open_error("Could not read {name}: {error}", rel_dir, e))
    }

    fn build_entry(logical_path: PathBuf, stat: &rustix::fs::Stat) -> Entry {
        use rustix::fs::FileType;
        let kind = FileType::from_raw_mode(stat.st_mode);
        let is_link = kind == FileType::Symlink;
        Entry {
            name: logical_path
                .file_name()
                .map_or_else(String::new, |name| name.to_string_lossy().into_owned()),
            path: logical_path,
            kind: if kind == FileType::Directory {
                Kind::Directory
            } else if kind == FileType::RegularFile {
                Kind::File
            } else {
                Kind::Other
            },
            link: is_link,
            size: stat.st_size.max(0) as u64,
            total: None,
            modified: Some(stat.st_mtime),
            preview_revision: (kind == FileType::RegularFile).then(|| {
                PreviewRevision::from_raw(
                    stat.st_mtime,
                    stat.st_mtime_nsec as i64,
                    stat.st_dev,
                    stat.st_ino,
                )
            }),
            executable: kind == FileType::RegularFile && stat.st_mode & 0o111 != 0,
            // Symlinks stay Pending so link targets are never followed during
            // search, while the listing/opening layer resolves them on demand.
            facts: if is_link {
                Facts::Pending
            } else {
                Facts::Known
            },
        }
    }
}

impl Source for Local {
    type Cursor = rustix::fs::Dir;

    fn open_dir(&mut self, rel_dir: &Path) -> Result<Self::Cursor, AccessError> {
        let fd = self.open_rel_dir_fd(rel_dir)?;
        rustix::fs::Dir::new(fd).map_err(|e| AccessError::Other(Problem::from(e.to_string())))
    }

    fn next(&mut self, cursor: &mut Self::Cursor) -> Option<Result<DirItem, Problem>> {
        use rustix::fs::FileType;
        cursor.read().map(|entry| {
            entry
                .map(|e| {
                    let kind = match e.file_type() {
                        FileType::Directory => DirEntryKind::Directory,
                        FileType::RegularFile => DirEntryKind::File,
                        FileType::Symlink => DirEntryKind::Symlink,
                        FileType::Unknown => DirEntryKind::Unknown,
                        _ => DirEntryKind::Other,
                    };
                    DirItem {
                        name: OsStr::from_bytes(e.file_name().to_bytes()).to_owned(),
                        kind,
                    }
                })
                .map_err(|e| because("A folder could not be read: {error}", e))
        })
    }

    fn entry(
        &mut self,
        parent: &Self::Cursor,
        rel_path: &Path,
        name: &OsStr,
    ) -> Result<Entry, AccessError> {
        use rustix::fs::{fstat, openat2, Mode, OFlags, ResolveFlags};
        let parent_fd = parent
            .fd()
            .map_err(|e| AccessError::Other(Problem::from(e.to_string())))?;
        let fd = openat2(
            parent_fd,
            name,
            OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
            ResolveFlags::BENEATH
                | ResolveFlags::NO_XDEV
                | ResolveFlags::NO_SYMLINKS
                | ResolveFlags::NO_MAGICLINKS,
        )
        .map_err(|e| self.map_open_error("Could not inspect {name}: {error}", rel_path, e))?;
        let stat = fstat(fd).map_err(|e| AccessError::Other(Problem::from(e.to_string())))?;
        Ok(Self::build_entry(self.logical_path(rel_path), &stat))
    }

    fn boundary(&self, rel_path: &Path) -> bool {
        let resolved = if rel_path.as_os_str().is_empty() {
            self.resolved_root.clone()
        } else {
            self.resolved_root.join(rel_path)
        };
        self.mounts.is_boundary(&resolved, self.mount)
    }

    fn logical_path(&self, rel_path: &Path) -> PathBuf {
        if rel_path.as_os_str().is_empty() {
            self.logical_root.clone()
        } else {
            self.logical_root.join(rel_path)
        }
    }

    fn check_contents(
        &mut self,
        parent: &Self::Cursor,
        rel_path: &Path,
        name: &OsStr,
        query: &Query,
        limit: usize,
    ) -> Result<ContentCheck, AccessError> {
        use rustix::fs::{fstat, openat2, FileType, Mode, OFlags, ResolveFlags};
        let parent_fd = parent
            .fd()
            .map_err(|e| AccessError::Other(Problem::from(e.to_string())))?;
        // NONBLOCK keeps a file swapped for a pipe since it was looked at from
        // holding the walk; the type is checked again on what was opened.
        let fd = openat2(
            parent_fd,
            name,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK | OFlags::NOCTTY,
            Mode::empty(),
            ResolveFlags::BENEATH
                | ResolveFlags::NO_XDEV
                | ResolveFlags::NO_SYMLINKS
                | ResolveFlags::NO_MAGICLINKS,
        )
        .map_err(|e| self.map_open_error("Could not read {name}: {error}", rel_path, e))?;
        let stat = fstat(&fd).map_err(|e| AccessError::Other(Problem::from(e.to_string())))?;
        if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile {
            return Err(AccessError::NotFound);
        }
        let mut file = std::fs::File::from(fd);
        match stream_matches_query(&mut file, query, limit) {
            Ok(StreamMatch::NotText { bytes }) => Ok(ContentCheck::NotText { bytes }),
            Ok(StreamMatch::NotFound { bytes }) => Ok(ContentCheck::NotFound { bytes }),
            Ok(StreamMatch::Found { bytes }) => Ok(ContentCheck::Found {
                entry: Self::build_entry(self.logical_path(rel_path), &stat),
                bytes,
            }),
            Err(error) => Err(AccessError::Other(about(
                "Could not read {name}: {error}",
                &self.logical_path(rel_path),
                error,
            ))),
        }
    }

    fn recheck_contents(&mut self, path: &Path, query: &Query, limit: usize) -> bool {
        use rustix::fs::{fstat, openat2, FileType, Mode, OFlags, ResolveFlags};
        let Ok(rel) = path.strip_prefix(&self.logical_root) else {
            return false;
        };
        let Some(name) = rel.file_name() else {
            return false;
        };
        let parent_rel = rel.parent().unwrap_or(Path::new(""));
        let Ok(parent_fd) = self.open_rel_dir_fd(parent_rel) else {
            return false;
        };
        let Ok(fd) = openat2(
            &parent_fd,
            name,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK | OFlags::NOCTTY,
            Mode::empty(),
            ResolveFlags::BENEATH
                | ResolveFlags::NO_XDEV
                | ResolveFlags::NO_SYMLINKS
                | ResolveFlags::NO_MAGICLINKS,
        ) else {
            return false;
        };
        let Ok(stat) = fstat(&fd) else {
            return false;
        };
        if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile {
            return false;
        }
        let mut file = std::fs::File::from(fd);
        matches!(
            stream_matches_query(&mut file, query, limit),
            Ok(StreamMatch::Found { .. })
        )
    }
}

/// A resumable streaming local search. Directory handles stay with the worker
/// that owns it.
pub struct Walk(Walker<Local>);

impl Walk {
    pub fn step(&mut self, cancelled: &mut impl FnMut() -> bool) -> Option<Batch> {
        self.0.step(cancelled)
    }

    pub fn refine(&mut self, query: Query) {
        self.0.refine(query);
    }

    pub fn coverage(&self) -> &Coverage {
        self.0.coverage()
    }

    pub fn still_matches_contents(&mut self, path: &Path) -> bool {
        self.0.still_matches_contents(path)
    }
}

/// Begin a streaming local search without entering other filesystems or
/// following links below `root`.
pub fn start(root: PathBuf, options: Options) -> Result<Walk, Problem> {
    Ok(Walk(Walker::new(Local::new(&root)?, options)?))
}

#[cfg(test)]
#[path = "file_search_tests.rs"]
mod tests;
