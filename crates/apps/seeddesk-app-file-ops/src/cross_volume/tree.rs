use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::hash::{Hash, Hasher};
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};

use super::cancelled;
use crate::filesystem_scope::MountTable;
use rustix::fs::{
    open, openat, openat2, AtFlags, Mode, OFlags, ResolveFlags, StatxFlags, Timestamps,
};

#[derive(Clone, Debug)]
pub(super) struct Stamp {
    pub dev: u64,
    pub ino: u64,
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
    pub size: u64,
    pub links: u64,
    pub atime: (i64, i64),
    pub mtime: (i64, i64),
    pub ctime: (i64, i64),
}
impl Stamp {
    pub fn of(m: &fs::Metadata) -> Self {
        Self {
            dev: m.dev(),
            ino: m.ino(),
            mode: m.mode(),
            uid: m.uid(),
            gid: m.gid(),
            size: m.size(),
            links: m.nlink(),
            atime: (m.atime(), m.atime_nsec()),
            mtime: (m.mtime(), m.mtime_nsec()),
            ctime: (m.ctime(), m.ctime_nsec()),
        }
    }
    pub fn object(&self) -> (u64, u64) {
        (self.dev, self.ino)
    }
    pub fn regular(&self) -> bool {
        self.mode & 0o170000 == 0o100000
    }
    fn directory(&self) -> bool {
        self.mode & 0o170000 == 0o040000
    }
    fn link(&self) -> bool {
        self.mode & 0o170000 == 0o120000
    }
    fn kind(&self) -> u32 {
        self.mode & 0o170000
    }
    /// The same item, unchanged: reading it changes only its access time.
    fn stable(&self, other: &Self) -> bool {
        self.object() == other.object()
            && self.mode == other.mode
            && self.uid == other.uid
            && self.gid == other.gid
            && self.size == other.size
            && self.links == other.links
            && self.mtime == other.mtime
            && self.ctime == other.ctime
    }
    fn carried_by(&self, copy: &Self) -> bool {
        self.mode == copy.mode
            && self.uid == copy.uid
            && self.gid == copy.gid
            && self.mtime == copy.mtime
    }
}
pub(super) struct Node {
    pub relative: PathBuf,
    pub stamp: Stamp,
    pub attrs: Vec<(Vec<u8>, Vec<u8>)>,
    pub link: Option<Vec<u8>>,
}
impl Node {
    fn fold(&self, hasher: &mut impl Hasher) {
        self.relative.as_os_str().as_bytes().hash(hasher);
        (
            self.stamp.object(),
            self.stamp.mode,
            self.stamp.uid,
            self.stamp.gid,
            self.stamp.size,
            self.stamp.links,
            self.stamp.mtime,
            self.stamp.ctime,
        )
            .hash(hasher);
        self.link.hash(hasher);
    }
}

