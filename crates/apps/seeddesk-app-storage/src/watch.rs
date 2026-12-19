//! Following files and directories as other programs change them: the one
//! watcher every app shares.
//!
//! An app that shows something kept on disk — a folder, a document, a device
//! node, a settings file its background half writes — asks an [`AsyncWatcher`]
//! on a window thread, or a [`Watcher`] on an I/O worker, to follow it and hear
//! what changed instead of reading it again on a timer.
//! The kernel announces every change through inotify, one descriptor per
//! process, so a window that is shown nothing new costs nothing at all.
//!
//! # What is followed
//!
//! Everything is followed **by path**, never by the inode that happened to be
//! there when the app asked:
//!
//! - [`Watcher::directory`] follows a directory's entries — what appears in
//!   it, is written, is renamed inside it and leaves it — and the directory
//!   itself going and coming back.
//! - [`Watcher::file`] follows one file: it appearing, being written or
//!   replaced, and going. A file is followed through the directory it lies
//!   in, because every document SeedDesk writes is written beside itself and
//!   renamed over the old one, and a watch on the old file's inode would be
//!   left watching a file nobody has any more after the first save.
//!
//! A path whose directory does not exist yet — a socket's runtime directory
//! before its server started, a state directory nothing has written to — is
//! followed through the nearest directory above it that does exist, and the
//! watch moves down by itself as each directory appears. A directory that is
//! deleted, renamed away or unmounted is followed the same way until
//! something stands at its path again. So an app asks once and never has to
//! notice that what it asked about went and came back.
//!
//! A `..` in a path leads where the kernel would take it: to the folder above
//! the one the path has reached, which every link on the way has led to. While
//! a folder before a `..` does not exist, neither does anything after it, so
//! the path is followed through the nearest directory above that folder.
//!
//! # What is heard
//!
//! [`Watcher::changes`] reads one bounded kernel batch without blocking and
//! answers it as [`Change`]s: which thing changed, and how —
//! [`What`]. Two things keep that bounded however busy the disk is:
//!
//! - one read answers at most [`MOST_CHANGES`] changes for one followed
//!   thing, and a thing that changed more often than that is answered with a
//!   single [`What::Overflowed`] instead, which says *read it again*;
//! - the kernel's own queue overflowing says the same for everything.
//!
//! Writes in progress are not announced: a writer may produce thousands of
//! those before a file is worth reading. A file is announced when its writer
//! closes it, and an atomic replacement when it is renamed into place.
//!
//! # Waking the window
//!
//! [`Watcher::on_loop`] puts the watcher on a window's loop — any calloop
//! loop, the shell's (`seeddesk_app_window::shell::Desk::handle`) or a background half's
//! own — and calls back with every read that found something. A thread waits
//! with [`Watcher::wait`], or with [`crate::wait::first_ready`] beside other
//! descriptors, since a watcher is a descriptor that becomes readable when the
//! kernel has something to say. A [`Watcher`] is a handle: clones share one
//! descriptor, so the app keeps one to change what is followed while its loop
//! holds another.

use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::io;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

use calloop::generic::{Generic, NoIoDrop};
use calloop::{Interest, LoopHandle, Mode, PostAction, Readiness, RegistrationToken};
use rustix::fs::inotify::{self, CreateFlags, ReadFlags, WatchFlags};
use rustix::io::Errno;

/// Cap per-read changes per target at 256; larger bursts collapse into one What::Overflowed because
/// re-reading is cheaper than draining thousands of events.
pub const MOST_CHANGES: usize = 256;

/// One kernel read per dispatch. Unread announcements stay on the level-
/// triggered descriptor, so a continuous producer cannot extend this batch.
const EVENT_BUFFER_BYTES: usize = 4096;

/// Bound detailed fanout before allocating it; larger batches ask each live
/// target to refresh once instead of building raw-events × attachments.
const MOST_EXPANSION: usize = 4096;

/// Every kernel watch is placed on a directory (target, parent, or nearest existing ancestor);
/// MODIFY is deliberately omitted (see module docs).
const WATCHED: WatchFlags = WatchFlags::CREATE
    .union(WatchFlags::DELETE)
    .union(WatchFlags::MOVED_FROM)
    .union(WatchFlags::MOVED_TO)
    .union(WatchFlags::CLOSE_WRITE)
    .union(WatchFlags::ATTRIB)
    .union(WatchFlags::DELETE_SELF)
    .union(WatchFlags::MOVE_SELF)
    .union(WatchFlags::ONLYDIR)
    .union(WatchFlags::EXCL_UNLINK);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Watched(u64);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub watched: Watched,
    pub what: What,
}

/// First four variants carry an entry's name within a followed directory; Appeared, Modified, and
/// Vanished describe the followed target itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum What {
    /// An entry appeared in a followed directory: made there, or moved in.
    Added(OsString),
    /// An entry of a followed directory was written and closed, or its
    /// permissions, owner or times changed.
    Changed(OsString),
    /// An entry left a followed directory: deleted, or moved out of it.
    Removed(OsString),
    /// An entry of a followed directory was renamed within it.
    Renamed { from: OsString, to: OsString },
    /// The followed thing appeared where nothing stood: made, moved into
    /// place, or the directory it lies in appeared with it already there.
    Appeared,
    /// A followed file was written and closed, replaced by another renamed
    /// over it, or its permissions, owner or times changed.
    Modified,
    /// The followed thing went: deleted, moved away, the directory it lies in
    /// gone, or its filesystem unmounted. It is still followed by its path,
    /// and [`What::Appeared`] says when something stands there again.
    Vanished,
    /// Kernel queue overflowed, target changed more than MOST_CHANGES times, or it can no longer be
    /// followed (Watcher::follows); re-read the target.
    Overflowed,
}

