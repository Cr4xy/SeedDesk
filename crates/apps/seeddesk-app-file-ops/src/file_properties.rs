//! What a file, a link, a folder or several of them are, read without opening their contents. Names
//! and links keep their raw bytes, and nothing a link leads to is read or run.
//! Everything here can wait on a disk that does not answer, so it runs on a worker and stops when
//! the dialog that asked is gone.

use crate::deletion::Paths;
use seeddesk_app_file_listing::size_memory::SizeMemory;
use seeddesk_app_file_listing::sizes;
use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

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
    /// The account and group names this machine's own lists give the numbers.
    pub owner: Option<String>,
    pub group: Option<String>,
    /// What a link says and leads to.
    pub link: Option<Link>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    /// The exact target as stored, possibly relative or no UTF-8.
    pub target: Result<PathBuf, String>,
    /// Where that entry itself stands, for a window to go there.
    pub place: Option<PathBuf>,
    /// Facts about the target, or why there are none, as for a dangling link.
    pub metadata: Result<Metadata, String>,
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

/// The name `id` has in an account list such as `/etc/passwd`: `name:x:id:…`.
fn listed_name(list: &str, id: u32) -> Option<String> {
    list.lines().find_map(|line| {
        let mut columns = line.split(':');
        let name = columns.next()?;
        (columns.nth(1)?.parse() == Ok(id) && !name.is_empty()).then(|| name.to_owned())
    })
}

fn account_name(list: &str, id: u32) -> Option<String> {
    listed_name(&fs::read_to_string(list).ok()?, id)
}

/// Read one entry without opening its contents.
pub fn read(path: &Path) -> Properties {
    let metadata = fs::symlink_metadata(path)
        .map(facts)
        .map_err(|e| e.to_string());
    let known = metadata.as_ref().ok();
    let link = known
        .is_some_and(|data| data.kind == Kind::Symlink)
        .then(|| {
            let target = fs::read_link(path).map_err(|e| e.to_string());
            Link {
                place: target
                    .as_ref()
                    .ok()
                    .and_then(|target| place_of(&path.parent()?.join(target))),
                target,
                metadata: fs::metadata(path).map(facts).map_err(|e| e.to_string()),
            }
        });
    Properties {
        path: path.to_path_buf(),
        name: path.file_name().unwrap_or(path.as_os_str()).to_os_string(),
        owner: known.and_then(|data| account_name("/etc/passwd", data.uid)),
        group: known.and_then(|data| account_name("/etc/group", data.gid)),
        metadata,
        link,
    }
}

/// `path` without links or `..` on the way to its last name, which is kept as it is.
fn place_of(path: &Path) -> Option<PathBuf> {
    match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) => Some(fs::canonicalize(parent).ok()?.join(name)),
        _ => fs::canonicalize(path).ok(),
    }
}

/// What several entries are together, without what the folders among them hold.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Several {
    pub files: usize,
    pub folders: usize,
    pub others: usize,
    pub unreadable: usize,
    /// The folder every one of them stands in, when that is one.
    pub parent: Option<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Subject {
    One(Box<Properties>),
    Several(Several),
}

/// How much is in a folder, or in everything several entries are.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Total {
    pub bytes: u64,
    /// Files and folders counted.
    pub items: u64,
    pub done: bool,
    /// Whether all of it could be read. A floor when not.
    pub complete: bool,
    /// Whether part of it is what an earlier count found.
    pub remembered: bool,
}

/// What a running inspection has to say, under the identity it was asked with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Found {
    Read { inspection: u64, subject: Subject },
    Counted { inspection: u64, total: Total },
}

/// Held by the dialog that asked. Dropping it ends the inspection at its next entry.
#[derive(Debug)]
pub struct Interest(Arc<AtomicU64>);
impl Drop for Interest {
    fn drop(&mut self) {
        self.0.store(0, Ordering::Relaxed);
    }
}

#[derive(Clone, Debug)]
pub struct Inspect {
    pub inspection: u64,
    paths: Paths,
    /// Whether what folders hold is added up as well.
    count: bool,
    /// The running inspection's identity; another value ends it.
    current: Arc<AtomicU64>,
}
impl PartialEq for Inspect {
    fn eq(&self, other: &Self) -> bool {
        self.inspection == other.inspection
    }
}
impl Eq for Inspect {}

impl Inspect {
    pub fn new(inspection: u64, paths: Paths, count: bool) -> (Interest, Self) {
        assert_ne!(inspection, 0, "an inspection that can be told from none");
        let current = Arc::new(AtomicU64::new(inspection));
        (
            Interest(Arc::clone(&current)),
            Self {
                inspection,
                paths,
                count,
                current,
            },
        )
    }

    pub fn paths(&self) -> &[PathBuf] {
        self.paths.as_slice()
    }