pub(super) struct Directory {
    pub file: File,
    pub logical: PathBuf,
    pub stamp: Stamp,
    pub mount: u64,
}
impl Directory {
    pub fn path(&self) -> PathBuf {
        anchor(&self.file)
    }
    pub fn open(path: &Path, table: &MountTable) -> Result<Self, String> {
        Self::open_optional(path, table)?.ok_or_else(|| {
            format!(
                "Could not open {}: the directory is missing.",
                path.display()
            )
        })
    }
    /// Missing is decided from the no-follow kernel observation, before an
    /// error becomes display text. Refused storage is never probed again.
    pub fn open_optional(path: &Path, table: &MountTable) -> Result<Option<Self>, String> {
        Self::resolve(path, table, false)
    }
    fn resolve(path: &Path, table: &MountTable, create: bool) -> Result<Option<Self>, String> {
        let logical = lexical(path)?;
        let mut point = PathBuf::from("/");
        local(table, &point)?;
        let mut file: File = openat2(
            rustix::fs::CWD,
            "/",
            OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
            ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_MAGICLINKS,
        )
        .map_err(err)?
        .into();
        check_fd_mount(table, &point, &file, None)?;
        for component in logical.components().skip(1) {
            let Component::Normal(name) = component else {
                return Err("Choose an ordinary absolute directory without '..'.".into());
            };
            point.push(name);
            local(table, &point)?;
            file = match openat2(&file, name, OFlags::PATH|OFlags::DIRECTORY|OFlags::NOFOLLOW|OFlags::CLOEXEC, Mode::empty(), ResolveFlags::BENEATH|ResolveFlags::NO_SYMLINKS|ResolveFlags::NO_MAGICLINKS) {
                Ok(next) => next.into(),
                Err(rustix::io::Errno::NOENT) if create => {
                    // Mutation addresses only the admitted held parent.
                    check_fd_mount(table, point.parent().expect("parent"), &file, None)?;
                    rustix::fs::mkdirat(&file, name, Mode::from_raw_mode(0o700)).map_err(err)?;
                    let next: File = openat2(&file, name, OFlags::PATH|OFlags::DIRECTORY|OFlags::NOFOLLOW|OFlags::CLOEXEC, Mode::empty(), safe_resolve()).map_err(err)?.into();
                    check_fd_mount(table, &point, &next, None)?;
                    directory_reader(&file)?.sync_all().map_err(err)?;
                    next
                }
                Err(rustix::io::Errno::NOENT) => return Ok(None),
                Err(e) => return Err(format!("Could not safely open {}: {e}. Symlinked directories need an explicit Copy instead.", point.display())),
            };
            check_fd_mount(table, &point, &file, None)?;
        }
        let file = directory_reader(&file)?;
        check_fd_mount(table, &logical, &file, None)?;
        let mount = local(table, &logical)?;
        let stamp = Stamp::of(&file.metadata().map_err(err)?);
        Ok(Some(Self {
            file,
            logical,
            stamp,
            mount,
        }))
    }
}
pub(super) struct Source {
    pub parent: Directory,
    pub name: OsString,
    pub logical: PathBuf,
    pub stamp: Stamp,
    pub mount: u64,
    _held: File,
}
impl Source {
    pub fn open(path: &Path, table: &MountTable) -> Result<Self, String> {
        let logical = lexical(path)?;
        let name = logical
            .file_name()
            .ok_or("The filesystem root cannot be moved.")?
            .to_owned();
        let parent = Directory::open(logical.parent().ok_or("No original parent.")?, table)?;
        if table
            .mount_for(&logical)
            .is_some_and(|m| m.point == logical)
        {
            return Err(
                "A mounted volume itself cannot be moved. Copy selected files instead.".into(),
            );
        }
        local(table, &logical)?;
        let held: File = openat2(
            &parent.file,
            &name,
            OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
            safe_resolve(),
        )
        .map_err(err)?
        .into();
        let mount = check_fd_mount(table, &logical, &held, Some(parent.mount))?;
        let stamp = Stamp::of(&held.metadata().map_err(err)?);
        Ok(Self {
            parent,
            name,
            logical,
            stamp,
            mount,
            _held: held,
        })
    }
    pub fn path(&self) -> PathBuf {
        self.parent.path().join(&self.name)
    }
    pub fn file(&self) -> &File {
        &self._held
    }
}
pub(super) fn anchor(file: &File) -> PathBuf {
    // descriptor-path: in-process every caller reads, lists or changes this process's own held
    // inode through it
    PathBuf::from(format!("/proc/self/fd/{}", file.as_raw_fd()))
}
fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}
pub(super) fn lexical(path: &Path) -> Result<PathBuf, String> {
    let absolute = if path.is_absolute() {
        path.to_owned()
    } else {
        std::env::current_dir().map_err(err)?.join(path)
    };
    if absolute
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        return Err("Choose a path without '..' before moving between filesystems.".into());
    }
    Ok(absolute.components().collect())
}
fn local(table: &MountTable, path: &Path) -> Result<u64, String> {
    let mount = table
        .mount_for(path)
        .ok_or("Could not identify this filesystem; the original was kept.")?;
    if !mount.local_files() {
        return Err(format!("{} is not supported local storage. Use Copy and decide separately how to remove the original.",path.display()));
    }
    Ok(mount.id)
}
fn safe_resolve() -> ResolveFlags {
    ResolveFlags::BENEATH
        | ResolveFlags::NO_XDEV
        | ResolveFlags::NO_SYMLINKS
        | ResolveFlags::NO_MAGICLINKS
}
fn directory_reader(file: &File) -> Result<File, String> {
    openat2(
        file,
        ".",
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
        safe_resolve(),
    )
    .map(File::from)
    .map_err(err)
}
pub(super) fn admit_mount(
    table: &MountTable,
    logical: &Path,
    observed: Option<u64>,
    root: Option<u64>,
) -> Result<u64, String> {
    let expected = local(table, logical)?;
    if root.is_some_and(|id| id != expected) {
        return Err(format!("{} contains another mounted filesystem. Copy its files separately; the original was kept.",logical.display()));
    }
    if observed != Some(expected) {
        return Err(format!(
            "The mounted storage at {} changed or could not be confirmed. The original was kept.",
            logical.display()
        ));
    }
    Ok(expected)
}
fn check_fd_mount(
    table: &MountTable,
    logical: &Path,
    file: &File,
    root: Option<u64>,
) -> Result<u64, String> {
    let actual =
        rustix::fs::statx(file, "", AtFlags::EMPTY_PATH, StatxFlags::MNT_ID).map_err(err)?;
    admit_mount(
        table,
        logical,
        (actual.stx_mask & StatxFlags::MNT_ID.bits() != 0).then_some(actual.stx_mnt_id),
        root,
    )
}
pub(super) fn check_directory(directory: &Directory) -> Result<(), String> {
    let table = MountTable::read()?;
    let current = Directory::open(&directory.logical, &table)?;
    if current.stamp.object() != directory.stamp.object() || current.mount != directory.mount {
        return Err("The destination directory changed. The original was kept.".into());
    }
    Ok(())
}
pub(super) fn check_alias(source: &Source, into: &Directory) -> Result<(), String> {
    if !source.stamp.directory() {
        return Ok(());
    }
    if into.logical.starts_with(&source.logical) {
        return Err("A directory cannot be moved into itself.".into());
    }
    // Check held ancestor identities too: bind aliases need not share text.
    let mut current: File = into.file.try_clone().map_err(err)?;
    loop {
        let identity = Stamp::of(&current.metadata().map_err(err)?).object();
        if identity == source.stamp.object() {
            return Err("The destination is inside the source through a mounted alias.".into());
        }
        let parent: File = openat(
            &current,
            "..",
            OFlags::PATH | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(err)?
        .into();
        if Stamp::of(&parent.metadata().map_err(err)?).object() == identity {
            break;
        }
        current = parent;
    }
    Ok(())
}
pub(super) fn check_trash_storage(source: &Source, table: &MountTable) -> Result<(), String> {
    let data = crate::homes::Home::Data
        .of_session()
        .ok_or("The session has no Trash storage.")?;
    let volume = &table
        .mount_for(&source.logical)
        .ok_or("Could not identify source-volume Trash storage.")?
        .point;
    let uid = rustix::process::geteuid().as_raw().to_string();
    let shared = volume.join(".Trash");
    let roots = [
        data.join("Trash"),
        shared.join(&uid),
        volume.join(format!(".Trash-{uid}")),
    ];
    // Admit all prospective Trash directories upfront so a nested mount cannot trigger remote I/O
    // during open.
    for path in [data.as_path(), volume.as_path(), shared.as_path()] {
        local(table, path)?;
        Directory::open_optional(path, table)?;
    }
    for root in roots {
        for path in [root.clone(), root.join("files"), root.join("info")] {
            local(table, &path)?;
            Directory::open_optional(&path, table)?;
        }
    }
    Ok(())
}

/// Open every parent component without following a link. The last component
/// stays a link identity; all operations address its held parent.
struct Located {
    _parent: File,
    entry: File,
    path: PathBuf,
}
fn parent_for(path: &Path) -> Result<(File, OsString), String> {
    let name = path.file_name().ok_or("No anchored entry name")?.to_owned();
    let parent = path.parent().ok_or("No anchored parent")?;
    let mut parts = parent.components();
    if parts.next() != Some(Component::RootDir)
        || parts.next() != Some(Component::Normal(OsStr::new("proc")))
        || parts.next() != Some(Component::Normal(OsStr::new("self")))
        || parts.next() != Some(Component::Normal(OsStr::new("fd")))
    {
        return Err("An operation path lost its held parent.".into());
    }
    let Some(Component::Normal(number)) = parts.next() else {
        return Err("No held descriptor".into());
    };
    if !number.as_bytes().iter().all(u8::is_ascii_digit) {
        return Err("Invalid held descriptor".into());
    }
    // This trusted magic link names a descriptor still held by the operation.
    // Every component below it uses NO_XDEV and NO_SYMLINKS.
    let mut file: File = open(
        // descriptor-path: in-process this process reopens a directory it still holds
        PathBuf::from("/proc/self/fd").join(number),
        OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(err)?
    .into();
    for part in parts {
        let Component::Normal(name) = part else {
            return Err("Invalid anchored parent component".into());
        };
        file = openat2(
            &file,
            name,
            OFlags::PATH | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
            safe_resolve(),
        )
        .map_err(err)?
        .into();
    }
    Ok((file, name))
}
fn locate(root: &Path, relative: &Path) -> Result<Located, String> {
    let (mut held, name) = parent_for(root)?;
    let combined = PathBuf::from(name).join(relative);
    let mut components = combined.components().peekable();
    while let Some(component) = components.next() {
        let Component::Normal(name) = component else {
            return Err("Invalid relative tree name.".into());
        };
        if components.peek().is_none() {
            let entry = openat2(
                &held,
                name,
                OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
                safe_resolve(),
            )
            .map_err(err)?
            .into();
            return Ok(Located {
                path: anchor(&held).join(name),
                _parent: held,
                entry,
            });
        }
        held = openat2(
            &held,
            name,
            OFlags::PATH | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
            safe_resolve(),
        )
        .map_err(err)?
        .into();
    }
    Err("No tree name.".into())
}
type XattrList = Vec<(Vec<u8>, Vec<u8>)>;

fn attrs_fd(file: &File) -> Result<XattrList, String> {
    let path = anchor(file);
    let count = match rustix::fs::listxattr_query(&path) {
        Ok(n) => n,
        Err(rustix::io::Errno::OPNOTSUPP) => return Ok(Vec::new()),
        Err(e) => return Err(err(e)),
    };
    let mut names = Vec::new();
    names.try_reserve_exact(count).map_err(err)?;
    names.resize(count, 0);
    let size = match rustix::fs::listxattr(&path, names.as_mut_slice()) {
        Ok(size) => size,
        Err(rustix::io::Errno::OPNOTSUPP) => return Ok(Vec::new()),
        Err(e) => return Err(format!("Could not read file attributes: {e}")),
    };
    names.truncate(size);
    let mut out = Vec::new();
    for name in names.split(|b| *b == 0).filter(|n| !n.is_empty()) {
        let size = rustix::fs::getxattr_query(&path, OsStr::from_bytes(name)).map_err(err)?;
        let mut value = Vec::new();
        value.try_reserve_exact(size).map_err(err)?;
        value.resize(size, 0);
        let count = rustix::fs::getxattr(&path, OsStr::from_bytes(name), value.as_mut_slice())
            .map_err(err)?;
        value.truncate(count);
        out.push((name.to_vec(), value));
    }
    out.sort();
    Ok(out)
}
fn node(path: &Path, relative: PathBuf) -> Result<Node, String> {
    let located = locate(path, Path::new(""))?;
    let m = located.entry.metadata().map_err(err)?;
    let stamp = Stamp::of(&m);
    if !(stamp.regular() || stamp.directory() || stamp.link()) {
        return Err(
            "Only regular files, folders, and symbolic links can be moved between filesystems."
                .into(),
        );
    }
    let link = if stamp.link() {
        Some(
            rustix::fs::readlinkat(&located.entry, "", Vec::new())
                .map_err(err)?
                .into_bytes(),
        )
    } else {
        None
    };
    let attrs = attrs_fd(&located.entry)?;
    let after = Stamp::of(&located.entry.metadata().map_err(err)?);
    if !stamp.stable(&after) {
        return Err("The source changed while being inspected.".into());
    }
    Ok(Node {
        relative,
        stamp,
        attrs,
        link,
    })
}

enum Visit<'a> {
    Enter(&'a Located, &'a Node),
    Leave(&'a Node),
}
type Visitor<'a> = dyn FnMut(Visit<'_>, &mut dyn FnMut(u64) -> bool) -> Result<(), String> + 'a;

/// Depth-first, no-follow walk on the original's local filesystem holding only the active folder fd
/// chain; nested mounts, self-containing dirs, or concurrent dir changes abort it. Unchanged trees
/// yield a deterministic fingerprint.
fn walk(
    source: &Source,
    table: &MountTable,
    progress: &mut dyn FnMut(u64) -> bool,
    visit: &mut Visitor<'_>,
) -> Result<u64, String> {
    struct Frame {
        directory: File,
        children: fs::ReadDir,
        node: Node,
    }
    let mut fingerprint = std::collections::hash_map::DefaultHasher::new();
    let mut frames: Vec<Frame> = Vec::new();
    let mut active = HashSet::new();
    let mut next = Some(PathBuf::new());
    loop {
        if let Some(relative) = next.take() {
            cancelled(progress)?;
            // Classify each logical ancestor before opening its path.
            for ancestor in relative.ancestors() {
                local(table, &source.logical.join(ancestor))?;
            }
            let input = locate(&source.path(), &relative)?;
            check_fd_mount(
                table,
                &source.logical.join(&relative),
                &input.entry,
                Some(source.mount),
            )?;
            let n = node(&input.path, relative)?;
            if n.relative.as_os_str().is_empty() && !source.stamp.stable(&n.stamp) {
                return Err("The source was replaced or changed.".into());
            }
            n.fold(&mut fingerprint);
            visit(Visit::Enter(&input, &n), progress)?;
            if n.stamp.directory() {
                if !active.insert(n.stamp.object()) {
                    return Err("The directory contains a mounted alias or cycle.".into());
                }
                let directory = directory_reader(&input.entry)?;
                if !n
                    .stamp
                    .stable(&Stamp::of(&directory.metadata().map_err(err)?))
                {
                    return Err("The source directory was replaced while copying.".into());
                }
                let children = fs::read_dir(anchor(&directory)).map_err(err)?;
                frames.try_reserve(1).map_err(err)?;
                frames.push(Frame {
                    directory,
                    children,
                    node: n,
                });
            }
        }
        loop {
            let Some(frame) = frames.last_mut() else {
                return Ok(fingerprint.finish());
            };
            cancelled(progress)?;
            if let Some(entry) = frame.children.next() {
                next = Some(frame.node.relative.join(entry.map_err(err)?.file_name()));
                break;
            }
            let frame = frames.pop().expect("active frame");
            if !frame
                .node
                .stamp
                .stable(&Stamp::of(&frame.directory.metadata().map_err(err)?))
            {
                return Err("The source directory changed during copying.".into());
            }
            visit(Visit::Leave(&frame.node), progress)?;
            active.remove(&frame.node.stamp.object());
        }
    }
}

/// Where `relative` is below `root`. Joining an empty path adds a trailing
/// separator, so the root itself keeps its exact name.
fn below(root: &Path, relative: &Path) -> PathBuf {
    if relative.as_os_str().is_empty() {
        root.to_owned()
    } else {
        root.join(relative)
    }
}

pub(super) fn size(
    source: &Source,
    table: &MountTable,
    progress: &mut dyn FnMut(u64) -> bool,
) -> Result<u64, String> {
    let mut total = 0u64;
    walk(source, table, progress, &mut |visit, _| {
        if let Visit::Enter(_, n) = visit {
            if n.stamp.regular() {
                total = total.saturating_add(n.stamp.size);
            }
        }
        Ok(())
    })?;
    Ok(total)
}

pub(super) struct Copied {
    pub kept: bool,
    pub digest: u64,
    /// Whether a file of the original has other names, which the copy
    /// cannot share.
    pub hard_links: bool,
}

/// Copy the original to `payload`, every file and folder owner-only until
/// it is complete, flushed, and given its original's metadata as far as the
/// destination keeps it.
pub(super) fn copy(
    source: &Source,
    payload: &Path,
    table: &MountTable,
    progress: &mut dyn FnMut(u64) -> bool,
) -> Result<Copied, String> {
    let mut kept = true;
    let mut hard_links = false;
    let mut buffer = vec![0; 64 * 1024];
    let digest = walk(
        source,
        table,
        progress,
        &mut |visit, progress| match visit {
            Visit::Leave(n) => apply(&below(payload, &n.relative), n, &mut kept),
            Visit::Enter(_, n) if n.stamp.directory() => {
                let (parent, name) = parent_for(&below(payload, &n.relative))?;
                rustix::fs::mkdirat(&parent, &name, Mode::from_raw_mode(0o700)).map_err(err)
            }
            Visit::Enter(input, n) => {
                hard_links |= n.stamp.links > 1;
                let output = below(payload, &n.relative);
                let (parent, name) = parent_for(&output)?;
                if let Some(target) = &n.link {
                    rustix::fs::symlinkat(OsStr::from_bytes(target), &parent, &name)
                        .map_err(err)?;
                } else {
                    let mut input = readable(&input.path)?;
                    if !n.stamp.stable(&Stamp::of(&input.metadata().map_err(err)?)) {
                        return Err("The source changed before reading.".into());
                    }
                    let mut written: File = openat2(
                        &parent,
                        &name,
                        OFlags::WRONLY
                            | OFlags::CREATE
                            | OFlags::EXCL
                            | OFlags::NOFOLLOW
                            | OFlags::CLOEXEC,
                        Mode::from_raw_mode(0o600),
                        safe_resolve(),
                    )
                    .map_err(err)?
                    .into();
                    loop {
                        let count = input.read(&mut buffer).map_err(err)?;
                        if count == 0 {
                            break;
                        }
                        written.write_all(&buffer[..count]).map_err(write_error)?;
                        if !progress(count as u64) {
                            return Err("Cancelled; the original was kept.".into());
                        }
                    }
                    if !n.stamp.stable(&Stamp::of(&input.metadata().map_err(err)?)) {
                        return Err("The source changed while being read.".into());
                    }
                }
                apply(&output, n, &mut kept)
            }
        },
    )?;
    Ok(Copied {
        kept,
        digest,
        hard_links,
    })
}

fn write_error(error: std::io::Error) -> String {
    if error.raw_os_error() == Some(rustix::io::Errno::NOSPC.raw_os_error()) {
        crate::space_reserve::not_enough_space().text
    } else {
        err(error)
    }
}

/// Compare the flushed copy at `payload` with the original once: kinds, link
/// targets, folder entries and every file's bytes. The original must still
/// have the fingerprint it was copied with.
pub(super) fn verify(
    source: &Source,
    payload: &Path,
    table: &MountTable,
    digest: u64,
    progress: &mut dyn FnMut(u64) -> bool,
) -> Result<(), String> {
    let mut left = vec![0; 64 * 1024];
    let mut right = vec![0; 64 * 1024];
    let unverified = || "The copy could not be verified.".to_owned();
    let found = walk(source, table, progress, &mut |visit, progress| {
        let Visit::Enter(input, n) = visit else {
            return Ok(());
        };
        let copy = locate(&below(payload, &n.relative), Path::new(""))?;
        let made = node(&copy.path, n.relative.clone())?;
        if made.stamp.kind() != n.stamp.kind() || made.link != n.link {
            return Err(unverified());
        }
        if n.stamp.directory() && child_count(&input.path)? != child_count(&copy.path)? {
            return Err(unverified());
        }
        if n.stamp.regular() {
            let mut original = readable(&input.path)?;
            let mut copied = readable(&copy.path)?;
            loop {
                let size = read_chunk(&mut original, &mut left)?;
                let other = read_chunk(&mut copied, &mut right)?;
                if size != other || left[..size] != right[..other] {
                    return Err("The copy's bytes do not match the original.".into());
                }
                if size == 0 {
                    break;
                }
                cancelled(progress)?;
            }
        }
        Ok(())
    })?;
    if found != digest {
        return Err("The original changed while it was being copied.".into());
    }
    Ok(())
}

/// The last look before Trash: the original is still where it was, on the
/// same storage, with the fingerprint it was copied and verified with.
pub(super) fn check_unchanged(
    source: &Source,
    table: &MountTable,
    digest: u64,
) -> Result<(), String> {
    let current = Source::open(&source.logical, &MountTable::read()?)?;
    if current.mount != source.mount
        || current.parent.stamp.object() != source.parent.stamp.object()
        || current.stamp.object() != source.stamp.object()
    {
        return Err("The original's storage or folder changed.".into());
    }
    if walk(source, table, &mut |_| true, &mut |_, _| Ok(()))? != digest {
        return Err("The original changed after it was copied.".into());
    }
    Ok(())
}
pub(super) fn readable(path: &Path) -> Result<File, String> {
    let located = locate(path, Path::new(""))?;
    let before = located.entry.metadata().map_err(err)?;
    if !before.is_file() {
        return Err("A file was replaced by another kind of item.".into());
    }
    let name = path.file_name().ok_or("No file name")?;
    let flags = OFlags::RDONLY | OFlags::NONBLOCK | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let fd = match openat2(
        &located._parent,
        name,
        flags | OFlags::NOATIME,
        Mode::empty(),
        safe_resolve(),
    ) {
        Ok(fd) => fd,
        Err(rustix::io::Errno::PERM) => {
            openat2(&located._parent, name, flags, Mode::empty(), safe_resolve()).map_err(err)?
        }
        Err(e) => return Err(err(e)),
    };
    let file: File = fd.into();
    let after = file.metadata().map_err(err)?;
    if !after.is_file() || (before.dev(), before.ino()) != (after.dev(), after.ino()) {
        return Err("A file was replaced by another kind of item.".into());
    }
    Ok(file)
}
/// The extended attributes a person put on a file. Security labels and
/// other system namespaces belong to the filesystem holding the file.
fn personal(attrs: &XattrList) -> impl Iterator<Item = &(Vec<u8>, Vec<u8>)> {
    attrs.iter().filter(|(name, _)| name.starts_with(b"user."))
}

/// FAT/exFAT/NTFS ignore owner/mode/xattrs and round times; record mismatches in kept without
/// failing.
fn apply(path: &Path, node: &Node, kept: &mut bool) -> Result<(), String> {
    let located = locate(path, Path::new(""))?;
    let actual = Stamp::of(&located.entry.metadata().map_err(err)?);
    if actual.mode & 0o170000 != node.stamp.mode & 0o170000 {
        return Err("The private copy was replaced; the original was kept.".into());
    }
    let held: Option<File> = if node.stamp.link() {
        None
    } else {
        Some(if node.stamp.directory() {
            directory_reader(&located.entry)?
        } else {
            readable(path)?
        })
    };
    // Each change is asked for once; what the copy shows afterwards is what
    // counts, so a refusal is not an answer of its own.
    if actual.uid != node.stamp.uid || actual.gid != node.stamp.gid {
        let owner = Some(rustix::process::Uid::from_raw(node.stamp.uid));
        let group = Some(rustix::process::Gid::from_raw(node.stamp.gid));
        let _ = if let Some(file) = &held {
            rustix::fs::fchown(file, owner, group)
        } else {
            rustix::fs::chownat(
                &located.entry,
                "",
                owner,
                group,
                AtFlags::EMPTY_PATH | AtFlags::SYMLINK_NOFOLLOW,
            )
        };
    }
    if let Some(file) = &held {
        let _ = file.set_permissions(fs::Permissions::from_mode(node.stamp.mode & 0o7777));
    }
    // A held descriptor protects regular-file/directory metadata updates from
    // replacement. Links use the non-following variants for their own inode.
    for (name, _) in attrs_fd(&located.entry).unwrap_or_default() {
        if !node.attrs.iter().any(|(key, _)| *key == name) {
            let _ = if let Some(file) = &held {
                rustix::fs::fremovexattr(file, OsStr::from_bytes(&name))
            } else {
                rustix::fs::removexattr(anchor(&located.entry), OsStr::from_bytes(&name))
            };
        }
    }
    for (name, value) in &node.attrs {
        let _ = if let Some(file) = &held {
            rustix::fs::fsetxattr(
                file,
                OsStr::from_bytes(name),
                value,
                rustix::fs::XattrFlags::empty(),
            )
        } else {
            rustix::fs::setxattr(
                anchor(&located.entry),
                OsStr::from_bytes(name),
                value,
                rustix::fs::XattrFlags::empty(),
            )
        };
    }
    let _ = set_times(&located.entry, held.as_ref(), &node.stamp);
    let current = Stamp::of(&located.entry.metadata().map_err(err)?);
    let attrs = attrs_fd(&located.entry).unwrap_or_default();
    if !node.stamp.carried_by(&current) || !personal(&node.attrs).eq(personal(&attrs)) {
        *kept = false;
    }
    if !node.stamp.link() {
        let held = held.as_ref().ok_or("No held copy")?;
        held.sync_all().map_err(|e| {
            format!("The filesystem could not confirm the copy: {e}. The original was kept.")
        })?;
    }
    Ok(())
}

fn set_times(entry: &File, held: Option<&File>, stamp: &Stamp) -> rustix::io::Result<()> {
    let times = Timestamps {
        last_access: rustix::fs::Timespec {
            tv_sec: stamp.atime.0,
            tv_nsec: stamp.atime.1,
        },
        last_modification: rustix::fs::Timespec {
            tv_sec: stamp.mtime.0,
            tv_nsec: stamp.mtime.1,
        },
    };
    match held {
        Some(file) => rustix::fs::futimens(file, &times),
        None => rustix::fs::utimensat(
            entry,
            "",
            &times,
            AtFlags::EMPTY_PATH | AtFlags::SYMLINK_NOFOLLOW,
        ),
    }
}
fn read_chunk(reader: &mut File, bytes: &mut [u8]) -> Result<usize, String> {
    let mut filled = 0;
    while filled < bytes.len() {
        match reader.read(&mut bytes[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(err(e)),
        }
    }
    Ok(filled)
}

fn child_count(path: &Path) -> Result<u64, String> {
    let located = locate(path, Path::new(""))?;
    let held = directory_reader(&located.entry)?;
    let mut count = 0u64;
    for child in fs::read_dir(anchor(&held)).map_err(err)? {
        child.map_err(err)?;
        count = count
            .checked_add(1)
            .ok_or("The directory entry count overflowed.")?;
    }
    Ok(count)
}

/// Undo for a verified transfer, from the descriptors the operation already
/// holds: the original (now in Trash) and the folder it came from. Undo
/// compares only that the original is still the same item, whatever its size.
pub(super) fn undo_record(
    source: &Source,
    item: &crate::trash::Item,
    destination: &Path,
) -> Result<crate::recovery::Record, String> {
    let snapshot = crate::recovery::Snapshot::held(source._held.try_clone().map_err(err)?)?;
    crate::recovery::Record::from_verified_trash(
        source.logical.clone(),
        source.parent.file.try_clone().map_err(err)?,
        snapshot,
        item.clone(),
        destination.to_owned(),
    )
}

/// Make the stage 0700 where supported; FAT, exFAT, and NTFS ignore chmod and enforce mount-wide
/// permissions, so errors are ignored as in Copy.
pub(super) fn restrict_stage(file: &File) {
    let _ = file.set_permissions(fs::Permissions::from_mode(0o700));
}