#[derive(Debug)]
struct Target {
    path: PathBuf,
    is_directory: bool,
    present: bool,
    following: Option<(i32, Role)>,
    guards: Vec<i32>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Role {
    /// Ancestor self-loss only; true watches a symbolic link itself.
    Guard(bool),
    Itself,
    /// The directory a followed file lies in, the file being `name`.
    Holding(OsString),
    /// The nearest directory above a followed path that does not exist yet,
    /// waiting for `next`, the name of the step below it on the way down.
    Above(OsString),
}

impl Role {
    fn mask(&self) -> WatchFlags {
        match self {
            Self::Guard(link) => {
                // Inotify always delivers UNMOUNT; it has no request-mask flag.
                let mask = WatchFlags::MOVE_SELF.union(WatchFlags::DELETE_SELF);
                if *link {
                    mask.union(WatchFlags::DONT_FOLLOW)
                } else {
                    mask.union(WatchFlags::ONLYDIR)
                }
            }
            _ => WATCHED,
        }
    }
}

#[derive(Clone, Debug)]
struct Attachment {
    watched: Watched,
    role: Role,
    path: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Raw {
    wd: i32,
    flags: ReadFlags,
    cookie: u32,
    name: Option<OsString>,
}

/// What the watcher needs of the kernel, so that what it makes of an
/// announcement can be proven without one.
trait Kernel {
    fn add(&mut self, path: &Path, mask: WatchFlags) -> rustix::io::Result<i32>;
    fn is_directory(&self, path: &Path) -> rustix::io::Result<bool>;
    fn link(&self, path: &Path) -> rustix::io::Result<Option<PathBuf>>;
    fn remove(&mut self, wd: i32);
    /// Whether something stands at `path`, without following a link at its
    /// end.
    fn exists(&self, path: &Path) -> bool;
}

struct Inotify<'a>(BorrowedFd<'a>);

impl Kernel for Inotify<'_> {
    fn add(&mut self, path: &Path, mask: WatchFlags) -> rustix::io::Result<i32> {
        inotify::add_watch(self.0, path, mask)
    }

    fn is_directory(&self, path: &Path) -> rustix::io::Result<bool> {
        std::fs::metadata(path)
            .map(|m| m.is_dir())
            .map_err(|e| Errno::from_io_error(&e).unwrap_or(Errno::IO))
    }

    fn link(&self, path: &Path) -> rustix::io::Result<Option<PathBuf>> {
        let data = std::fs::symlink_metadata(path)
            .map_err(|e| Errno::from_io_error(&e).unwrap_or(Errno::IO))?;
        if data.is_symlink() {
            std::fs::read_link(path)
                .map(Some)
                .map_err(|e| Errno::from_io_error(&e).unwrap_or(Errno::IO))
        } else {
            Ok(None)
        }
    }

    fn remove(&mut self, wd: i32) {
        // A watch the kernel already dropped — its directory deleted or
        // unmounted — answers that it does not exist, which is the outcome
        // asked for.
        let _ = inotify::remove_watch(self.0, wd);
    }

    fn exists(&self, path: &Path) -> bool {
        std::fs::symlink_metadata(path).is_ok()
    }
}

#[derive(Debug, Default)]
struct State {
    targets: HashMap<Watched, Target>,
    /// Which targets each kernel watch is following. Two targets in one
    /// directory share its watch: the kernel answers a second watch of one
    /// directory with the first one's number.
    watches: HashMap<i32, Vec<Attachment>>,
    next: u64,
    /// Changes read out of the descriptor while something else was being done
    /// — a target being forgotten — and not handed out yet.
    held: Vec<Change>,
    /// A rename whose first half has been read and whose second has not.
    moving: Option<Raw>,
    broken: bool,
}

impl State {
    fn add(
        &mut self,
        kernel: &mut impl Kernel,
        path: &Path,
        is_directory: bool,
    ) -> io::Result<Watched> {
        if self.broken {
            return Err(io::Error::other("this watcher stopped answering"));
        }
        let path = std::path::absolute(path)?;
        let watched = Watched(self.next);
        self.next += 1;
        self.targets.insert(
            watched,
            Target {
                path,
                is_directory,
                present: false,
                following: None,
                guards: Vec::new(),
            },
        );
        if let Err(error) = self.arm(kernel, watched) {
            self.targets.remove(&watched);
            return Err(error.into());
        }
        Ok(watched)
    }

    /// Follow `watched` from wherever it now can be followed, and note whether
    /// something stands at its path. A target that cannot be followed at all
    /// is left with nothing following it, and says so with the error.
    fn attach(
        &mut self,
        kernel: &mut impl Kernel,
        watched: Watched,
        path: &Path,
        role: Role,
    ) -> rustix::io::Result<i32> {
        // Extend first, then explicitly set the union; release sets a smaller union.
        let wd = kernel.add(path, role.mask().union(WatchFlags::MASK_ADD))?;
        let users = self.watches.entry(wd).or_default();
        users.push(Attachment {
            watched,
            role,
            path: path.to_owned(),
        });
        let mask = users.iter().fold(WatchFlags::empty(), |mask, user| {
            mask.union(user.role.mask())
        });
        if let Err(error) = kernel.add(path, mask) {
            users.pop();
            if users.is_empty() {
                self.watches.remove(&wd);
                kernel.remove(wd);
            }
            return Err(error);
        }
        Ok(wd)
    }

    fn arm(&mut self, kernel: &mut impl Kernel, watched: Watched) -> rustix::io::Result<()> {
        self.release(kernel, watched);
        let Some(target) = self.targets.get(&watched) else {
            return Ok(());
        };
        let (path, is_directory) = (target.path.clone(), target.is_directory);
        for _ in 0..ARM_ATTEMPTS {
            let attempt = (|| {
                let requested_directory = if is_directory {
                    path.as_path()
                } else {
                    path.parent().ok_or(Errno::INVAL)?
                };
                let Guarded {
                    resolved,
                    guards,
                    reached,
                } = guard_paths(kernel, requested_directory)?;
                let resolved_path = if is_directory || !reached {
                    resolved
                } else {
                    resolved.join(path.file_name().ok_or(Errno::INVAL)?)
                };
                let Some((role, directory)) =
                    walk(kernel, &resolved_path, is_directory || !reached)?
                else {
                    return Err(Errno::NOENT);
                };
                // The folder a `..` waits for has appeared since.
                if !reached && !matches!(role, Role::Above(_)) {
                    return Err(Errno::AGAIN);
                }
                for (guard, link) in &guards {
                    let wd = self.attach(kernel, watched, guard, Role::Guard(*link))?;
                    self.targets.get_mut(&watched).unwrap().guards.push(wd);
                }
                let wd = self.attach(kernel, watched, &directory, role.clone())?;
                self.targets.get_mut(&watched).unwrap().following = Some((wd, role.clone()));
                // Recheck the chain after installation, including inode identity.
                for (guard, link) in &guards {
                    let expected = self.watches.iter().find_map(|(wd, users)| {
                        users
                            .iter()
                            .any(|u| {
                                u.watched == watched
                                    && u.path == *guard
                                    && u.role == Role::Guard(*link)
                            })
                            .then_some(*wd)
                    });
                    let actual =
                        kernel.add(guard, Role::Guard(*link).mask().union(WatchFlags::MASK_ADD))?;
                    if expected != Some(actual) {
                        if !self.watches.contains_key(&actual) {
                            kernel.remove(actual);
                        }
                        return Err(Errno::AGAIN);
                    }
                }
                if matches!(&role, Role::Above(next) if kernel.exists(&directory.join(next))) {
                    return Err(Errno::AGAIN);
                }
                let target = self.targets.get_mut(&watched).unwrap();
                target.present = !matches!(role, Role::Above(_)) && kernel.exists(&path);
                Ok(())
            })();
            match attempt {
                Ok(()) => return Ok(()),
                Err(error) => {
                    self.release(kernel, watched);
                    if !matches!(error, Errno::AGAIN | Errno::NOENT | Errno::NOTDIR) {
                        self.targets.get_mut(&watched).unwrap().present = false;
                        return Err(error);
                    }
                }
            }
        }
        self.targets.get_mut(&watched).unwrap().present = false;
        Err(Errno::AGAIN)
    }

