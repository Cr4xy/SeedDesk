//! Bounded evidence that one live process can see exact read-only data objects.
//! This is unprivileged helper I/O, not caller authentication, a permission grant,
//! consumer acknowledgement or a data lease. The generation must separately bind
//! the reference to its operation; the session data owner retains the files.

use anyhow::{ensure, Result};
use seeddesk_core::{
    digest,
    process_facts::{self, ProcessReference},
};
use serde::{Deserialize, Serialize};
use std::{
    ffi::CString,
    fs::{self, File},
    io::Read,
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{
            ffi::OsStrExt,
            fs::{FileExt, MetadataExt, OpenOptionsExt},
        },
    },
    path::{Path, PathBuf},
};

// One admission matches the existing D-Bus descriptor envelope, not file size.
pub const MAX_FILES: usize = 16;
const MAX_PATH_BYTES: usize = 4096;
const MAX_MANIFEST_BYTES: usize = MAX_FILES * (6 * MAX_PATH_BYTES + 512) + 256;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Stamp {
    device: u64,
    inode: u64,
    bytes: u64,
    mode: u32,
    uid: u32,
    gid: u32,
    modified: (i64, i64),
    changed: (i64, i64),
}
impl Stamp {
    fn of(file: &File) -> Result<Self> {
        let m = file.metadata()?;
        ensure!(
            m.is_file() && m.nlink() != 0 && m.mode() & 0o7777 == 0o400,
            "application data is not a named read-only regular file"
        );
        Ok(Self {
            device: m.dev(),
            inode: m.ino(),
            bytes: m.len(),
            mode: m.mode(),
            uid: m.uid(),
            gid: m.gid(),
            modified: (m.mtime(), m.mtime_nsec()),
            changed: (m.ctime(), m.ctime_nsec()),
        })
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    path: Vec<u8>,
    object: Stamp,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    version: u32,
    files: Vec<Entry>,
}

impl Manifest {
    /// Ordered byte paths and physical byte accounting from the exact staged
    /// objects. Reading this metadata grants neither access nor lifetime.
    pub fn paths(&self) -> Vec<PathBuf> {
        use std::os::unix::ffi::OsStringExt;
        self.files
            .iter()
            .map(|entry| std::ffi::OsString::from_vec(entry.path.clone()).into())
            .collect()
    }

    pub fn bytes(&self) -> Result<u64> {
        self.validate()?;
        self.files.iter().try_fold(0u64, |total, entry| {
            total
                .checked_add(entry.object.bytes)
                .ok_or_else(|| anyhow::anyhow!("application data byte accounting overflow"))
        })
    }

    /// Capture already staged and pinned objects, never an application-supplied
    /// list of host paths. Nothing here copies or reads attachment content.
    pub fn capture(paths: &[PathBuf], files: &[File]) -> Result<Self> {
        ensure!(
            !paths.is_empty() && paths.len() <= MAX_FILES && paths.len() == files.len(),
            "invalid application data object count"
        );
        let root = process_root(std::process::id())?;
        let entries = paths
            .iter()
            .zip(files)
            .map(|(path, file)| {
                let path = path.as_os_str().as_bytes().to_vec();
                let object = Stamp::of(file)?;
                ensure!(
                    Stamp::of(&open_beneath(&root, &path)?)? == object,
                    "application data pathname changed"
                );
                Ok(Entry { path, object })
            })
            .collect::<Result<Vec<_>>>()?;
        let result = Self {
            version: 1,
            files: entries,
        };
        result.validate()?;
        Ok(result)
    }

    fn validate(&self) -> Result<()> {
        ensure!(
            self.version == 1
                && !self.files.is_empty()
                && self.files.len() <= MAX_FILES
                && self.files.iter().all(|entry| valid_path(&entry.path)
                    && entry.object.mode & libc::S_IFMT == libc::S_IFREG
                    && entry.object.mode & 0o7777 == 0o400),
            "invalid application data manifest"
        );
        Ok(())
    }

    pub fn encode(&self) -> Result<Vec<u8>> {
        self.validate()?;
        let bytes = serde_json::to_vec(self)
            .map_err(|_| anyhow::anyhow!("invalid application data manifest"))?;
        ensure!(
            bytes.len() <= MAX_MANIFEST_BYTES,
            "application data manifest is too large"
        );
        Ok(bytes)
    }

