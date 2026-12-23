//! File mutations; observations and chooser contracts are shared with listing.
use crate::conflict::{Operation, Resolver};
use crate::explorer_locale as ui;
use crate::recovery::{History, Journal};
use crate::transfer::{Report, Step};
pub use seeddesk_app_file_listing::files::*;
pub use seeddesk_app_services::files::{
    free_destination, free_name_candidates, move_entry, move_entry_presented, numbered_destination,
    unique_destination, unique_raw_destination, write_new, write_new_private,
};
use std::os::{
    fd::AsRawFd,
    unix::{ffi::OsStringExt, fs::MetadataExt},
};
use std::{
    fs,
    path::{Component, Path, PathBuf},
    rc::Rc,
};
pub fn create_directory(parent: &Path, name: &str) -> Result<PathBuf, String> {
    create_directory_presented(parent, name).map_err(|error| error.text)
}
pub fn create_directory_presented(parent: &Path, name: &str) -> Result<PathBuf, ui::Presented> {
    if let Some(message) = name_complaint(name) {
        return Err(message.into());
    }
    let path = parent.join(name);
    fs::create_dir(&path).map_err(|error| {
        ui::format_presented(
            "Could not create {name}: {error}",
            &[("name", name), ("error", &(error).to_string())],
            "File operation failed",
            format!("{}\n{}", name, error),
        )
    })?;
    Ok(path)
}

/// Make an empty file opened new-or-nothing so it never truncates an existing entry.
pub fn create_file(parent: &Path, name: &str) -> Result<PathBuf, String> {
    create_file_presented(parent, name).map_err(|error| error.text)
}
pub fn create_file_presented(parent: &Path, name: &str) -> Result<PathBuf, ui::Presented> {
    if let Some(message) = name_complaint(name) {
        return Err(message.into());
    }
    let path = parent.join(name);
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .map_err(|error| {
            ui::format_presented(
                "Could not create {name}: {error}",
                &[("name", name), ("error", &(error).to_string())],
                "File operation failed",
                format!("{}\n{}", name, error),
            )
        })?;
    Ok(path)
}

pub fn rename(path: &Path, name: &str) -> Result<PathBuf, String> {
    rename_presented(path, name).map_err(|error| error.text)
}
pub fn rename_presented(path: &Path, name: &str) -> Result<PathBuf, ui::Presented> {
    rename_looked_up(path, name, &Filesystem)
}
fn rename_looked_up(
    path: &Path,
    name: &str,
    names: &dyn NameLookup,
) -> Result<PathBuf, ui::Presented> {
    if let Some(message) = name_complaint(name) {
        return Err(message.into());
    }
    let Some(directory) = path.parent() else {
        return Err(ui::Presented::from(ui::owned(
            "The root directory cannot be renamed.",
            &[],
        )));
    };
    let destination = directory.join(name);
    if path
        .file_name()
        .is_some_and(|raw| raw.to_str().is_none() && raw.to_string_lossy() == name)
    {
        return Ok(path.to_owned());
    }
    if destination == path {
        return Ok(destination);
    }
    match occupant(path, &destination, names) {
        Occupant::Free => {
            crate::recovery::relocate(path, &destination).map_err(ui::Presented::from)?
        }
        Occupant::Itself => respell(path, &destination)?,
        Occupant::Other => {
            return Err(ui::format_presented(
                "Something here is already called {name}.",
                &[("name", name)],
                "File operation failed",
                name.to_string(),
            ))
        }
    }
    Ok(destination)
}

/// Whether renaming `path` to `name` would meet something else already
/// called that. Another spelling of the entry's own name is not something
/// else: a FAT or exFAT drive finds `foto.jpg` when asked for `Foto.jpg`.
pub fn rename_target_taken(path: &Path, name: &str) -> bool {
    target_taken(path, name, &Filesystem)
}
fn target_taken(path: &Path, name: &str, names: &dyn NameLookup) -> bool {
    path.parent()
        .map(|directory| directory.join(name))
        .is_some_and(|destination| {
            destination != path && matches!(occupant(path, &destination, names), Occupant::Other)
        })
}

/// What a rename asks the filesystem about names. Tests stand in for a
/// drive that finds names whatever their case, which no test scratch is.
trait NameLookup {
    /// The object `path` names, without following a link.
    fn object(&self, path: &Path) -> Option<(u64, u64)>;
    /// Whether `directory` lists an entry spelled exactly `name`.
    fn listed(&self, directory: &Path, name: &std::ffi::OsStr) -> bool;
}
struct Filesystem;
impl NameLookup for Filesystem {
    fn object(&self, path: &Path) -> Option<(u64, u64)> {
        path.symlink_metadata()
            .ok()
            .map(|metadata| (metadata.dev(), metadata.ino()))
    }
    fn listed(&self, directory: &Path, name: &std::ffi::OsStr) -> bool {
        // A folder that cannot be read in full cannot show that the name is
        // only another spelling, so it counts as taken.
        fs::read_dir(directory).map_or(true, |entries| {
            entries
                .into_iter()
                .any(|entry| entry.map_or(true, |entry| entry.file_name() == name))
        })
    }
}