    fn release(&mut self, kernel: &mut impl Kernel, watched: Watched) {
        let Some(target) = self.targets.get_mut(&watched) else {
            return;
        };
        let mut held = std::mem::take(&mut target.guards);
        if let Some((wd, _)) = target.following.take() {
            held.push(wd);
        }
        held.sort_unstable();
        held.dedup();
        for wd in held {
            let Some(users) = self.watches.get_mut(&wd) else {
                continue;
            };
            users.retain(|user| user.watched != watched);
            if users.is_empty() {
                self.watches.remove(&wd);
                kernel.remove(wd);
            } else {
                let mask = users.iter().fold(WatchFlags::empty(), |mask, user| {
                    mask.union(user.role.mask())
                });
                if kernel.add(&users[0].path, mask).is_err() {
                    // A path lost during release is explicitly unfollowed until rearmed.
                    for user in users {
                        if let Some(target) = self.targets.get_mut(&user.watched) {
                            target.following = None;
                        }
                    }
                }
            }
        }
    }

    fn forget(&mut self, kernel: &mut impl Kernel, watched: Watched) {
        self.release(kernel, watched);
        self.targets.remove(&watched);
        self.held.retain(|change| change.watched != watched);
    }

    /// Make changes out of a batch of announcements, in the order they were
    /// made. A target re-armed on the way is armed against the filesystem as
    /// it stands now, which is no earlier than the announcements read.
    fn absorb(&mut self, kernel: &mut impl Kernel, batch: Vec<Raw>, out: &mut Vec<Change>) {
        for raw in batch {
            // The second half of a rename follows its first immediately; any
            // other announcement in between says the first half moved
            // something out of reach.
            if let Some(moving) = self.moving.take() {
                if raw.flags.contains(ReadFlags::MOVED_TO)
                    && raw.cookie == moving.cookie
                    && raw.wd == moving.wd
                {
                    self.renamed(kernel, &moving, &raw, out);
                    continue;
                }
                self.one(kernel, moving, out);
            }
            if raw.flags.contains(ReadFlags::MOVED_FROM) {
                self.moving = Some(raw);
                continue;
            }
            self.one(kernel, raw, out);
        }
    }

    /// Bound detail before expansion, including targets sharing a descriptor.
    /// Overflow recovery is one recheck per live target, never per raw event.
    fn dispatch(&mut self, kernel: &mut impl Kernel, batch: Vec<Raw>, out: &mut Vec<Change>) {
        let expansion = batch.iter().try_fold(0_usize, |total, raw| {
            let count = if raw.flags.contains(ReadFlags::QUEUE_OVERFLOW) {
                self.targets.len()
            } else {
                self.watches.get(&raw.wd).map_or(0, Vec::len)
            };
            total
                .checked_add(count)
                .filter(|count| *count <= MOST_EXPANSION)
        });
        if expansion.is_none() {
            self.moving = None;
            self.one(
                kernel,
                Raw {
                    wd: -1,
                    flags: ReadFlags::QUEUE_OVERFLOW,
                    cookie: 0,
                    name: None,
                },
                out,
            );
            return;
        }
        self.absorb(kernel, batch, out);
        // Split rename across reads: emit refresh rather than removal, since MOVED_TO may still be
        // unread.
        if let Some(moving) = self.moving.take() {
            for user in self.watches.get(&moving.wd).into_iter().flatten() {
                let concerned = match &user.role {
                    Role::Itself => true,
                    Role::Holding(name) | Role::Above(name) => moving.name.as_ref() == Some(name),
                    Role::Guard(_) => false,
                };
                if concerned {
                    out.push(Change {
                        watched: user.watched,
                        what: What::Overflowed,
                    });
                }
            }
        }
    }

    /// The batch is over: a rename whose second half never came moved
    /// something out of every followed directory.
    #[cfg(test)]
    fn settle(&mut self, kernel: &mut impl Kernel, out: &mut Vec<Change>) {
        if let Some(moving) = self.moving.take() {
            self.one(kernel, moving, out);
        }
    }

    fn renamed(&mut self, kernel: &mut impl Kernel, from: &Raw, to: &Raw, out: &mut Vec<Change>) {
        let (Some(old), Some(new)) = (from.name.clone(), to.name.clone()) else {
            return;
        };
        for attachment in self.watches.get(&from.wd).cloned().unwrap_or_default() {
            let Attachment { watched, role, .. } = attachment;
            match role {
                Role::Guard(_) => {}
                Role::Itself => out.push(Change {
                    watched,
                    what: What::Renamed {
                        from: old.clone(),
                        to: new.clone(),
                    },
                }),
                Role::Holding(name) => {
                    if name == old {
                        self.went(watched, out);
                    }
                    if name == new {
                        self.came(watched, out);
                    }
                }
                Role::Above(next) => {
                    if next == new || next == old {
                        self.rearm(kernel, watched, out);
                    }
                }
            }
        }
    }

    #[cfg(test)]
    fn role(&self, watched: Watched) -> Option<(i32, Role)> {
        self.targets.get(&watched)?.following.clone()
    }