    fn decode(bytes: &[u8]) -> Result<Self> {
        ensure!(
            !bytes.is_empty() && bytes.len() <= MAX_MANIFEST_BYTES,
            "invalid application data manifest size"
        );
        let result: Self = serde_json::from_slice(bytes)
            .map_err(|_| anyhow::anyhow!("invalid application data manifest"))?;
        result.validate()?;
        Ok(result)
    }
}

/// A fixed manifest object and its complete content digest. Equality checks
/// evidence, never authority. No user field or file content is stored here.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reference {
    path: Vec<u8>,
    object: Stamp,
    digest: [u8; 32],
}

impl Reference {
    pub fn manifest_digest(&self) -> [u8; 32] {
        self.digest
    }

    pub fn seal(path: &Path, file: &File) -> Result<Self> {
        let path = path.as_os_str().as_bytes().to_vec();
        let object = Stamp::of(file)?;
        let bytes = read_manifest(file, &object)?;
        Manifest::decode(&bytes)?;
        ensure!(
            Stamp::of(&open_beneath(&process_root(std::process::id())?, &path)?)? == object,
            "application data manifest pathname changed"
        );
        Ok(Self {
            path,
            object,
            digest: digest::sha256(&bytes),
        })
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(
            valid_path(&self.path)
                && self.object.bytes <= MAX_MANIFEST_BYTES as u64
                && self.object.mode & libc::S_IFMT == libc::S_IFREG
                && self.object.mode & 0o7777 == 0o400,
            "invalid application data reference"
        );
        Ok(())
    }
}

fn valid_path(path: &[u8]) -> bool {
    path.len() > 1
        && path.len() <= MAX_PATH_BYTES
        && path[0] == b'/'
        && !path.contains(&0)
        && path[1..]
            .split(|byte| *byte == b'/')
            .all(|part| !part.is_empty() && part != b"." && part != b"..")
}

fn process_root(pid: u32) -> Result<File> {
    Ok(File::options()
        .read(true)
        .custom_flags(libc::O_PATH | libc::O_CLOEXEC | libc::O_DIRECTORY)
        .open(format!("/proc/{pid}/root"))?)
}

fn open_beneath(root: &File, path: &[u8]) -> Result<File> {
    ensure!(valid_path(path), "invalid application data pathname");
    let mut parent = root.try_clone()?;
    let mut parts = path[1..].split(|byte| *byte == b'/').peekable();
    while let Some(part) = parts.next() {
        let name =
            CString::new(part).map_err(|_| anyhow::anyhow!("invalid application data pathname"))?;
        let flags = if parts.peek().is_some() {
            libc::O_PATH | libc::O_DIRECTORY
        } else {
            libc::O_RDONLY
        };
        // SAFETY: the retained parent and terminated single component remain
        // owned. Intermediate directories and the final leaf never follow links.
        let fd = unsafe {
            libc::openat(
                parent.as_raw_fd(),
                name.as_ptr(),
                flags | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK,
            )
        };
        ensure!(fd >= 0, "application data object is inaccessible");
        // SAFETY: this newly opened descriptor has one owner.
        parent = unsafe { File::from_raw_fd(fd) };
    }
    Ok(parent)
}

