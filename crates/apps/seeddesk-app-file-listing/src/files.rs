//! Linux file names are arbitrary bytes, so the drawn name may be lossy while the stored path stays
//! exact. Operations must always act on the exact path, never the drawn name.

use crate::explorer_locale as ui;
use std::cmp::Ordering;
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};

use crate::localtime::unix_seconds;

#[path = "listing_entry.rs"]
mod listing_entry;
pub use listing_entry::{scan_observed, ScanOutcome};

/// What an entry is, after following it if it is a link.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Directory,
    File,
    /// A socket, a device node, a pipe, or a link with nothing at the end.
    Other,
}

/// Filesystem identity and complete modification time used only for previews.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PreviewRevision {
    seconds: i64,
    nanoseconds: i64,
    device: u64,
    inode: u64,
}

impl PreviewRevision {
    pub fn of(data: &fs::Metadata) -> Self {
        Self {
            seconds: data.mtime(),
            nanoseconds: data.mtime_nsec(),
            device: data.dev(),
            inode: data.ino(),
        }
    }

    pub const fn from_raw(seconds: i64, nanoseconds: i64, device: u64, inode: u64) -> Self {
        Self {
            seconds,
            nanoseconds,
            device,
            inode,
        }
    }
}

/// Name reading is separate from statting; until Facts::Known, kind, size, modified,
/// preview_revision, and executable are placeholders that must never be presented or acted on as
/// measured.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Facts {
    #[default]
    Known,
    /// A link whose target has not been looked at yet.
    Pending,
    Unreadable(String),
}

/// How much of a directory one reading covered: names the directory itself
/// could not hand over are not in the listing at all, so the listing is not
/// the whole directory.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Coverage {
    pub skipped: usize,
    /// What the system said about them, the first few only.
    pub problems: Vec<String>,
}

/// The most problems one listing keeps the words of. The count stays exact.
const KEPT_PROBLEMS: usize = 8;