    fn one(&mut self, kernel: &mut impl Kernel, raw: Raw, out: &mut Vec<Change>) {
        if raw.flags.contains(ReadFlags::QUEUE_OVERFLOW) {
            // The kernel dropped announcements, about any of the watches. Every
            // target is armed again against the filesystem as it is, and told
            // to read itself again.
            let all: Vec<Watched> = self.targets.keys().copied().collect();
            for watched in all {
                self.rearm(kernel, watched, out);
                out.push(Change {
                    watched,
                    what: What::Overflowed,
                });
            }
            return;
        }
        let lost = raw.flags.intersects(
            ReadFlags::IGNORED | ReadFlags::UNMOUNT | ReadFlags::DELETE_SELF | ReadFlags::MOVE_SELF,
        );
        if lost {
            // Drop the watch even on MOVE_SELF, because inotify keeps following the renamed
            // directory.
            let Some(users) = self.watches.remove(&raw.wd) else {
                return;
            };
            let mut affected: Vec<_> = users.iter().map(|user| user.watched).collect();
            affected.sort_unstable();
            affected.dedup();
            kernel.remove(raw.wd);
            // Retire every old descendant before rearming any affected target.
            let previous: Vec<_> = affected
                .iter()
                .map(|user| (*user, self.present(*user)))
                .collect();
            for user in &affected {
                self.release(kernel, *user);
            }
            for (user, was_present) in previous {
                self.rearm(kernel, user, out);
                if was_present && self.present(user) && self.follows(user) {
                    out.push(Change {
                        watched: user,
                        what: What::Overflowed,
                    });
                }
            }
            return;
        }
        let users = self.watches.get(&raw.wd).cloned().unwrap_or_default();
        for Attachment { watched, role, .. } in users {
            let Some(name) = raw.name.clone() else {
                continue;
            };
            match role {
                Role::Itself => {
                    let what = if raw
                        .flags
                        .intersects(ReadFlags::CREATE | ReadFlags::MOVED_TO)
                    {
                        What::Added(name)
                    } else if raw
                        .flags
                        .intersects(ReadFlags::DELETE | ReadFlags::MOVED_FROM)
                    {
                        What::Removed(name)
                    } else {
                        What::Changed(name)
                    };
                    out.push(Change { watched, what });
                }
                Role::Holding(file) if file == name => {
                    if raw
                        .flags
                        .intersects(ReadFlags::DELETE | ReadFlags::MOVED_FROM)
                    {
                        self.went(watched, out);
                    } else {
                        self.came(watched, out);
                    }
                }
                Role::Holding(_) => {}
                Role::Above(next) if next == name => {
                    if raw
                        .flags
                        .intersects(ReadFlags::CREATE | ReadFlags::MOVED_TO)
                    {
                        self.rearm(kernel, watched, out);
                    }
                }
                Role::Above(_) | Role::Guard(_) => {}
            }
        }
    }

    fn came(&mut self, watched: Watched, out: &mut Vec<Change>) {
        if let Some(target) = self.targets.get_mut(&watched) {
            let what = if target.present {
                What::Modified
            } else {
                What::Appeared
            };
            target.present = true;
            out.push(Change { watched, what });
        }
    }

    fn went(&mut self, watched: Watched, out: &mut Vec<Change>) {
        if let Some(target) = self.targets.get_mut(&watched) {
            if std::mem::replace(&mut target.present, false) {
                out.push(Change {
                    watched,
                    what: What::Vanished,
                });
            }
        }
    }

    fn rearm(&mut self, kernel: &mut impl Kernel, watched: Watched, out: &mut Vec<Change>) {
        let Some(was) = self.targets.get(&watched).map(|target| target.present) else {
            return;
        };
        let armed = self.arm(kernel, watched).is_ok();
        let now = self
            .targets
            .get(&watched)
            .is_some_and(|target| target.present);
        let what = match (was, now) {
            (false, true) => What::Appeared,
            (true, false) => What::Vanished,
            _ if !armed => What::Overflowed,
            _ => return,
        };
        out.push(Change { watched, what });
    }

    fn follows(&self, watched: Watched) -> bool {
        !self.broken
            && self
                .targets
                .get(&watched)
                .is_some_and(|target| target.following.is_some())
    }

    fn present(&self, watched: Watched) -> bool {
        self.targets
            .get(&watched)
            .is_some_and(|target| target.present)
    }
}

/// How many times arming looks again for a folder made while it was
/// moving up to the one above it.
const ARM_ATTEMPTS: usize = 16;

/// Find the kernel watch that can follow `path` now: on the folder itself, on
/// the folder a file lies in, or on the nearest folder above that exists.
/// Answers the watch, why it follows, and the folder it is on.
fn walk(
    kernel: &impl Kernel,
    path: &Path,
    is_directory: bool,
) -> rustix::io::Result<Option<(Role, PathBuf)>> {
    let mut attempt = if is_directory {
        Some((path.to_path_buf(), Role::Itself))
    } else {
        path.parent()
            .zip(path.file_name())
            .map(|(parent, name)| (parent.to_owned(), Role::Holding(name.to_owned())))
    };
    while let Some((directory, role)) = attempt.take() {
        match kernel.is_directory(&directory) {
            Ok(true) => return Ok(Some((role, directory))),
            Ok(false) | Err(Errno::NOENT | Errno::NOTDIR) => {}
            Err(error) => return Err(error),
        }
        attempt = directory
            .parent()
            .zip(directory.file_name())
            .map(|(parent, name)| (parent.to_owned(), Role::Above(name.to_owned())));
    }
    Ok(None)
}

struct Guarded {
    resolved: PathBuf,
    /// Every directory on the way, and every link, which is `true`.
    guards: Vec<(PathBuf, bool)>,
    /// Whether the whole path was resolved: one that has a `..` after a folder
    /// that does not exist leads nowhere until that folder does, and is
    /// resolved as far as that folder.
    reached: bool,
}