fn read_manifest(file: &File, expected: &Stamp) -> Result<Vec<u8>> {
    ensure!(
        expected.bytes <= MAX_MANIFEST_BYTES as u64 && Stamp::of(file)? == *expected,
        "application data manifest changed"
    );
    let mut bytes = vec![0; expected.bytes as usize];
    file.read_exact_at(&mut bytes, 0)?;
    ensure!(
        Stamp::of(file)? == *expected,
        "application data manifest changed"
    );
    Ok(bytes)
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Object {
    device: u64,
    inode: u64,
}
impl Object {
    fn of(file: &File) -> Result<Self> {
        let m = file.metadata()?;
        Ok(Self {
            device: m.dev(),
            inode: m.ino(),
        })
    }
    fn at(path: &Path) -> Result<Self> {
        let m = fs::metadata(path)?;
        Ok(Self {
            device: m.dev(),
            inode: m.ino(),
        })
    }
}

pub struct Verified {
    process: ProcessReference,
    handle: seeddesk_wait::Process,
    root: File,
    root_object: Object,
    namespace: File,
    reference: Reference,
    manifest: Manifest,
    files: Vec<File>,
    uid: u32,
}

pub fn uid_record_matches(status: &str, uid: u32) -> bool {
    let mut lines = status.lines().filter_map(|line| line.strip_prefix("Uid:"));
    let Some(line) = lines.next() else {
        return false;
    };
    let values = line
        .split_whitespace()
        .map(str::parse::<u32>)
        .collect::<Result<Vec<_>, _>>();
    lines.next().is_none()
        && values.is_ok_and(|values| values.len() == 4 && values.iter().all(|value| *value == uid))
}

fn require_recipient_uid(pid: u32, uid: u32) -> Result<()> {
    let file = File::open(format!("/proc/{pid}/status"))?;
    let mut status = String::new();
    file.take(64 * 1024 + 1).read_to_string(&mut status)?;
    ensure!(
        status.len() <= 64 * 1024 && uid_record_matches(&status, uid),
        "application data recipient credentials differ from the data owner"
    );
    Ok(())
}

impl Verified {
    /// Pin the exact process, root and mount namespace, then prove every name
    /// resolves there to the staged object. The owner still checks executable,
    /// unique bus recipient, operation and activation authority independently.
    pub fn open(process: ProcessReference, reference: &Reference) -> Result<Self> {
        reference.validate()?;
        // The files are owner-readable only. Opening through somebody else's
        // root with the helper's credentials alone would not prove DAC access.
        // All four target UIDs must remain this helper account and every data
        // object (including the manifest) must belong to that account.
        // SAFETY: geteuid only reads account identity.
        let uid = unsafe { libc::geteuid() };
        ensure!(
            process.pid != 0
                && process.start_ticks != 0
                && process_facts::reference(
                    &PathBuf::from(format!("/proc/{}", process.pid)),
                    process.pid
                )? == Some(process),
            "application data recipient changed"
        );
        let handle = seeddesk_wait::Process::pin(process.pid)?
            .ok_or_else(|| anyhow::anyhow!("application data recipient ended"))?;
        require_recipient_uid(process.pid, uid)?;
        ensure!(
            reference.object.uid == uid,
            "application data owner differs from the recipient"
        );
        let root = process_root(process.pid)?;
        let root_object = Object::of(&root)?;
        let namespace = File::options()
            .read(true)
            .custom_flags(libc::O_PATH | libc::O_CLOEXEC)
            .open(format!("/proc/{}/ns/mnt", process.pid))?;
        let file = open_beneath(&root, &reference.path)?;
        let bytes = read_manifest(&file, &reference.object)?;
        ensure!(
            digest::sha256(&bytes) == reference.digest,
            "application data manifest digest changed"
        );
        let manifest = Manifest::decode(&bytes)?;
        ensure!(
            manifest.files.iter().all(|entry| entry.object.uid == uid),
            "application data owner differs from the recipient"
        );
        let files = manifest
            .files
            .iter()
            .map(|entry| {
                let file = open_beneath(&root, &entry.path)?;
                ensure!(
                    Stamp::of(&file)? == entry.object,
                    "application data object changed"
                );
                Ok(file)
            })
            .collect::<Result<Vec<_>>>()?;
        let result = Self {
            process,
            handle,
            root,
            root_object,
            namespace,
            reference: reference.clone(),
            manifest,
            files,
            uid,
        };
        result.revalidate()?;
        Ok(result)
    }

    pub fn for_self(reference: &Reference) -> Result<Self> {
        let pid = std::process::id();
        let process = process_facts::reference(&PathBuf::from(format!("/proc/{pid}")), pid)?
            .ok_or_else(|| anyhow::anyhow!("application data helper ended"))?;
        Self::open(process, reference)
    }

    pub fn revalidate(&self) -> Result<()> {
        require_recipient_uid(self.process.pid, self.uid)?;
        let process_root = PathBuf::from(format!("/proc/{}", self.process.pid));
        ensure!(
            process_facts::reference(&process_root, self.process.pid)? == Some(self.process)
                && !self.handle.ended()?
                && Object::at(&process_root.join("root"))? == self.root_object
                && Object::at(&process_root.join("ns/mnt"))? == Object::of(&self.namespace)?,
            "application data recipient view changed"
        );
        let manifest = open_beneath(&self.root, &self.reference.path)?;
        let bytes = read_manifest(&manifest, &self.reference.object)?;
        ensure!(
            digest::sha256(&bytes) == self.reference.digest,
            "application data manifest changed"
        );
        for (entry, file) in self.manifest.files.iter().zip(&self.files) {
            ensure!(
                Stamp::of(file)? == entry.object
                    && Stamp::of(&open_beneath(&self.root, &entry.path)?)? == entry.object,
                "application data object changed"
            );
        }
        // The namespace can change while resolving names, so check again.
        require_recipient_uid(self.process.pid, self.uid)?;
        ensure!(
            process_facts::reference(&process_root, self.process.pid)? == Some(self.process)
                && !self.handle.ended()?
                && Object::at(&process_root.join("root"))? == self.root_object
                && Object::at(&process_root.join("ns/mnt"))? == Object::of(&self.namespace)?,
            "application data recipient view changed"
        );
        Ok(())
    }

    #[cfg(test)]
    pub fn files(&self) -> &[File] {
        &self.files
    }
}