impl Coverage {
    fn skip(&mut self, problem: String) {
        self.skipped += 1;
        if self.problems.len() < KEPT_PROBLEMS {
            self.problems.push(problem);
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Listing {
    pub entries: Vec<Entry>,
    pub coverage: Coverage,
}

impl From<Vec<Entry>> for Listing {
    fn from(entries: Vec<Entry>) -> Self {
        Self {
            entries,
            coverage: Coverage::default(),
        }
    }
}

impl Listing {
    /// Whether this is the whole directory with every entry's details read:
    /// nothing skipped and nothing unreadable. Details still on their way do
    /// not make a listing incomplete.
    pub fn complete(&self) -> bool {
        self.coverage.skipped == 0
            && !self
                .entries
                .iter()
                .any(|entry| matches!(entry.facts, Facts::Unreadable(_)))
    }

    /// What went wrong reading this directory, one line per problem, for a
    /// notice's detail. Nothing when it is [`Listing::complete`].
    pub fn problems(&self) -> Option<String> {
        let mut lines = self.coverage.problems.clone();
        let unreadable = self.entries.iter().filter_map(|entry| match &entry.facts {
            Facts::Unreadable(reason) => Some(format!("{}: {reason}", entry.path.display())),
            _ => None,
        });
        lines.extend(unreadable.take(KEPT_PROBLEMS));
        (!lines.is_empty()).then(|| lines.join("\n"))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// Exactly where it is. Everything done to the entry is done to this.
    pub path: PathBuf,
    /// What to draw, which may be a lossy rendering of a name that is not
    /// text.
    pub name: String,
    pub kind: Kind,
    /// Whether the name is a symbolic link, whatever it points at.
    pub link: bool,
    pub size: u64,
    /// Recursive size below a directory, filled in asynchronously by crate::sizes; a directory's
    /// own stat size reflects only its name table, not its contents.
    pub total: Option<u64>,
    /// Seconds since the epoch, or nothing when the file states none.
    pub modified: Option<i64>,
    /// No additional filesystem read is needed when queuing a preview.
    pub preview_revision: Option<PreviewRevision>,
    /// Whether this is an executable regular file; intentionally false for directories because Unix
    /// sets +x on directories for traversal, not execution.
    pub executable: bool,
    pub facts: Facts,
}

impl Entry {
    pub const fn is_directory(&self) -> bool {
        matches!(self.kind, Kind::Directory)
    }

    pub const fn facts_known(&self) -> bool {
        matches!(self.facts, Facts::Known)
    }

    /// File size or measured directory total, returning 0 for unmeasured directories (ignoring
    /// dirent size) and non-Known facts. Callers summing sizes must treat 0 as a lower bound ("at
    /// least"), not exact.
    pub const fn room(&self) -> u64 {
        self.room_with(self.total)
    }

    pub const fn room_with(&self, total: Option<u64>) -> u64 {
        if !self.facts_known() {
            return 0;
        }
        match total {
            Some(total) => total,
            None if self.is_directory() => 0,
            None => self.size,
        }
    }

    pub fn hidden(&self) -> bool {
        self.name.starts_with('.')
    }

    pub fn heap_bytes(&self) -> usize {
        self.path
            .capacity()
            .saturating_add(self.name.capacity())
            .saturating_add(match &self.facts {
                Facts::Unreadable(reason) => reason.capacity(),
                Facts::Known | Facts::Pending => 0,
            })
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Column {
    #[default]
    Name,
    Location,
    Size,
    Modified,
    /// The folder a trashed item was in, and when it was deleted.
    Original,
    Deleted,
}

impl Column {
    pub fn heading(self) -> &'static str {
        match self {
            Self::Name => ui::text("Name"),
            Self::Location => ui::text("Location"),
            Self::Size => ui::text("Size"),
            Self::Modified => ui::text("Modified"),
            Self::Original => ui::text("column.original"),
            Self::Deleted => ui::text("column.deleted"),
        }
    }

    /// The order this column is most useful in the first time it is chosen:
    /// names and locations read forwards, sizes and dates read biggest and
    /// newest first.
    pub const fn natural_order(self) -> bool {
        matches!(self, Self::Name | Self::Location | Self::Original)
    }
}

/// How the list is ordered: the shared order of a table, by one of the
/// browser's columns. A press on a heading turns it with
/// `sort.toggled(column, column.natural_order())`.
pub type Sort = seeddesk_app_ui::sort::Sort<Column>;

/// Reads a directory following symlinks, failing if the directory cannot be opened or any name or
/// entry is unreadable; use list_detailed for partial directories.
pub fn list(directory: &Path) -> Result<Vec<Entry>, String> {
    let listing = list_detailed(directory, LinkPolicy::Follow)?;
    if let Some(problems) = listing.problems() {
        return Err(format!(
            "{}: {}\n{problems}",
            directory.display(),
            crate::diagnostics::text("not every entry could be read")
        ));
    }
    Ok(listing.entries)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkPolicy {
    Follow,
    /// List the link with [`Facts::Pending`] and leave its target to be
    /// looked at separately, so a target on stalled storage holds up nothing.
    Defer,
    /// Describe the link itself and never look at its target: Trash keeps
    /// links as links, and their targets are nobody's business there.
    Own,
}

/// Reads a directory as far as possible, failing only when the directory itself cannot be opened.
pub fn list_detailed(directory: &Path, links: LinkPolicy) -> Result<Listing, String> {
    list_observed(directory, &mut || false, links)
        .map(|listing| listing.expect("unrestricted listings never defer"))
}

/// None means the owner cancelled the scan. Its partial rows are never published.
pub(crate) fn list_observed(
    directory: &Path,
    cancelled: &mut dyn FnMut() -> bool,
    links: LinkPolicy,
) -> Result<Option<Listing>, String> {
    list_detailed_with(&mut LocalReader, directory, cancelled, links)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Observed {
    pub kind: Kind,
    pub link: bool,
    pub size: u64,
    pub modified: Option<i64>,
    pub revision: Option<PreviewRevision>,
    pub mode: u32,
}

impl Observed {
    fn of(data: &fs::Metadata) -> Self {
        let kind = if data.is_dir() {
            Kind::Directory
        } else if data.is_file() {
            Kind::File
        } else {
            Kind::Other
        };
        Self {
            kind,
            link: data.file_type().is_symlink(),
            size: data.len(),
            modified: data.modified().ok().map(unix_seconds),
            revision: Some(PreviewRevision::of(data)),
            mode: data.permissions().mode(),
        }
    }
}

/// The filesystem questions a listing asks, so tests can answer them with
/// failures no real directory reliably produces.
pub trait DirectoryReader {
    fn names(
        &mut self,
        directory: &Path,
    ) -> std::io::Result<Box<dyn Iterator<Item = std::io::Result<std::ffi::OsString>>>>;
    fn lstat(&mut self, path: &Path) -> std::io::Result<Observed>;
    fn stat(&mut self, path: &Path) -> std::io::Result<Observed>;
}

pub struct LocalReader;

impl DirectoryReader for LocalReader {
    fn names(
        &mut self,
        directory: &Path,
    ) -> std::io::Result<Box<dyn Iterator<Item = std::io::Result<std::ffi::OsString>>>> {
        Ok(Box::new(
            fs::read_dir(directory)?.map(|entry| entry.map(|entry| entry.file_name())),
        ))
    }
    fn lstat(&mut self, path: &Path) -> std::io::Result<Observed> {
        fs::symlink_metadata(path).map(|data| Observed::of(&data))
    }
    fn stat(&mut self, path: &Path) -> std::io::Result<Observed> {
        fs::metadata(path).map(|data| Observed::of(&data))
    }
}

/// Stats each entry with lstat first so regular entries never block on link targets. Vanished
/// entries are dropped; other lstat failures become Facts::Unreadable without falling back to stat.
pub fn list_detailed_with(
    reader: &mut dyn DirectoryReader,
    directory: &Path,
    cancelled: &mut dyn FnMut() -> bool,
    links: LinkPolicy,
) -> Result<Option<Listing>, String> {
    let mut listing = Listing::default();
    let outcome = listing_entry::observe_with(reader, directory, links, cancelled, &mut |entry| {
        match entry {
            Ok(entry) => listing.entries.push(entry),
            Err(error) => listing
                .coverage
                .skip(format!("{}: {error}", directory.display())),
        }
        Ok(())
    })
    .map_err(|error| format!("{}: {error}", directory.display()))?;
    Ok(match outcome {
        ScanOutcome::Complete => Some(listing),
        ScanOutcome::Cancelled => None,
    })
}

pub(crate) fn scan_with_reader(
    reader: &mut dyn DirectoryReader,
    directory: &Path,
    links: LinkPolicy,
    cancelled: &mut dyn FnMut() -> bool,
    emit: &mut dyn FnMut(Entry) -> std::io::Result<()>,
) -> std::io::Result<ScanOutcome> {
    listing_entry::scan_with_reader(reader, directory, links, cancelled, emit)
}

/// What a link points at, as one entry: a link with nothing at its end is a
/// known fact, not a failure.
pub fn follow(reader: &mut dyn DirectoryReader, path: PathBuf, name: String) -> Entry {
    match reader.stat(&path) {
        Ok(target) => measured(path, name, true, &target),
        Err(error)
            if error.kind() == std::io::ErrorKind::NotFound
                || rustix::io::Errno::from_io_error(&error) == Some(rustix::io::Errno::LOOP) =>
        {
            unread(path, name, true, Facts::Known)
        }
        Err(error) => unread(path, name, true, Facts::Unreadable(error.to_string())),
    }
}

fn measured(path: PathBuf, name: String, link: bool, observed: &Observed) -> Entry {
    Entry {
        path,
        name,
        kind: observed.kind,
        link,
        size: observed.size,
        total: None,
        modified: observed.modified,
        preview_revision: observed.revision,
        executable: observed.kind == Kind::File && runnable(observed.mode),
        facts: Facts::Known,
    }
}

/// An entry with nothing measured about it beyond its name. A link with
/// nothing at its end is one of these with [`Facts::Known`].
fn unread(path: PathBuf, name: String, link: bool, facts: Facts) -> Entry {
    Entry {
        path,
        name,
        kind: Kind::Other,
        link,
        size: 0,
        total: None,
        modified: None,
        preview_revision: None,
        executable: false,
        facts,
    }
}

/// Checks any execute bit (0o111) to classify whether a file is a program rather than predicting
/// launch permission, which is determined when actually executed.
const fn runnable(mode: u32) -> bool {
    mode & 0o111 != 0
}

/// Orders two entries for display with directories before files regardless of sort column or
/// direction, the way every list starts out.
pub fn compare(left: &Entry, right: &Entry, order: Sort) -> Ordering {
    compare_rooms(left, left.room(), right, right.room(), order, true)
}

/// [`compare`] with each entry's room already worked out, which is how a
/// listing orders directories by sizes measured after they were read. Unless
/// `directories_first`, directories stand among the files by the same order.
pub fn compare_rooms(
    left: &Entry,
    left_room: u64,
    right: &Entry,
    right_room: u64,
    order: Sort,
    directories_first: bool,
) -> Ordering {
    compare_by(left, right, order, directories_first, || {
        match order.column {
            // Only a Trash listing knows these, and hands over its own answer.
            Column::Name | Column::Original | Column::Deleted => Ordering::Equal,
            Column::Location => {
                let left_dir = left
                    .path
                    .parent()
                    .map(|p| p.to_string_lossy())
                    .unwrap_or_default();
                let right_dir = right
                    .path
                    .parent()
                    .map(|p| p.to_string_lossy())
                    .unwrap_or_default();
                natural_cmp(&left_dir, &right_dir)
            }
            // A directory is ordered by what has been added up inside it, so the
            // list settles into order as the measurements arrive rather than
            // filing every folder as nothing.
            Column::Size => left_room.cmp(&right_room),
            Column::Modified => left.modified.cmp(&right.modified),
        }
    })
}

/// [`compare_rooms`] where `compared` says how the two stand by the chosen
/// column, read forwards.
pub fn compare_by(
    left: &Entry,
    right: &Entry,
    order: Sort,
    directories_first: bool,
    compared: impl FnOnce() -> Ordering,
) -> Ordering {
    if directories_first {
        let folders = right.is_directory().cmp(&left.is_directory());
        if folders != Ordering::Equal {
            return folders;
        }
    }
    // Whatever the direction, a size nobody could read sorts after every
    // measured one rather than as nothing.
    if order.column == Column::Size && left.facts_known() != right.facts_known() {
        return right.facts_known().cmp(&left.facts_known());
    }
    let compared = compared();
    let compared = if compared == Ordering::Equal {
        natural_cmp(&left.name, &right.name)
    } else {
        order.order(compared)
    };
    // A tie broken by name always reads forwards, so reversing a size column
    // does not also scramble the names inside each size.
    if order.column == Column::Name {
        order.order(compared)
    } else {
        compared
    }
}

pub fn name_complaint(name: &str) -> Option<crate::regional::OwnedMessage> {
    seeddesk_app_services::files::invalid_name_reason(name).map(|key| ui::owned(key, &[]))
}
pub fn check_name(name: &str) -> Result<(), String> {
    name_complaint(name).map_or(Ok(()), |message| Err(ui::render(&message)))
}

pub fn parent(path: &Path) -> Option<PathBuf> {
    path.parent().map(Path::to_path_buf)
}

/// The folder holding `path` relative to `root`, or `"."` when `path` is a
/// direct child of `root`.
pub fn relative_location(path: &Path, root: &Path) -> String {
    let Some(parent) = path.parent() else {
        return ".".to_owned();
    };
    match parent.strip_prefix(root) {
        Ok(rel) if rel.as_os_str().is_empty() => ".".to_owned(),
        Ok(rel) => rel.to_string_lossy().into_owned(),
        Err(_) => parent.to_string_lossy().into_owned(),
    }
}

/// Every directory from the root down to `path`, with the name to draw for
/// each. The first is always the root itself.
pub fn breadcrumbs(path: &Path) -> Vec<(String, PathBuf)> {
    let mut trail = vec![("/".to_owned(), PathBuf::from("/"))];
    let mut walked = PathBuf::from("/");
    for component in path.components() {
        if let Component::Normal(name) = component {
            walked.push(name);
            trail.push((name.to_string_lossy().into_owned(), walked.clone()));
        }
    }
    trail
}

pub use seeddesk_app_services::files::{
    contains, display_name, format_binary_size, format_binary_size_fixed, format_count,
    format_percent, format_size, format_size_fixed, format_thousands, records_access_time, Filter,
    FilterEntry,
};
pub use seeddesk_app_ui::sort::natural_cmp;
impl FilterEntry for Entry {
    fn is_directory(&self) -> bool {
        self.kind == Kind::Directory
    }
    fn is_unresolved_link(&self) -> bool {
        self.link && self.facts == Facts::Pending
    }
    fn name(&self) -> &str {
        &self.name
    }
}

impl seeddesk_app_ui::file_exchange::FileEntry for Entry {
    fn path(&self) -> &Path {
        &self.path
    }
    fn into_path(self) -> PathBuf {
        self.path
    }
}

#[cfg(test)]
mod tests {

    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::{
        fs,
        path::{Path, PathBuf},
    };
    /// A directory of this test's own, under the build's own output directory
    /// so that it is cleaned with the build rather than left in the source
    /// tree or in a directory shared with the rest of the machine.
    struct Scratch {
        path: PathBuf,
    }

    impl Scratch {
        fn new(name: &str) -> Self {
            let path = crate::test_scratch_directory("files", name);
            Self { path }
        }

        fn file(&self, name: &str, contents: &str) -> PathBuf {
            let path = self.path.join(name);
            seeddesk_atomic_file::write(&path, contents).expect("a scratch file");
            path
        }

        fn directory(&self, name: &str) -> PathBuf {
            let path = self.path.join(name);
            fs::create_dir_all(&path).expect("a scratch directory");
            path
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            crate::remove_test_scratch(&self.path);
        }
    }

    #[derive(Default)]
    struct Scripted {
        names: Vec<Result<&'static str, std::io::ErrorKind>>,
        own: std::collections::HashMap<&'static str, Result<super::Observed, std::io::ErrorKind>>,
        targets:
            std::collections::HashMap<&'static str, Result<super::Observed, std::io::ErrorKind>>,
        followed: std::cell::Cell<usize>,
    }

    fn observed(kind: Kind, link: bool, size: u64) -> super::Observed {
        super::Observed {
            kind,
            link,
            size,
            modified: Some(7),
            revision: None,
            mode: 0o644,
        }
    }

    impl super::DirectoryReader for Scripted {
        fn names(
            &mut self,
            _: &Path,
        ) -> std::io::Result<Box<dyn Iterator<Item = std::io::Result<std::ffi::OsString>>>>
        {
            let names = self
                .names
                .iter()
                .map(|name| {
                    name.map(std::ffi::OsString::from)
                        .map_err(std::io::Error::from)
                })
                .collect::<Vec<_>>();
            Ok(Box::new(names.into_iter()))
        }
        fn lstat(&mut self, path: &Path) -> std::io::Result<super::Observed> {
            let name = path.file_name().unwrap().to_str().unwrap();
            self.own[name].clone().map_err(std::io::Error::from)
        }
        fn stat(&mut self, path: &Path) -> std::io::Result<super::Observed> {
            self.followed.set(self.followed.get() + 1);
            let name = path.file_name().unwrap().to_str().unwrap();
            self.targets[name].clone().map_err(std::io::Error::from)
        }
    }

    fn scripted() -> Scripted {
        use std::io::ErrorKind;
        let mut reader = Scripted {
            names: vec![
                Ok("readable.txt"),
                Err(ErrorKind::Other),
                Ok("empty.txt"),
                Ok("locked.txt"),
                Ok("vanished.txt"),
                Ok("folder-link"),
                Ok("dangling"),
                Ok("stalled-link"),
            ],
            ..Scripted::default()
        };
        reader
            .own
            .insert("readable.txt", Ok(observed(Kind::File, false, 12)));
        reader
            .own
            .insert("empty.txt", Ok(observed(Kind::File, false, 0)));
        reader
            .own
            .insert("locked.txt", Err(ErrorKind::PermissionDenied));
        reader.own.insert("vanished.txt", Err(ErrorKind::NotFound));
        for link in ["folder-link", "dangling", "stalled-link"] {
            reader.own.insert(link, Ok(observed(Kind::Other, true, 11)));
        }
        reader
            .targets
            .insert("folder-link", Ok(observed(Kind::Directory, false, 4096)));
        reader.targets.insert("dangling", Err(ErrorKind::NotFound));
        reader
            .targets
            .insert("stalled-link", Err(ErrorKind::TimedOut));
        reader
    }

    fn by_name<'a>(listing: &'a super::Listing, name: &str) -> &'a Entry {
        listing
            .entries
            .iter()
            .find(|entry| entry.name == name)
            .unwrap_or_else(|| panic!("{name} is listed"))
    }

    fn sort(entries: &mut [Entry], order: Sort) {
        entries.sort_by(|left, right| compare(left, right, order));
    }

    fn entry(name: &str, kind: Kind, size: u64, modified: i64) -> Entry {
        Entry {
            path: PathBuf::from("/tmp").join(name),
            name: name.to_owned(),
            kind,
            link: false,
            size,
            total: None,
            modified: Some(modified),
            preview_revision: None,
            executable: false,
            facts: crate::files::Facts::Known,
        }
    }

    fn names(entries: &[Entry]) -> Vec<&str> {
        entries.iter().map(|entry| entry.name.as_str()).collect()
    }

    #[test]
    fn cancelling_a_listing_drops_its_partial_entries_and_stops_between_metadata_reads() {
        let scratch = Scratch::new("cancel-listing");
        for index in 0..20 {
            seeddesk_atomic_file::write(scratch.path.join(format!("{index}.txt")), "fixture")
                .unwrap();
        }
        let mut checked = 0;
        assert_eq!(
            super::list_observed(
                &scratch.path,
                &mut || {
                    checked += 1;
                    checked >= 5
                },
                super::LinkPolicy::Follow,
            )
            .unwrap(),
            None
        );
        assert_eq!(checked, 5);
        assert_eq!(super::list(&scratch.path).unwrap().len(), 20);
    }
    #[test]
    fn the_worker_listing_keeps_local_and_unavailable_remote_links() {
        let scratch = Scratch::new("remote-link-listing");
        scratch.file("local", "kept");
        std::os::unix::fs::symlink("local", scratch.path.join("local-link")).unwrap();
        std::os::unix::fs::symlink(
            "/run/seeddesk-filesystems/fixture/not-mounted",
            scratch.path.join("remote-link"),
        )
        .unwrap();
        let entries = super::list(&scratch.path).unwrap();
        assert_eq!(entries.len(), 3);
        assert!(entries
            .iter()
            .any(|entry| entry.name == "remote-link" && entry.link));
    }
    #[test]
    fn a_partly_readable_directory_is_listed_as_partial_with_honest_rows() {
        let mut reader = scripted();
        let listing = super::list_detailed_with(
            &mut reader,
            Path::new("/scripted"),
            &mut || false,
            super::LinkPolicy::Follow,
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            listing.coverage.skipped, 1,
            "the unreadable name is counted"
        );
        assert!(!listing.complete());
        assert!(listing.problems().unwrap().contains("locked.txt"));
        assert!(
            listing
                .entries
                .iter()
                .all(|entry| entry.name != "vanished.txt"),
            "a name gone since it was listed is simply gone"
        );
        let readable = by_name(&listing, "readable.txt");
        assert_eq!((readable.facts.clone(), readable.size), (Facts::Known, 12));
        let empty = by_name(&listing, "empty.txt");
        assert_eq!(
            (empty.facts.clone(), empty.size),
            (Facts::Known, 0),
            "a real empty file"
        );
        let locked = by_name(&listing, "locked.txt");
        assert!(matches!(locked.facts, Facts::Unreadable(_)));
        assert!(!locked.facts_known());
        assert_eq!(locked.room(), 0, "unknown counts as nothing, not as a size");
        let folder = by_name(&listing, "folder-link");
        assert!(folder.link && folder.is_directory() && folder.facts_known());
        let dangling = by_name(&listing, "dangling");
        assert!(dangling.link && dangling.facts_known() && dangling.kind == Kind::Other);
        assert!(matches!(
            by_name(&listing, "stalled-link").facts,
            Facts::Unreadable(_)
        ));
    }
    #[test]
    fn deferred_and_own_link_policies_never_look_at_a_target() {
        for (policy, facts) in [
            (super::LinkPolicy::Defer, Facts::Pending),
            (super::LinkPolicy::Own, Facts::Known),
        ] {
            let mut reader = scripted();
            let listing = super::list_detailed_with(
                &mut reader,
                Path::new("/scripted"),
                &mut || false,
                policy,
            )
            .unwrap()
            .unwrap();
            assert_eq!(reader.followed.get(), 0, "{policy:?} follows nothing");
            for link in ["folder-link", "dangling", "stalled-link"] {
                let entry = by_name(&listing, link);
                assert!(entry.link);
                assert_eq!(entry.facts, facts, "{policy:?} {link}");
                assert_eq!(
                    entry.kind,
                    Kind::Other,
                    "a link is not taken for its target"
                );
            }
        }
    }
    #[test]
    fn sizes_nobody_could_read_sort_after_measured_ones_both_ways() {
        let mut unknown = entry("unknown", Kind::File, 0, 1);
        unknown.facts = Facts::Unreadable("denied".into());
        for ascending in [true, false] {
            let mut entries = vec![
                unknown.clone(),
                entry("big", Kind::File, 900, 1),
                entry("small", Kind::File, 1, 1),
            ];
            sort(&mut entries, Sort::new(Column::Size, ascending));
            assert_eq!(entries.last().unwrap().name, "unknown");
        }
    }
    #[test]
    fn the_plain_listing_refuses_a_directory_it_could_not_read_whole() {
        let scratch = Scratch::new("plain-listing-refuses-partial");
        scratch.file("ok.txt", "x");
        assert!(super::list(&scratch.path).is_ok());
        let mut reader = scripted();
        let listing = super::list_detailed_with(
            &mut reader,
            Path::new("/scripted"),
            &mut || false,
            super::LinkPolicy::Follow,
        )
        .unwrap()
        .unwrap();
        assert!(
            listing.problems().is_some(),
            "list() turns exactly this into an error"
        );
    }
    #[test]
    fn listing_a_directory_finds_what_is_in_it_and_what_each_thing_is() {
        let scratch = Scratch::new("listing");
        scratch.file("notes.txt", "hello");
        scratch.directory("pictures");
        scratch.file(".hidden", "");
        std::os::unix::fs::symlink("pictures", scratch.path.join("shortcut")).expect("a link");
        std::os::unix::fs::symlink("nowhere", scratch.path.join("broken")).expect("a link");

        let mut entries = list(&scratch.path).expect("the directory lists");
        entries.sort_by(|left, right| left.name.cmp(&right.name));
        let named = |name: &str| {
            entries
                .iter()
                .find(|entry| entry.name == name)
                .unwrap_or_else(|| panic!("{name} was listed"))
                .clone()
        };
        assert_eq!(entries.len(), 5);
        assert_eq!(named("notes.txt").kind, Kind::File);
        assert_eq!(named("notes.txt").size, 5);
        assert!(named("notes.txt").modified.is_some());
        assert_eq!(named("pictures").kind, Kind::Directory);
        assert!(named(".hidden").hidden());
        assert!(!named("notes.txt").hidden());

        let shortcut = named("shortcut");
        assert_eq!(
            shortcut.kind,
            Kind::Directory,
            "a link is what it points at"
        );
        assert!(shortcut.link, "and still says that it is a link");
        let broken = named("broken");
        assert_eq!(broken.kind, Kind::Other, "a link to nothing is not a file");
        assert!(broken.link);
        assert_eq!(named("notes.txt").path, scratch.path.join("notes.txt"));
    }
    #[test]
    fn a_listing_says_which_files_could_be_run() {
        let scratch = Scratch::new("runnable");
        scratch.file("notes.txt", "hello");
        let program = scratch.file("run-me", "#!/bin/sh\nexit 0\n");
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).expect("the mode");
        scratch.directory("pictures");
        std::os::unix::fs::symlink("run-me", scratch.path.join("shortcut")).expect("a link");

        let entries = list(&scratch.path).expect("the directory lists");
        let named = |name: &str| {
            entries
                .iter()
                .find(|entry| entry.name == name)
                .unwrap_or_else(|| panic!("{name} was listed"))
                .clone()
        };
        assert!(named("run-me").executable);
        assert!(!named("notes.txt").executable);
        assert!(
            !named("pictures").executable,
            "a directory is never something to run, whatever its bits say"
        );
        assert!(
            named("shortcut").executable,
            "a link is what it points at here too"
        );
    }
    #[test]
    fn a_directory_that_cannot_be_read_says_so() {
        let scratch = Scratch::new("missing-directory");
        let missing = scratch.path.join("not-created");
        let error = list(&missing).expect_err("no such directory");
        assert!(
            error.contains(missing.to_str().expect("a fixture path")),
            "{error}"
        );
    }
    #[test]
    fn directories_come_first_however_the_list_is_ordered() {
        let mut entries = vec![
            entry("zebra.txt", Kind::File, 10, 100),
            entry("alpha", Kind::Directory, 4096, 50),
            entry("beta.txt", Kind::File, 900, 10),
            entry("omega", Kind::Directory, 4096, 900),
        ];
        for column in [Column::Name, Column::Size, Column::Modified] {
            for ascending in [true, false] {
                sort(&mut entries, Sort { column, ascending });
                assert!(
                    entries[0].is_directory() && entries[1].is_directory(),
                    "{column:?} ascending={ascending} put a file above a directory"
                );
            }
        }
    }
    #[test]
    fn directories_stand_among_the_files_when_they_are_not_put_first() {
        let mut entries = [
            entry("zebra.txt", Kind::File, 10, 100),
            entry("omega", Kind::Directory, 4096, 900),
            entry("alpha", Kind::Directory, 4096, 50),
            entry("beta.txt", Kind::File, 900, 10),
        ];
        let mut names = |directories_first| {
            entries.sort_by(|left, right| {
                super::compare_rooms(left, 0, right, 0, Sort::default(), directories_first)
            });
            entries.each_ref().map(|entry| entry.name.clone())
        };
        assert_eq!(names(false), ["alpha", "beta.txt", "omega", "zebra.txt"]);
        assert_eq!(names(true), ["alpha", "omega", "beta.txt", "zebra.txt"]);
    }
    #[test]
    fn each_column_orders_by_what_it_shows() {
        let mut entries = vec![
            entry("b.txt", Kind::File, 300, 20),
            entry("a.txt", Kind::File, 900, 10),
            entry("c.txt", Kind::File, 100, 30),
        ];
        sort(
            &mut entries,
            Sort {
                column: Column::Name,
                ascending: true,
            },
        );
        assert_eq!(names(&entries), ["a.txt", "b.txt", "c.txt"]);
        sort(
            &mut entries,
            Sort {
                column: Column::Name,
                ascending: false,
            },
        );
        assert_eq!(names(&entries), ["c.txt", "b.txt", "a.txt"]);
        sort(
            &mut entries,
            Sort {
                column: Column::Size,
                ascending: true,
            },
        );
        assert_eq!(names(&entries), ["c.txt", "b.txt", "a.txt"]);
        sort(
            &mut entries,
            Sort {
                column: Column::Modified,
                ascending: false,
            },
        );
        assert_eq!(names(&entries), ["c.txt", "b.txt", "a.txt"]);
    }
    #[test]
    fn a_folder_is_ordered_by_what_was_measured_inside_it() {
        let mut small = entry("small", Kind::Directory, 4096, 5);
        let mut large = entry("large", Kind::Directory, 4096, 5);
        assert_eq!(
            small.room(),
            0,
            "the room a folder's own list of names takes is not its size"
        );
        small.total = Some(1_000);
        large.total = Some(9_000_000);
        let mut entries = vec![
            small.clone(),
            large.clone(),
            entry("file.bin", Kind::File, 2_000, 5),
        ];
        sort(
            &mut entries,
            Sort {
                column: Column::Size,
                ascending: false,
            },
        );
        assert_eq!(
            names(&entries),
            ["large", "small", "file.bin"],
            "folders still come first, and the fuller one leads them"
        );

        // A folder nobody has added up yet is filed as nothing rather than as
        // whatever the system says a directory itself weighs.
        large.total = None;
        entries = vec![small, large];
        sort(
            &mut entries,
            Sort {
                column: Column::Size,
                ascending: false,
            },
        );
        assert_eq!(names(&entries), ["small", "large"]);
    }
    #[test]
    fn things_that_tie_are_ordered_by_name_forwards() {
        let mut entries = vec![
            entry("second.bin", Kind::File, 100, 5),
            entry("first.bin", Kind::File, 100, 5),
        ];
        sort(
            &mut entries,
            Sort {
                column: Column::Size,
                ascending: false,
            },
        );
        assert_eq!(
            names(&entries),
            ["first.bin", "second.bin"],
            "reversing sizes must not scramble the names inside one size"
        );
    }
    #[test]
    fn a_name_a_file_cannot_have_is_refused_before_anything_is_tried() {
        assert!(check_name("report.txt").is_ok());
        assert!(check_name("Ordner mit Leerzeichen").is_ok());
        assert!(check_name("").is_err());
        assert!(check_name(".").is_err());
        assert!(check_name("..").is_err());
        assert!(check_name("a/b").is_err());
        assert!(check_name(&"x".repeat(300)).is_err());
    }
    #[test]
    fn the_trail_to_a_directory_starts_at_the_root() {
        let trail = breadcrumbs(Path::new("/home/seeddesk/Bilder"));
        assert_eq!(
            trail
                .iter()
                .map(|(name, _)| name.as_str())
                .collect::<Vec<_>>(),
            ["/", "home", "seeddesk", "Bilder"]
        );
        assert_eq!(trail[2].1, PathBuf::from("/home/seeddesk"));
        assert_eq!(breadcrumbs(Path::new("/")).len(), 1);
    }
}