/// Install ancestor/symlink guards top-down before the content watch.
fn guard_paths(kernel: &impl Kernel, directory: &Path) -> rustix::io::Result<Guarded> {
    let mut guards = vec![(PathBuf::from("/"), false)];
    let mut resolved = PathBuf::from("/");
    let mut parts: std::collections::VecDeque<_> = directory
        .components()
        .map(|part| part.as_os_str().to_owned())
        .collect();
    let mut links = 0;
    let mut missing = false;
    while let Some(part) = parts.pop_front() {
        if missing {
            if part == ".." {
                return Ok(Guarded {
                    resolved,
                    guards,
                    reached: false,
                });
            }
            resolved.push(part);
            continue;
        }
        match Path::new(&part).components().next() {
            Some(Component::RootDir) => {
                resolved = PathBuf::from("/");
            }
            Some(Component::CurDir) => {}
            Some(Component::ParentDir) => {
                resolved.pop();
            }
            Some(Component::Normal(_)) => {
                let next = resolved.join(&part);
                let target = match kernel.link(&next) {
                    Ok(target) => target,
                    Err(Errno::NOENT | Errno::NOTDIR) => {
                        missing = true;
                        resolved = next;
                        continue;
                    }
                    Err(error) => return Err(error),
                };
                if let Some(target) = target {
                    guards.push((next, true));
                    links += 1;
                    if links > 40 {
                        return Err(Errno::LOOP);
                    }
                    for part in target.components().rev() {
                        parts.push_front(part.as_os_str().to_owned());
                    }
                } else {
                    match kernel.is_directory(&next) {
                        Ok(true) => {}
                        Ok(false) | Err(Errno::NOENT | Errno::NOTDIR) => {
                            missing = true;
                            resolved = next;
                            continue;
                        }
                        Err(error) => return Err(error),
                    }
                    resolved = next;
                    guards.push((resolved.clone(), false));
                }
            }
            _ => return Err(Errno::INVAL),
        }
    }
    Ok(Guarded {
        resolved,
        guards,
        reached: true,
    })
}

/// Keep what one read answers bounded: at most [`MOST_CHANGES`] for one
/// target, one [`What::Overflowed`] in their place for a target that changed
/// more often, and a change said twice in a row said once.
fn bounded(changes: Vec<Change>) -> Vec<Change> {
    let mut counts: HashMap<Watched, usize> = HashMap::new();
    for change in &changes {
        *counts.entry(change.watched).or_default() += 1;
    }
    let mut out: Vec<Change> = Vec::with_capacity(changes.len().min(MOST_CHANGES));
    let mut overflowed: HashSet<Watched> = HashSet::new();
    for change in changes {
        let busy = counts
            .get(&change.watched)
            .is_some_and(|count| *count > MOST_CHANGES);
        if busy || change.what == What::Overflowed {
            if overflowed.insert(change.watched) {
                out.push(Change {
                    watched: change.watched,
                    what: What::Overflowed,
                });
            }
            continue;
        }
        if overflowed.contains(&change.watched) {
            continue;
        }
        if out.last() == Some(&change) {
            continue;
        }
        out.push(change);
    }
    // A target told to read itself again needs nothing else from this read.
    out.retain(|change| change.what == What::Overflowed || !overflowed.contains(&change.watched));
    out
}

/// Whether a path is one `path_needs_worker` names, each `..` in it led to the
/// folder above. That is the folder really above: no link was followed on the
/// way, or the path is left unfollowed for it.
fn left_unfollowed(path: &Path) -> bool {
    use seeddesk_filesystem::scheduling::path_needs_worker;
    let mut reached = PathBuf::new();
    for part in path.components() {
        if part == Component::ParentDir {
            if path_needs_worker(&reached) {
                return true;
            }
            reached.pop();
        } else {
            reached.push(part);
        }
    }
    path_needs_worker(&reached)
}

#[derive(Debug)]
struct Shared {
    descriptor: OwnedFd,
    state: Mutex<State>,
}

/// Follows files and directories as other programs change them. Clones share
/// one kernel descriptor; see the module documentation.
#[derive(Clone, Debug)]
pub struct Watcher {
    shared: Arc<Shared>,
}

impl Watcher {
    /// Creates a NONBLOCK|CLOEXEC watcher so child apps do not inherit the fd. Fails if
    /// fs.inotify.max_user_instances is exhausted across the user's programs.
    pub fn new() -> io::Result<Self> {
        let descriptor = inotify::init(CreateFlags::NONBLOCK | CreateFlags::CLOEXEC)?;
        Ok(Self {
            shared: Arc::new(Shared {
                descriptor,
                state: Mutex::new(State::default()),
            }),
        })
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.shared
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn kernel(&self) -> Inotify<'_> {
        Inotify(self.shared.descriptor.as_fd())
    }

    /// Follows the directory at path (even if not yet created); fails if path cannot be made
    /// absolute, lacks read permission, or hits fs.inotify.max_user_watches.
    pub fn directory(&self, path: impl AsRef<Path>) -> io::Result<Watched> {
        let mut kernel = self.kernel();
        self.state().add(&mut kernel, path.as_ref(), true)
    }