    /// The answer when no worker could be started for it.
    pub fn unstarted(&self, reason: &str) -> Found {
        let subject = match self.paths() {
            [path] => Subject::One(Box::new(Properties {
                path: path.clone(),
                name: path.file_name().unwrap_or(path.as_os_str()).to_os_string(),
                metadata: Err(reason.to_owned()),
                owner: None,
                group: None,
                link: None,
            })),
            paths => Subject::Several(Several {
                unreadable: paths.len(),
                ..Several::default()
            }),
        };
        Found::Read {
            inspection: self.inspection,
            subject,
        }
    }

    pub fn run(self, send: &dyn Fn(Found) -> bool) {
        // A test neither reads nor teaches what this account's folders hold.
        #[cfg(any(test, feature = "test-support"))]
        self.run_with(send, &nothing_remembered());
        #[cfg(not(any(test, feature = "test-support")))]
        self.run_with(send, SizeMemory::global());
    }

    fn run_with(self, send: &dyn Fn(Found) -> bool, memory: &SizeMemory) {
        let inspection = self.inspection;
        let wanted = || self.current.load(Ordering::Relaxed) == inspection;
        let mut folders = Vec::new();
        let mut total = Total {
            complete: true,
            ..Total::default()
        };
        let subject = if let [path] = self.paths() {
            let read = read(path);
            if read
                .metadata
                .as_ref()
                .is_ok_and(|data| data.kind == Kind::Directory)
            {
                folders.push(path.clone());
            }
            Subject::One(Box::new(read))
        } else {
            let mut several = Several {
                parent: self
                    .paths()
                    .first()
                    .and_then(|path| path.parent())
                    .map(Path::to_owned),
                ..Several::default()
            };
            for path in self.paths() {
                if !wanted() {
                    return;
                }
                if path.parent() != several.parent.as_deref() {
                    several.parent = None;
                }
                let Ok(data) = fs::symlink_metadata(path) else {
                    several.unreadable += 1;
                    total.complete = false;
                    continue;
                };
                total.items += 1;
                if data.is_dir() {
                    several.folders += 1;
                    folders.push(path.clone());
                } else {
                    if data.is_file() {
                        several.files += 1;
                    } else {
                        several.others += 1;
                    }
                    total.bytes = total.bytes.saturating_add(data.len());
                }
            }
            Subject::Several(several)
        };
        let counted = self.count && (self.paths().len() != 1 || !folders.is_empty());
        if !wanted()
            || !send(Found::Read {
                inspection,
                subject,
            })
            || !counted
        {
            return;
        }
        let say = |total| send(Found::Counted { inspection, total });
        // What earlier counts found stands in for every folder until this one is through it.
        let mut before = memory.recall(&folders);
        if before.iter().any(Option::is_some) && !say(ahead(total, &before)) {
            return;
        }
        for (index, folder) in folders.iter().enumerate() {
            let known = before[index].take();
            let rest = &before[index + 1..];
            let measured = sizes::measure_remembering(
                folder,
                inspection,
                &self.current,
                &mut |now| {
                    // A count still below what is known would only shrink the number and let it
                    // grow back.
                    if known.as_ref().is_some_and(|known| known.bytes > now.bytes) {
                        return wanted();
                    }
                    say(ahead(
                        Total {
                            bytes: total.bytes.saturating_add(now.bytes),
                            items: total.items.saturating_add(now.items),
                            ..total
                        },
                        rest,
                    ))
                },
                memory,
            );
            match measured {
                Some(now) => {
                    total.bytes = total.bytes.saturating_add(now.bytes);
                    total.items = total.items.saturating_add(now.items);
                    total.complete &= now.complete;
                }
                None if !wanted() => return,
                // Gone since it was looked at, or unreadable as a whole.
                None => total.complete = false,
            }
        }
        total.done = true;
        say(total);
    }
}

#[cfg(any(test, feature = "test-support"))]
fn nothing_remembered() -> SizeMemory {
    use seeddesk_app_file_listing::size_memory::Places;
    SizeMemory::new(
        Places {
            home: None,
            cache: None,
            uid: 0,
        },
        Box::new(|| None),
        Box::new(|_| None),
        Box::new(|_| None),
        || 0,
    )
}

/// `total` and what is remembered of the folders still to be counted.
fn ahead(
    total: Total,
    rest: &[Option<seeddesk_app_file_listing::size_memory::Remembered>],
) -> Total {
    rest.iter().flatten().fold(total, |total, known| Total {
        bytes: total.bytes.saturating_add(known.bytes),
        items: total.items.saturating_add(known.items),
        remembered: true,
        ..total
    })
}

/// Another program's request to show the properties of some files.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    /// The asking program's request, unique even when it names the same files again. Cancelling
    /// and closing name exactly this one.
    pub lifetime: u64,
    pub paths: Vec<PathBuf>,
}

impl Request {
    pub fn valid(&self) -> bool {
        self.lifetime != 0
            && !self.paths.is_empty()
            && self.paths.len() <= seeddesk_ui::file_manager::MAX_PATHS
            && self.paths.iter().all(|path| {
                seeddesk_ui::file_manager::valid_path(path.as_os_str().as_encoded_bytes())
            })
    }
}

#[cfg(test)]
#[path = "file_properties_tests.rs"]
mod tests;