enum Occupant {
    Free,
    /// The entry itself, found under another spelling of its name.
    Itself,
    Other,
}
fn occupant(path: &Path, destination: &Path, names: &dyn NameLookup) -> Occupant {
    let Some(found) = names.object(destination) else {
        return Occupant::Free;
    };
    // A second hard link is the same object too, but it is listed under
    // the new name: renaming onto it would remove a name.
    let itself = names.object(path) == Some(found)
        && destination
            .parent()
            .zip(destination.file_name())
            .is_some_and(|(directory, name)| !names.listed(directory, name));
    if itself {
        Occupant::Itself
    } else {
        Occupant::Other
    }
}

/// Kernel treats renaming an object onto an alias of itself as a no-op, so route through a temp
/// name.
fn respell(path: &Path, destination: &Path) -> Result<(), ui::Presented> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let directory = path.parent().unwrap_or_else(|| Path::new("/"));
    let temporary = (0..64)
        .map(|_| {
            directory.join(format!(
                ".seeddesk-rename-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ))
        })
        .find(|candidate| candidate.symlink_metadata().is_err())
        .ok_or_else(too_many_copies)?;
    crate::recovery::relocate(path, &temporary).map_err(ui::Presented::from)?;
    let Err(error) = crate::recovery::relocate(&temporary, destination) else {
        return Ok(());
    };
    if crate::recovery::relocate(&temporary, path).is_err() {
        return Err(ui::format_presented(
            "The rename stopped halfway: {name} is now called {temporary}.",
            &[
                ("name", &display_name(path)),
                ("temporary", &display_name(&temporary)),
            ],
            "File operation failed",
            format!("{}\n{}\n{}", path.display(), temporary.display(), error),
        ));
    }
    Err(error.into())
}

/// Permanently remove an entry (bypassing Trash): deletes directories recursively and symlinks as
/// links.
/// Stops before entering mounted folders.
pub fn delete_permanently(path: &Path) -> Result<(), String> {
    delete_permanently_presented(path).map_err(|error| error.text)
}
pub(crate) fn delete_permanently_presented(path: &Path) -> Result<(), ui::Presented> {
    crate::deletion::Watch::none(|watch| delete_watched(path, watch))
}
pub(crate) fn delete_watched(
    path: &Path,
    watch: &mut crate::deletion::Watch<'_>,
) -> Result<(), ui::Presented> {
    if path.parent().is_none() {
        return Err(ui::Presented::from(ui::owned(
            "The root directory cannot be deleted.",
            &[],
        )));
    }
    seeddesk_filesystem::remove::remove_watched(path, watch)
        .map_err(|error| deletion_error(path, error))
}

pub(crate) fn deletion_error(
    path: &Path,
    error: seeddesk_filesystem::remove::Error,
) -> ui::Presented {
    match error {
        seeddesk_filesystem::remove::Error::MountBoundary(boundary) => ui::Presented::with_detail(
            ui::owned("delete.mount_boundary", &[]),
            boundary.display().to_string(),
        ),
        // The heading of the whole operation already says what went and what stayed.
        seeddesk_filesystem::remove::Error::Cancelled(_) => ui::owned("delete.stopped", &[]).into(),
        error => ui::format_presented(
            "Could not delete {name}: {error}",
            &[
                ("name", &(display_name(path)).to_string()),
                ("error", &(error).to_string()),
            ],
            "File operation failed",
            format!("{}\n{}", display_name(path), error),
        ),
    }
}

#[path = "copy_stage.rs"]
mod copy_stage;
pub use copy_stage::{CopyPlans, Finished};

/// Copy into a directory keeping mode bits (regular files strip setuid/setgid) and mtime, without
/// copying ownership, ACLs, or xattrs; files stage under a hidden name and publish via
/// non-replacing rename.
/// Refuses self-nested directories or insufficient free space; FAT, exFAT, or NTFS destinations
/// that refuse mtime still receive the complete copy with Finished::metadata_kept false.
pub fn copy(source: &Path, into: &Path) -> Result<PathBuf, String> {
    copy_presented(source, into).map_err(|error| error.text)
}
pub(crate) fn copy_presented(source: &Path, into: &Path) -> Result<PathBuf, ui::Presented> {
    copy_observed_presented(source, into, &mut |_| true)
}

/// Report bytes accepted by write calls, before each file's flush. A false
/// callback stops at the next chunk, keeps the source and removes the file
/// being written.
pub fn copy_observed(
    source: &Path,
    into: &Path,
    progress: &mut dyn FnMut(u64) -> bool,
) -> Result<PathBuf, String> {
    copy_observed_presented(source, into, progress).map_err(|error| error.text)
}
pub(crate) fn copy_observed_presented(
    source: &Path,
    into: &Path,
    progress: &mut dyn FnMut(u64) -> bool,
) -> Result<PathBuf, ui::Presented> {
    copy_detailed(
        source,
        into,
        &mut |step| progress(step.written()),
        &mut CopyPlans::default(),
    )
    .map(|finished| finished.destination)
}

/// Copy one entry returning destination and metadata status; plans caches per-filesystem publish
/// behavior for the operation.
/// Free space is checked once before anything is written.
pub fn copy_detailed(
    source: &Path,
    into: &Path,
    progress: &mut Report<'_>,
    plans: &mut CopyPlans,
) -> Result<Finished, ui::Presented> {
    copy_resolved(
        source,
        into,
        progress,
        plans,
        &mut Resolver::unasked(Operation::Copy),
        &mut Journal::new(&mut History::default()),
    )
    .map(|finished| finished.expect("an unasked copy leaves nothing out"))
}

/// [`copy_detailed`], asking `resolver` wherever something already has the name a copied item
/// needs. `None` when the person left the item out. What was put aside for it, and then every
/// item of the copy, is recorded in `journal`.
pub fn copy_resolved(
    source: &Path,
    into: &Path,
    progress: &mut Report<'_>,
    plans: &mut CopyPlans,
    resolver: &mut Resolver<'_>,
    journal: &mut Journal<'_>,
) -> Result<Option<Finished>, ui::Presented> {
    copy_stage::copy(
        source,
        into,
        progress,
        plans,
        &mut |_, metadata| (metadata.dev(), metadata.ino()),
        resolver,
        journal,
    )
}

fn stop_when_asked(progress: &mut Report<'_>, step: Step<'_>) -> Result<(), ui::Presented> {
    if progress(step) {
        Ok(())
    } else {
        Err(ui::owned("Copy cancelled.", &[]).into())
    }
}

fn copy_source_error(path: &Path, error: impl std::fmt::Display) -> ui::Presented {
    ui::format_presented(
        "Could not read {name}: {error}",
        &[("name", &display_name(path)), ("error", &error.to_string())],
        "File operation failed",
        format!("{}\n{}", display_name(path), error),
    )
}

fn copy_descriptor_path(file: &fs::File) -> PathBuf {
    // descriptor-path: in-process copy operations address only their own retained inode.
    PathBuf::from(format!("/proc/self/fd/{}", file.as_raw_fd()))
}

/// O_PATH pins any selected entry without opening devices or waiting on FIFOs.
/// A directory's children are single raw names relative to this retained inode;
/// no subsequent source lookup can follow a replaced ancestor.
#[derive(Clone)]
struct CopySource {
    path: PathBuf,
    file: Rc<fs::File>,
}

impl CopySource {
    fn open(path: &Path) -> Result<Self, ui::Presented> {
        Self::from_opened(
            path.to_owned(),
            rustix::fs::open(
                path,
                rustix::fs::OFlags::PATH
                    | rustix::fs::OFlags::NOFOLLOW
                    | rustix::fs::OFlags::CLOEXEC,
                rustix::fs::Mode::empty(),
            ),
        )
    }

    fn from_opened(
        path: PathBuf,
        opened: Result<std::os::fd::OwnedFd, rustix::io::Errno>,
    ) -> Result<Self, ui::Presented> {
        let file = opened.map_err(|error| copy_source_error(&path, error))?;
        Ok(Self {
            path,
            file: Rc::new(file.into()),
        })
    }

    fn child(&self, name: &std::ffi::OsStr) -> Result<Self, ui::Presented> {
        // Only a basename may accompany a parent capability. Keep this explicit
        // even for a filesystem returning a malformed directory entry.
        if !matches!(Path::new(name).components().next(), Some(Component::Normal(raw)) if raw == name)
        {
            return Err(copy_source_error(
                &self.path,
                std::io::Error::from(std::io::ErrorKind::InvalidData),
            ));
        }
        Self::from_opened(
            self.path.join(name),
            rustix::fs::openat(
                self.file.as_ref(),
                name,
                rustix::fs::OFlags::PATH
                    | rustix::fs::OFlags::NOFOLLOW
                    | rustix::fs::OFlags::CLOEXEC,
                rustix::fs::Mode::empty(),
            ),
        )
    }

    fn metadata(&self) -> Result<fs::Metadata, ui::Presented> {
        self.file
            .metadata()
            .map_err(|error| copy_source_error(&self.path, error))
    }

    fn link_target(&self) -> Result<PathBuf, ui::Presented> {
        rustix::fs::readlinkat(self.file.as_ref(), "", Vec::new())
            .map(|target| PathBuf::from(std::ffi::OsString::from_vec(target.into_bytes())))
            .map_err(|error| copy_source_error(&self.path, error))
    }

    /// Called only after the pinned inode was identified as a regular file.
    fn reader(&self) -> Result<fs::File, ui::Presented> {
        rustix::fs::open(
            copy_descriptor_path(&self.file),
            rustix::fs::OFlags::RDONLY | rustix::fs::OFlags::NONBLOCK | rustix::fs::OFlags::CLOEXEC,
            rustix::fs::Mode::empty(),
        )
        .map(fs::File::from)
        .map_err(|error| copy_source_error(&self.path, error))
    }
}

#[derive(Clone)]
struct CopyDirectory {
    path: PathBuf,
    file: Rc<fs::File>,
}

impl CopyDirectory {
    fn open(path: &Path) -> Result<Self, ui::Presented> {
        // Initial selection may deliberately use directory aliases. Internal
        // operations below use only raw child names on this held directory.
        let file = rustix::fs::open(
            path,
            rustix::fs::OFlags::PATH | rustix::fs::OFlags::DIRECTORY | rustix::fs::OFlags::CLOEXEC,
            rustix::fs::Mode::empty(),
        )
        .map_err(|error| copy_source_error(path, error))?;
        Ok(Self {
            path: path.to_owned(),
            file: Rc::new(file.into()),
        })
    }

    /// The first free name for a copy called `name`, or `None` when all are
    /// taken. A folder whose names cannot be looked up says why.
    fn unique_target(&self, name: &std::ffi::OsStr) -> Result<Option<CopyTarget>, ui::Presented> {
        let candidate =
            free_destination(&copy_descriptor_path(&self.file), name).map_err(copy_io_error)?;
        Ok(candidate.and_then(|path| Some(self.target(path.file_name()?))))
    }

    fn target(&self, name: &std::ffi::OsStr) -> CopyTarget {
        CopyTarget {
            path: self.path.join(name),
            parent: Rc::clone(&self.file),
        }
    }
}

struct CopyTarget {
    path: PathBuf,
    parent: Rc<fs::File>,
}

impl CopyTarget {
    fn name(&self) -> &std::ffi::OsStr {
        self.path
            .file_name()
            .expect("copy target has a raw leaf name")
    }

    fn open_directory(&self) -> Result<CopyDirectory, ui::Presented> {
        // A replacement link between mkdir and open is refused, never followed.
        // Every later create and chmod retains this directory object.
        let file = rustix::fs::openat(
            self.parent.as_ref(),
            self.name(),
            rustix::fs::OFlags::PATH
                | rustix::fs::OFlags::DIRECTORY
                | rustix::fs::OFlags::NOFOLLOW
                | rustix::fs::OFlags::CLOEXEC,
            rustix::fs::Mode::empty(),
        )
        .map_err(|error| copy_io_error(error.into()))?;
        Ok(CopyDirectory {
            path: self.path.clone(),
            file: Rc::new(file.into()),
        })
    }
}

/// Check one entry before anything is written for it: it has a name, it is a
/// kind of thing Copy makes, and a directory is not being copied into itself.
/// Answers its raw name and its own metadata.
fn copy_admission(
    source: &CopySource,
    into: &CopyDirectory,
) -> Result<(std::ffi::OsString, fs::Metadata), ui::Presented> {
    let name = source
        .path
        .file_name()
        .ok_or_else(|| ui::Presented::from(ui::owned("That cannot be copied.", &[])))?
        .to_owned();
    let metadata = source.metadata()?;
    // Links are copied as links. Resolve only a real directory, before
    // creating output that its own directory walk could then discover.
    if metadata.is_dir() {
        let resolved_source =
            fs::canonicalize(copy_descriptor_path(&source.file)).map_err(|error| {
                ui::format_presented(
                    "Could not read {name}: {error}",
                    &[
                        ("name", &(display_name(&source.path)).to_string()),
                        ("error", &(error).to_string()),
                    ],
                    "File operation failed",
                    format!("{}\n{}", display_name(&source.path), error),
                )
            })?;
        let resolved_into =
            fs::canonicalize(copy_descriptor_path(&into.file)).map_err(|error| {
                ui::format_presented(
                    "Could not read {name}: {error}",
                    &[
                        ("name", &(display_name(&into.path)).to_string()),
                        ("error", &(error).to_string()),
                    ],
                    "File operation failed",
                    format!("{}\n{}", display_name(&into.path), error),
                )
            })?;
        if contains(&resolved_source, &resolved_into) {
            return Err(ui::Presented::from(ui::owned(
                "A directory cannot be copied into itself.",
                &[],
            )));
        }
    }
    if !(metadata.is_dir() || metadata.is_file() || metadata.is_symlink()) {
        return Err(ui::owned(
            "Only regular files, directories, and symbolic links can be copied.",
            &[],
        )
        .into());
    }
    Ok((name, metadata))
}

fn too_many_copies() -> ui::Presented {
    ui::owned("There are already too many copies of that name here.", &[]).into()
}

/// The identity seam tests mount alias handling without a privileged mount.
#[cfg(test)]
fn copy_tree_with_identity(
    source: &Path,
    into: &Path,
    identity_of: &mut dyn FnMut(&Path, &fs::Metadata) -> (u64, u64),
) -> Result<PathBuf, ui::Presented> {
    copy_stage::copy(
        source,
        into,
        &mut |_| true,
        &mut CopyPlans::default(),
        identity_of,
        &mut Resolver::unasked(Operation::Copy),
        &mut Journal::new(&mut History::default()),
    )
    .map(|finished| finished.unwrap().destination)
}

fn copy_memory_error(source: &Path) -> ui::Presented {
    ui::format_presented(
        "Could not read {name}: {error}",
        &[
            ("name", &(display_name(source)).to_string()),
            (
                "error",
                &(std::io::Error::from(std::io::ErrorKind::OutOfMemory)).to_string(),
            ),
        ],
        "File operation failed",
        format!(
            "{}\n{}",
            display_name(source),
            std::io::Error::from(std::io::ErrorKind::OutOfMemory)
        ),
    )
}

/// A source's modification time for its copy, leaving the copy's access time
/// as it is.
const fn only_modified(modified: (i64, i64)) -> rustix::fs::Timestamps {
    rustix::fs::Timestamps {
        last_access: rustix::fs::Timespec {
            tv_sec: 0,
            tv_nsec: rustix::fs::UTIME_OMIT,
        },
        last_modification: rustix::fs::Timespec {
            tv_sec: modified.0,
            tv_nsec: modified.1,
        },
    }
}

/// Give a copied folder its source's modification time, and answer whether
/// the filesystem kept that time.
fn carry_modified(place: &Path, modified: (i64, i64)) -> bool {
    let times = only_modified(modified);
    rustix::fs::utimensat(rustix::fs::CWD, place, &times, rustix::fs::AtFlags::empty()).is_ok()
        && fs::metadata(place)
            .is_ok_and(|metadata| (metadata.mtime(), metadata.mtime_nsec()) == modified)
}

/// [`carry_modified`] for a copied file, through the descriptor it was
/// written with.
fn carry_file_modified(file: &fs::File, modified: (i64, i64)) -> bool {
    rustix::fs::futimens(file, &only_modified(modified)).is_ok()
        && file
            .metadata()
            .is_ok_and(|metadata| (metadata.mtime(), metadata.mtime_nsec()) == modified)
}

fn mode_of(place: &Path) -> Option<u32> {
    fs::metadata(place)
        .ok()
        .map(|metadata| metadata.mode() & 0o7777)
}

fn copy_io_error(error: std::io::Error) -> ui::Presented {
    let raw = error.raw_os_error();
    if raw == Some(rustix::io::Errno::NOSPC.raw_os_error())
        || raw == Some(rustix::io::Errno::DQUOT.raw_os_error())
    {
        crate::space_reserve::not_enough_space()
    } else if error.raw_os_error() == Some(rustix::io::Errno::IO.raw_os_error()) {
        // OpenSSH's SFTP status can collapse disk exhaustion and other server
        // errors into one failure. Give recovery guidance without inventing a
        // cause, performing more remote I/O, or retrying the uncertain write.
        ui::owned("The filesystem returned an I/O error. Check free space, permissions and the connection.", &[]).into()
    } else {
        error.to_string().into()
    }
}

#[cfg(test)]
mod tests {
    use super::delete_permanently as delete;
    use super::*;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    struct Scratch {
        path: PathBuf,
    }

    impl Scratch {
        fn new(name: &str) -> Self {
            Self {
                path: crate::test_scratch_directory("files", name),
            }
        }
        fn file(&self, name: &str, contents: &str) -> PathBuf {
            let path = self.path.join(name);
            seeddesk_atomic_file::write(&path, contents).unwrap();
            path
        }
        fn directory(&self, name: &str) -> PathBuf {
            let path = self.path.join(name);
            fs::create_dir_all(&path).unwrap();
            path
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            crate::remove_test_scratch(&self.path);
        }
    }

    struct CaseBlind;
    impl NameLookup for CaseBlind {
        fn object(&self, path: &Path) -> Option<(u64, u64)> {
            let wanted = path.file_name()?.to_str()?.to_lowercase();
            fs::read_dir(path.parent()?)
                .ok()?
                .map(Result::unwrap)
                .find(|e| e.file_name().to_str().map(str::to_lowercase) == Some(wanted.clone()))
                .and_then(|e| Filesystem.object(&e.path()))
        }
        fn listed(&self, directory: &Path, name: &std::ffi::OsStr) -> bool {
            Filesystem.listed(directory, name)
        }
    }

    fn names_in(directory: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(directory)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    fn error_free_leftovers(folder: &Path) -> bool {
        fs::read_dir(folder).unwrap().all(|entry| {
            let entry = entry.unwrap();
            !entry
                .file_name()
                .to_string_lossy()
                .ends_with(".seeddesk-partial")
                && (!entry.file_type().unwrap().is_dir() || error_free_leftovers(&entry.path()))
        })
    }

    #[test]
    fn renames_handle_case_blind_overtaken_hard_links_and_collisions() {
        let s = Scratch::new("renames");
        let stick = s.directory("stick");
        let photo = s.file("stick/foto.jpg", "picture");
        let before = fs::metadata(&photo).unwrap().ino();
        assert!(!target_taken(&photo, "Foto.jpg", &CaseBlind));
        let renamed = rename_looked_up(&photo, "Foto.jpg", &CaseBlind).unwrap();
        assert_eq!(
            (&renamed, names_in(&stick)),
            (&stick.join("Foto.jpg"), vec!["Foto.jpg".into()])
        );
        assert_eq!(
            (
                fs::read_to_string(&renamed).unwrap(),
                fs::metadata(&renamed).unwrap().ino()
            ),
            ("picture".into(), before)
        );

        s.file("stick/Bild.jpg", "another picture");
        assert!(target_taken(&renamed, "bild.jpg", &CaseBlind));
        assert!(rename_looked_up(&renamed, "bild.jpg", &CaseBlind)
            .unwrap_err()
            .text
            .contains("already called bild.jpg"));
        assert_eq!(names_in(&stick), ["Bild.jpg", "Foto.jpg"]);

        struct Overtaken;
        impl NameLookup for Overtaken {
            fn object(&self, path: &Path) -> Option<(u64, u64)> {
                Filesystem.object(&path.with_file_name("foto.jpg"))
            }
            fn listed(&self, _: &Path, _: &std::ffi::OsStr) -> bool {
                false
            }
        }
        let raced = s.directory("raced");
        let p = s.file("raced/foto.jpg", "picture");
        s.file("raced/Foto.jpg", "arrived meanwhile");
        assert!(
            rename_looked_up(&p, "Foto.jpg", &Overtaken).is_err()
                && names_in(&raced) == ["Foto.jpg", "foto.jpg"]
        );
        assert_eq!(
            (
                fs::read_to_string(&p).unwrap(),
                fs::read_to_string(raced.join("Foto.jpg")).unwrap()
            ),
            ("picture".into(), "arrived meanwhile".into())
        );

        let hl = s.directory("hardlink");
        let p = s.file("hardlink/foto.jpg", "picture");
        fs::hard_link(&p, hl.join("Foto.jpg")).unwrap();
        assert!(rename_target_taken(&p, "Foto.jpg"));
        assert!(rename_presented(&p, "Foto.jpg")
            .unwrap_err()
            .text
            .contains("already called Foto.jpg"));
        assert_eq!(names_in(&hl), ["Foto.jpg", "foto.jpg"]);

        let basic = s.directory("basic");
        let file = s.file("basic/old.txt", "contents");
        s.file("basic/taken.txt", "");
        let renamed = rename(&file, "new.txt").unwrap();
        assert!(
            !file.exists()
                && renamed.exists()
                && fs::read_to_string(&renamed).unwrap() == "contents"
        );
        assert_eq!(rename(&renamed, "new.txt").unwrap(), renamed);
        assert!(rename(&renamed, "taken.txt")
            .unwrap_err()
            .contains("taken.txt"));
        assert_eq!(names_in(&basic), ["new.txt", "taken.txt"]);
    }

    #[test]
    fn create_and_delete_entries_without_overwriting_or_following_links() {
        let s = Scratch::new("create-delete");
        assert!(create_directory(&s.path, "Neuer Ordner").unwrap().is_dir());
        assert!(
            create_directory(&s.path, "Neuer Ordner").is_err()
                && create_directory(&s.path, "a/b").is_err()
        );

        let made = create_file(&s.path, "Notizen.txt").unwrap();
        assert!(made.is_file() && fs::read_to_string(&made).unwrap().is_empty());
        seeddesk_atomic_file::write(&made, "something worth keeping").unwrap();
        assert!(
            create_file(&s.path, "Notizen.txt").is_err() && create_file(&s.path, "a/b").is_err()
        );
        assert_eq!(
            fs::read_to_string(&made).unwrap(),
            "something worth keeping"
        );

        let keep = s.directory("keep");
        s.file("keep/treasure.txt", "important");
        let tree = s.directory("tree");
        s.directory("tree/inner");
        s.file("tree/inner/file.txt", "x");
        std::os::unix::fs::symlink(&keep, tree.join("link-to-keep")).unwrap();
        delete(&tree).unwrap();
        assert!(!tree.exists() && keep.join("treasure.txt").exists());
        assert!(delete(Path::new("/")).is_err() && delete(&s.path.join("never-existed")).is_err());
    }

    #[test]
    fn copy_trees_deep_cancellation_identity_aliases_and_self_copy_refusals() {
        let s = Scratch::new("copy");
        let source = s.directory("source");
        s.file("source/a.txt", "one");
        s.directory("source/inner");
        s.file("source/inner/b.txt", "two");
        std::os::unix::fs::symlink("a.txt", source.join("link")).unwrap();
        let into = s.directory("into");
        let landed = copy(&source, &into).unwrap();
        assert_eq!(landed, into.join("source"));
        assert_eq!(
            (
                fs::read_to_string(landed.join("a.txt")).unwrap(),
                fs::read_to_string(landed.join("inner/b.txt")).unwrap()
            ),
            ("one".into(), "two".into())
        );
        assert!(
            fs::read_link(landed.join("link")).unwrap() == Path::new("a.txt")
                && source.join("a.txt").exists()
        );

        let file = s.file("report.tar.gz", "data");
        let (first, second) = (copy(&file, &s.path).unwrap(), copy(&file, &s.path).unwrap());
        assert_eq!(
            (first.file_name().unwrap(), second.file_name().unwrap()),
            (
                std::ffi::OsStr::new("report (copy).tar.gz"),
                std::ffi::OsStr::new("report (copy 2).tar.gz")
            )
        );
        assert_eq!(fs::read_to_string(&first).unwrap(), "data");

        let (src, child) = (s.directory("self-src"), s.directory("self-src/child"));
        s.file("self-src/kept.txt", "kept");
        for (name, target) in [("same", &src), ("below", &child)] {
            let link = s.path.join(name);
            std::os::unix::fs::symlink(target, &link).unwrap();
            assert!(
                copy(&src, &link)
                    .unwrap_err()
                    .contains("cannot be copied into itself")
                    && !target.join("self-src").exists()
            );
        }
        assert!(
            fs::read_to_string(src.join("kept.txt")).unwrap() == "kept"
                && copy(&src, &src).is_err()
                && copy(&src, &child).is_err()
                && move_entry(&src, &child).is_err()
        );
        let copied_link = copy(&s.path.join("same"), &src).unwrap();
        assert!(
            copied_link.symlink_metadata().unwrap().is_symlink()
                && fs::read_link(copied_link).unwrap() == src
        );

        let deep = s.directory("deep-src");
        let mut leaf = deep.clone();
        for _ in 0..100 {
            leaf.push("d");
            fs::create_dir(&leaf).unwrap();
        }
        seeddesk_atomic_file::write(leaf.join("file"), b"complete deep leaf").unwrap();
        std::os::unix::fs::symlink("file", leaf.join("link")).unwrap();
        fs::set_permissions(&leaf, fs::Permissions::from_mode(0o555)).unwrap();
        let deep_into = s.directory("deep-into");
        let copied = super::copy(&deep, &deep_into).unwrap();
        let copied_leaf = copied.join(leaf.strip_prefix(&deep).unwrap());
        assert_eq!(
            fs::read(copied_leaf.join("file")).unwrap(),
            b"complete deep leaf"
        );
        assert_eq!(
            fs::read_link(copied_leaf.join("link")).unwrap(),
            Path::new("file")
        );
        assert_eq!(
            fs::metadata(&copied_leaf).unwrap().permissions().mode() & 0o777,
            0o555
        );
        for p in [&leaf, &copied_leaf] {
            fs::set_permissions(p, fs::Permissions::from_mode(0o700)).unwrap();
        }

        let cancel_into = s.directory("deep-cancel");
        for (stop, made) in [(2, 0), (250, 1)] {
            let mut steps = 0;
            let err = super::copy_observed(&deep, &cancel_into, &mut |_| {
                steps += 1;
                steps < stop
            })
            .unwrap_err();
            assert!(
                err.contains("Copy cancelled")
                    && fs::read(leaf.join("file")).unwrap() == b"complete deep leaf"
                    && names_in(&cancel_into).len() == made
            );
        }
        assert!(error_free_leftovers(&cancel_into));
        assert!(fs::read_dir(&cancel_into).unwrap().all(|e| e
            .unwrap()
            .metadata()
            .unwrap()
            .permissions()
            .mode()
            & 0o777
            == 0o700));

        let id_src = s.directory("id-src");
        s.directory("id-src/a");
        s.directory("id-src/b");
        let cycle = s.directory("cycle");
        assert!(
            super::copy_tree_with_identity(&id_src, &cycle, &mut |_, _| (7, 8))
                .unwrap_err()
                .text
                .contains("contains itself through a mount")
        );
        let alias = s.directory("output-alias");
        let alias_err = super::copy_tree_with_identity(&id_src, &alias, &mut |path, m| {
            if path == id_src {
                (m.dev(), m.ino())
            } else {
                let r = fs::metadata(alias.join("id-src")).unwrap();
                (r.dev(), r.ino())
            }
        })
        .unwrap_err();
        assert!(alias_err.text.contains("cannot be copied into itself"));
        let siblings = s.directory("siblings");
        let copied = super::copy_tree_with_identity(&id_src, &siblings, &mut |path, m| {
            if path == id_src {
                (m.dev(), m.ino())
            } else {
                (11, 12)
            }
        })
        .unwrap();
        assert!(copied.join("a").is_dir() && copied.join("b").is_dir());
    }

    #[test]
    fn copies_start_private_and_preserve_modes_only_after_success() {
        let Some(_environment) = crate::test_support::isolated_test("copy-private-modes") else {
            return;
        };
        rustix::process::umask(rustix::fs::Mode::from_raw_mode(0o022));
        let scratch = Scratch::new("private-copy");
        let source = scratch.directory("source");
        let into = scratch.directory("into");
        let file = source.join("data");
        seeddesk_atomic_file::write(&file, b"secret bytes").unwrap();
        fs::set_permissions(&source, fs::Permissions::from_mode(0o700)).unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o7777;
        let copied = super::copy_observed(&source, &into, &mut |amount| {
            if amount > 0 {
                assert_eq!(mode(&into.join("source")), 0o700);
                assert_eq!(names_in(&into.join("source")), [".data.seeddesk-partial"]);
                assert_eq!(mode(&into.join("source/.data.seeddesk-partial")), 0o600);
            }
            true
        })
        .unwrap();
        assert_eq!(
            (&copied, names_in(&copied)),
            (&into.join("source"), vec!["data".into()])
        );
        assert_eq!((mode(&copied), mode(&copied.join("data"))), (0o700, 0o644));
        fs::set_permissions(&source, fs::Permissions::from_mode(0o755)).unwrap();
        let another = super::copy(&source, &into).unwrap();
        assert_eq!(mode(&another), 0o755);
    }

    #[test]
    fn deleting_a_mounted_root_preserves_contents_and_reports_the_localized_boundary() {
        let Some(environment) = crate::test_support::isolated_test_on_a_volume("delete-mount")
        else {
            return;
        };
        let volume = environment.volume.expect("an owned mounted volume");
        let sentinel = volume.join("sentinel");
        seeddesk_atomic_file::write(&sentinel, b"keep").unwrap();
        let error = super::delete_permanently_presented(&volume).unwrap_err();
        assert!(error.text.contains("Deletion stopped at a mounted folder"));
        assert_eq!(error.detail.as_deref(), Some(volume.to_str().unwrap()));
        assert_eq!(fs::read(&sentinel).unwrap(), b"keep");
        crate::regional::with_preferences(
            &crate::regional::Preferences {
                language: crate::regional::Language::German,
                ..crate::regional::Preferences::default()
            },
            || {
                assert!(super::ui::render(error.message.as_ref().unwrap())
                    .contains("eingehängten Ordner"));
                assert_eq!(error.detail.as_deref(), Some(volume.to_str().unwrap()));
            },
        );
        let ordinary = volume.join("ordinary");
        fs::create_dir(&ordinary).unwrap();
        seeddesk_atomic_file::write(ordinary.join("selected"), b"delete").unwrap();
        delete(&ordinary).unwrap();
        assert!(!ordinary.exists() && fs::read(&sentinel).unwrap() == b"keep");
    }
}

#[cfg(test)]
#[path = "copy_security_tests.rs"]
mod copy_security_tests;