    /// Follows the file at path even before it or its parent exists; errors like
    /// Watcher::directory, and also refuses paths without a file name (e.g. / or trailing ..).
    pub fn file(&self, path: impl AsRef<Path>) -> io::Result<Watched> {
        let path = path.as_ref();
        if path.file_name().is_none() || path.components().next_back() == Some(Component::ParentDir)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "a file is followed by its name, and this path ends in none",
            ));
        }
        let mut kernel = self.kernel();
        self.state().add(&mut kernel, path, false)
    }

    /// Stop following `watched`. Nothing more is said about it, including
    /// what had been announced but not read yet.
    pub fn forget(&self, watched: Watched) {
        let mut kernel = self.kernel();
        let mut state = self.state();
        // Dispatch one batch before detaching so other targets sharing the wd do not lose pending
        // events.
        let mut read = Vec::new();
        if let Ok(batch) = read_all(self.shared.descriptor.as_fd()) {
            state.dispatch(&mut kernel, batch, &mut read);
        }
        read.extend(std::mem::take(&mut state.held));
        state.held = bounded(read);
        state.forget(&mut kernel, watched);
    }

    /// The path `watched` follows, as an absolute path.
    #[must_use]
    pub fn path(&self, watched: Watched) -> Option<PathBuf> {
        self.state()
            .targets
            .get(&watched)
            .map(|target| target.path.clone())
    }

    /// True while a kernel watch covers watched (itself, its parent, or an ancestor); once the
    /// descriptor stops answering this returns false and callers must poll on a timer.
    #[must_use]
    pub fn follows(&self, watched: Watched) -> bool {
        self.state().follows(watched)
    }

    /// Whether the watcher's descriptor stopped answering: from then on it
    /// follows nothing, and an app that must still notice changes looks
    /// again on a timer of its own.
    #[must_use]
    pub fn stopped(&self) -> bool {
        self.state().broken
    }

    /// Whether something stands at the path `watched` follows, as the last
    /// announcement read left it.
    #[must_use]
    pub fn present(&self, watched: Watched) -> bool {
        self.state().present(watched)
    }

    /// Reads one nonblocking bounded batch (more may remain on the fd); on descriptor failure,
    /// stops following all targets and returns the error once.
    pub fn changes(&self) -> io::Result<Vec<Change>> {
        let mut kernel = self.kernel();
        let mut state = self.state();
        if state.broken {
            return Ok(Vec::new());
        }
        let batch = match read_all(self.shared.descriptor.as_fd()) {
            Ok(batch) => batch,
            Err(error) => {
                state.broken = true;
                return Err(error.into());
            }
        };
        let mut out = std::mem::take(&mut state.held);
        state.dispatch(&mut kernel, batch, &mut out);
        Ok(bounded(out))
    }

    /// Waits until changes arrive or bound expires (returning empty on timeout); errors match
    /// Watcher::changes or wait failure.
    pub fn wait(&self, bound: &impl crate::wait::Bound) -> io::Result<Vec<Change>> {
        loop {
            let changes = self.changes()?;
            if !changes.is_empty() || self.state().broken {
                return Ok(changes);
            }
            if !crate::wait::ready(self, crate::wait::Interest::Readable, bound)? {
                return self.changes();
            }
        }
    }

    /// Registers the watcher on handle's loop (Shell for windows); if the descriptor stops
    /// answering, removes the source and sends What::Overflowed once for all targets.
    pub fn on_loop<D: 'static>(
        &self,
        handle: &LoopHandle<'static, D>,
        mut changed: impl FnMut(Vec<Change>, &mut D) + 'static,
    ) -> io::Result<RegistrationToken> {
        handle
            .insert_source(
                Generic::new(self.clone(), Interest::READ, Mode::Level),
                move |_: Readiness, watcher: &mut NoIoDrop<Self>, data: &mut D| match watcher
                    .changes()
                {
                    Ok(changes) => {
                        if !changes.is_empty() {
                            changed(changes, data);
                        }
                        Ok(PostAction::Continue)
                    }
                    Err(error) => {
                        eprintln!("watch: file changes stopped arriving: {error}");
                        let everything = watcher
                            .state()
                            .targets
                            .keys()
                            .map(|watched| Change {
                                watched: *watched,
                                what: What::Overflowed,
                            })
                            .collect();
                        changed(everything, data);
                        Ok(PostAction::Remove)
                    }
                },
            )
            .map_err(|error| io::Error::other(error.error))
    }
}

impl AsFd for Watcher {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.shared.descriptor.as_fd()
    }
}

/// The last immutable answer from the asynchronous watch owner. Reading this
/// status never classifies a path or waits for the owner's filesystem work.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WatchStatus {
    Pending,
    Followed { present: bool },
    Excluded,
    Unfollowed(String),
}

/// Initial arm completion, fenced by both the request and caller generation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArmAck {
    pub watched: Watched,
    pub generation: u64,
    pub path: PathBuf,
    pub status: WatchStatus,
}

/// A bounded completion snapshot. Changes keep their unique request identity;
/// a forgotten or superseded request cannot acquire a newer target's identity.
#[derive(Clone, Debug, Default)]
pub struct WatchBatch {
    pub armed: Vec<ArmAck>,
    pub changes: Vec<Change>,
}

#[derive(Clone, Debug)]
struct DesiredWatch {
    generation: u64,
    path: PathBuf,
    directory: bool,
}

#[derive(Default, Debug)]
struct WatchMailbox {
    next: u64,
    desired: HashMap<Watched, DesiredWatch>,
    statuses: HashMap<Watched, WatchStatus>,
    ready: WatchBatch,
    started: bool,
    stopped: bool,
}

struct AsyncShared {
    mailbox: Mutex<WatchMailbox>,
    command: Arc<crate::wait::Wake>,
    ready: crate::wait::Wake,
    excluded: fn(&Path) -> bool,
}

impl AsyncShared {
    fn mailbox(&self) -> MutexGuard<'_, WatchMailbox> {
        self.mailbox.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Drop for AsyncShared {
    fn drop(&mut self) {
        // Owner holds only a Weak handle; drop wakes without joining so hung storage cannot block
        // UI.
        let _ = self.command.wake();
    }
}

/// Nonblocking window facade over one lazy, sleeping I/O owner. Only that
/// owner holds State and Inotify. Its mailbox locks cover memory operations
/// and wakeups exclusively, never classification, arming, rearming or removal.
#[derive(Clone)]
pub struct AsyncWatcher {
    shared: Arc<AsyncShared>,
}

impl AsyncWatcher {
    /// Prepare a watcher; the first desired target starts its owner. It leaves
    /// paths of a session's filesystems and paths through links unfollowed,
    /// because waiting for a disconnected one would hold up every other.
    pub fn new() -> io::Result<Self> {
        Self::with_classifier(left_unfollowed)
    }

    /// Use the caller's existing exclusion policy, evaluated on the owner.
    pub fn with_classifier(excluded: fn(&Path) -> bool) -> io::Result<Self> {
        Ok(Self {
            shared: Arc::new(AsyncShared {
                mailbox: Mutex::new(WatchMailbox::default()),
                command: Arc::new(crate::wait::Wake::new()?),
                ready: crate::wait::Wake::new()?,
                excluded,
            }),
        })
    }

    /// Request a directory without examining it. Use a new generation after
    /// navigation, and forget the previous request even while it is pending.
    pub fn directory(&self, generation: u64, path: impl AsRef<Path>) -> Watched {
        self.request(generation, path.as_ref(), true)
    }

    /// Request a file without examining it; completion reports refusal too.
    pub fn file(&self, generation: u64, path: impl AsRef<Path>) -> Watched {
        self.request(generation, path.as_ref(), false)
    }

    fn request(&self, generation: u64, path: &Path, directory: bool) -> Watched {
        let mut mailbox = self.shared.mailbox();
        let watched = Watched(mailbox.next);
        mailbox.next = mailbox
            .next
            .checked_add(1)
            .expect("watch request identities exhausted");
        mailbox.desired.insert(
            watched,
            DesiredWatch {
                generation,
                path: path.to_owned(),
                directory,
            },
        );
        mailbox.statuses.insert(watched, WatchStatus::Pending);
        if !mailbox.started {
            mailbox.started = true;
            let shared = Arc::downgrade(&self.shared);
            let command = self.shared.command.clone();
            if let Err(error) = std::thread::Builder::new()
                .name("file-watch".into())
                .spawn(move || async_owner(shared, command))
            {
                mailbox.stopped = true;
                publish_failure(&mut mailbox, error.to_string());
                let _ = self.shared.ready.wake();
            }
        } else if mailbox.stopped {
            publish_failure(&mut mailbox, "file notifications stopped".into());
            let _ = self.shared.ready.wake();
        }
        let _ = self.shared.command.wake();
        watched
    }

    /// Withdraw a desired target and all its unread replies immediately.
    pub fn forget(&self, watched: Watched) {
        let mut mailbox = self.shared.mailbox();
        mailbox.desired.remove(&watched);
        mailbox.statuses.remove(&watched);
        mailbox.ready.armed.retain(|ack| ack.watched != watched);
        mailbox
            .ready
            .changes
            .retain(|change| change.watched != watched);
        let _ = self.shared.command.wake();
    }

    pub fn status(&self, watched: Watched) -> Option<WatchStatus> {
        self.shared.mailbox().statuses.get(&watched).cloned()
    }

    pub fn follows(&self, watched: Watched) -> bool {
        matches!(self.status(watched), Some(WatchStatus::Followed { .. }))
    }

    pub fn present(&self, watched: Watched) -> bool {
        matches!(
            self.status(watched),
            Some(WatchStatus::Followed { present: true })
        )
    }

    pub fn stopped(&self) -> bool {
        self.shared.mailbox().stopped
    }

    /// Consume already-published completions; this performs no filesystem I/O.
    pub fn changes(&self) -> WatchBatch {
        let mut mailbox = self.shared.mailbox();
        let _ = self.shared.ready.clear();
        std::mem::take(&mut mailbox.ready)
    }

    pub fn on_loop<D: 'static>(
        &self,
        handle: &LoopHandle<'static, D>,
        mut changed: impl FnMut(WatchBatch, &mut D) + 'static,
    ) -> io::Result<RegistrationToken> {
        handle
            .insert_source(
                Generic::new(self.clone(), Interest::READ, Mode::Level),
                move |_: Readiness, watcher: &mut NoIoDrop<Self>, data: &mut D| {
                    let batch = watcher.changes();
                    if !batch.armed.is_empty() || !batch.changes.is_empty() {
                        changed(batch, data);
                    }
                    Ok(PostAction::Continue)
                },
            )
            .map_err(|error| io::Error::other(error.error))
    }
}

impl AsFd for AsyncWatcher {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.shared.ready.as_fd()
    }
}

fn publish_failure(mailbox: &mut WatchMailbox, error: String) {
    for (watched, desired) in &mailbox.desired {
        let status = WatchStatus::Unfollowed(error.clone());
        if mailbox.statuses.get(watched) == Some(&WatchStatus::Pending) {
            mailbox.ready.armed.push(ArmAck {
                watched: *watched,
                generation: desired.generation,
                path: desired.path.clone(),
                status: status.clone(),
            });
        }
        mailbox.statuses.insert(*watched, status);
        mailbox.ready.changes.push(Change {
            watched: *watched,
            what: What::Overflowed,
        });
    }
    mailbox.ready.changes = bounded(std::mem::take(&mut mailbox.ready.changes));
}

/// Steppable owner state: tests execute reconciliation without spawning a
/// thread and can leave any arm pending while the foreground keeps working.
#[derive(Default)]
struct WatchOwner {
    state: State,
    targets: HashMap<Watched, Option<Watched>>,
}

impl WatchOwner {
    fn reconcile(
        &mut self,
        kernel: &mut impl Kernel,
        desired: &HashMap<Watched, DesiredWatch>,
        excluded: impl Fn(&Path) -> bool,
    ) -> Vec<ArmAck> {
        self.targets.retain(|request, target| {
            if desired.contains_key(request) {
                return true;
            }
            if let Some(target) = target {
                self.state.forget(kernel, *target);
            }
            false
        });
        let mut acks = Vec::new();
        for (watched, request) in desired {
            if self.targets.contains_key(watched) {
                continue;
            }
            let answer = if excluded(&request.path) {
                Ok(None)
            } else if !request.directory
                && (request.path.file_name().is_none()
                    || request.path.components().next_back() == Some(Component::ParentDir))
            {
                Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "a followed file needs a name",
                ))
            } else {
                self.state
                    .add(kernel, &request.path, request.directory)
                    .map(Some)
            };
            let (target, status) = match answer {
                Ok(Some(target)) => (
                    Some(target),
                    WatchStatus::Followed {
                        present: self.state.present(target),
                    },
                ),
                Ok(None) => (None, WatchStatus::Excluded),
                Err(error) => (None, WatchStatus::Unfollowed(error.to_string())),
            };
            self.targets.insert(*watched, target);
            acks.push(ArmAck {
                watched: *watched,
                generation: request.generation,
                path: request.path.clone(),
                status,
            });
        }
        acks
    }

    fn translate(&self, changes: Vec<Change>) -> Vec<Change> {
        let requests: HashMap<_, _> = self
            .targets
            .iter()
            .filter_map(|(request, target)| target.map(|target| (target, *request)))
            .collect();
        changes
            .into_iter()
            .filter_map(|change| {
                requests.get(&change.watched).map(|watched| Change {
                    watched: *watched,
                    what: change.what,
                })
            })
            .collect()
    }
}

fn publish_owner(
    shared: &AsyncShared,
    owner: &WatchOwner,
    acks: Vec<ArmAck>,
    changes: Vec<Change>,
) {
    let mut mailbox = shared.mailbox();
    // Check desired ownership after I/O: navigation and close may have run
    // during any classification/arm. An obsolete ack never enters the cache.
    for ack in acks {
        if mailbox.desired.contains_key(&ack.watched) {
            mailbox.statuses.insert(ack.watched, ack.status.clone());
            mailbox.ready.armed.push(ack);
        }
    }
    for (request, target) in &owner.targets {
        if let Some(target) = target {
            if mailbox.desired.contains_key(request) {
                let status = if owner.state.follows(*target) {
                    WatchStatus::Followed {
                        present: owner.state.present(*target),
                    }
                } else {
                    WatchStatus::Unfollowed("file notifications stopped".into())
                };
                mailbox.statuses.insert(*request, status);
            }
        }
    }
    let changes = changes
        .into_iter()
        .filter(|change| mailbox.desired.contains_key(&change.watched))
        .collect::<Vec<_>>();
    mailbox.ready.changes.extend(changes);
    mailbox.ready.changes = bounded(std::mem::take(&mut mailbox.ready.changes));
    if !mailbox.ready.armed.is_empty() || !mailbox.ready.changes.is_empty() {
        let _ = shared.ready.wake();
    }
}

fn async_owner(shared: Weak<AsyncShared>, command: Arc<crate::wait::Wake>) {
    let result = (|| -> io::Result<()> {
        let descriptor = inotify::init(CreateFlags::NONBLOCK | CreateFlags::CLOEXEC)?;
        let mut owner = WatchOwner::default();
        loop {
            // Clear before sampling desired state; a newer request then leaves
            // a wake pending. Never hold this Arc or its mutex through I/O.
            command.clear()?;
            let Some(handle) = shared.upgrade() else {
                return Ok(());
            };
            let desired = handle.mailbox().desired.clone();
            let excluded = handle.excluded;
            drop(handle);
            let mut kernel = Inotify(descriptor.as_fd());
            let acks = owner.reconcile(&mut kernel, &desired, excluded);
            let mut changes = Vec::new();
            owner
                .state
                .dispatch(&mut kernel, read_all(descriptor.as_fd())?, &mut changes);
            let changes = owner.translate(bounded(changes));
            let Some(handle) = shared.upgrade() else {
                return Ok(());
            };
            publish_owner(&handle, &owner, acks, changes);
            drop(handle);
            crate::wait::first_ready(
                &[
                    (command.as_fd(), crate::wait::Interest::Readable),
                    (descriptor.as_fd(), crate::wait::Interest::Readable),
                ],
                &crate::wait::Forever,
            )?;
        }
    })();
    if let Err(error) = result {
        if let Some(shared) = shared.upgrade() {
            let mut mailbox = shared.mailbox();
            mailbox.stopped = true;
            publish_failure(&mut mailbox, error.to_string());
            let _ = shared.ready.wake();
        }
    }
}

/// Read one finite kernel buffer. Inotify reads contain only complete events;
/// decoding this buffer never asks the kernel to refill it.
fn read_all(descriptor: BorrowedFd<'_>) -> rustix::io::Result<Vec<Raw>> {
    read_once(|buffer| rustix::io::read(descriptor, buffer))
}

fn read_once(
    mut read: impl FnMut(&mut [u8]) -> rustix::io::Result<usize>,
) -> rustix::io::Result<Vec<Raw>> {
    let mut buffer = [0_u8; EVENT_BUFFER_BYTES];
    let length = match read(&mut buffer) {
        Ok(length) => length,
        Err(Errno::AGAIN | Errno::INTR) => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    decode_events(&buffer[..length])
}

fn decode_events(mut bytes: &[u8]) -> rustix::io::Result<Vec<Raw>> {
    let mut batch = Vec::new();
    while !bytes.is_empty() {
        let header = bytes.get(..16).ok_or(Errno::IO)?;
        let word = |offset| u32::from_ne_bytes(header[offset..offset + 4].try_into().unwrap());
        let length = usize::try_from(word(12)).map_err(|_| Errno::IO)?;
        let end = 16_usize.checked_add(length).ok_or(Errno::IO)?;
        let name = bytes.get(16..end).ok_or(Errno::IO)?;
        let name = &name[..name
            .iter()
            .position(|byte| *byte == 0)
            .unwrap_or(name.len())];
        batch.push(Raw {
            wd: i32::from_ne_bytes(header[..4].try_into().unwrap()),
            flags: ReadFlags::from_bits_retain(word(4)),
            cookie: word(8),
            name: (!name.is_empty()).then(|| OsStr::from_bytes(name).to_owned()),
        });
        bytes = &bytes[end..];
    }
    Ok(batch)
}

#[cfg(any(test, feature = "test-support"))]
pub mod testing {

    use std::io;
    use std::time::{Duration, Instant};

    use super::Watcher;

    /// Per-user fs.inotify.max_user_instances (~128) is shared across concurrent tests and desktop
    /// apps, so exhaustion is transient.
    pub const WATCHER_WAIT: Duration = Duration::from_secs(30);

    /// Whether one failure to make a watcher is the kind that goes away by
    /// itself: every instance is spoken for, for this user or the machine,
    /// and any holder exiting gives one back.
    #[must_use]
    pub fn all_in_use(error: &io::Error) -> bool {
        matches!(
            rustix::io::Errno::from_io_error(error),
            Some(rustix::io::Errno::MFILE | rustix::io::Errno::NFILE)
        )
    }

    /// Retries open until deadline while the inotify instance table is exhausted; returns
    /// non-transient errors immediately or the last exhaustion error once deadline passes.
    pub fn opened_within<T>(
        deadline: Instant,
        mut open: impl FnMut() -> io::Result<T>,
        mut now: impl FnMut() -> Instant,
        mut pause: impl FnMut(Duration),
    ) -> io::Result<T> {
        loop {
            match open() {
                Err(error) if all_in_use(&error) && now() < deadline => {
                    pause(Duration::from_millis(50));
                }
                answer => return answer,
            }
        }
    }

    /// Opens a test Watcher, waiting up to WATCHER_WAIT for a free inotify instance; panics if none
    /// becomes available so tests never silently pass unwatched.
    #[must_use]
    pub fn watcher() -> Watcher {
        #[allow(clippy::disallowed_methods)]
        // sleep: exempt an instance another process gives back announces
        // nothing to this one; only asking again finds it free
        let pause = std::thread::sleep;
        match opened_within(
            Instant::now() + WATCHER_WAIT,
            Watcher::new,
            Instant::now,
            pause,
        ) {
            Ok(watcher) => watcher,
            Err(error) if all_in_use(&error) => {
                let limit = std::fs::read_to_string("/proc/sys/fs/inotify/max_user_instances")
                    .map_or_else(|_| "all".to_owned(), |limit| limit.trim().to_owned());
                panic!(
                    "watcher prerequisite unavailable after {WATCHER_WAIT:?}: {error}; \
                     fs.inotify.max_user_instances={limit}"
                );
            }
            Err(error) => panic!("make a watcher: {error}"),
        }
    }

    #[must_use]
    pub fn next_changes(watcher: &Watcher) -> Vec<super::Change> {
        let deadline = Instant::now() + Duration::from_secs(10);
        let bound = || deadline.checked_duration_since(Instant::now());
        let changes = watcher.wait(&bound).expect("wait for changes");
        assert!(!changes.is_empty(), "no change was announced");
        changes
    }
}

#[cfg(test)]
mod tests;
