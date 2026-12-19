//! Explicit external diagnostic bytes. Never Git or build graph inputs.

use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    ffi::CString,
    fs::{self, File, OpenOptions},
    io::{Read, Seek, Write},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    },
    path::{Component, Path},
};

pub const INPUTS_PATH: &str = "/tmp/seeddesk-diagnostic-inputs";
pub const SCRATCH_PATH: &str = "/tmp/seeddesk-diagnostic-scratch";
pub const INPUTS_ENV: &str = "SEEDDESK_DIAGNOSTIC_INPUTS";
pub const SCRATCH_ENV: &str = "SEEDDESK_DIAGNOSTIC_SCRATCH";
pub const MANIFEST_MAX_BYTES: usize = 65536;
const MAX_BYTES: u64 = 8_000_000;
const MAX_FILES: usize = 16;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DiagnosticInputFile {
    pub name: String,
    pub source: String,
    pub size_bytes: u64,
    pub sha256: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DiagnosticInputs {
    pub schema: u8,
    pub files: Vec<DiagnosticInputFile>,
}

fn relative(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 512
        && !value.contains('\0')
        && value
            .split('/')
            .all(|part| !matches!(part, "" | "." | ".."))
        && Path::new(value)
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
}

impl DiagnosticInputs {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.schema == 1 && (1..=MAX_FILES).contains(&self.files.len()),
            "diagnostic inputs require a version 1 manifest with 1 to 16 files"
        );
        let mut names = BTreeSet::new();
        let mut total = 0_u64;
        for file in &self.files {
            ensure!(
                !file.name.is_empty()
                    && file.name.len() <= 128
                    && file.name.as_bytes()[0].is_ascii_alphanumeric()
                    && file
                        .name
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
                    && file.name != "manifest.json"
                    && names.insert(&file.name),
                "diagnostic input names must be unique flat filenames; manifest.json is reserved"
            );
            ensure!(
                relative(&file.source),
                "diagnostic input sources must be below this chat's workspace"
            );
            ensure!(
                file.size_bytes <= MAX_BYTES
                    && file.sha256.len() == 64
                    && file
                        .sha256
                        .bytes()
                        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)),
                "diagnostic inputs require bounded sizes and lowercase SHA256 hashes"
            );
            total += file.size_bytes;
        }
        ensure!(
            total <= MAX_BYTES,
            "diagnostic inputs exceed the 8,000,000 byte aggregate limit"
        );
        Ok(())
    }

    pub fn manifest_sha256(&self) -> Result<String> {
        use std::collections::BTreeMap;
        let files = self
            .files
            .iter()
            .map(|file| {
                BTreeMap::from([
                    ("name", serde_json::json!(file.name)),
                    ("source", serde_json::json!(file.source)),
                    ("size_bytes", serde_json::json!(file.size_bytes)),
                    ("sha256", serde_json::json!(file.sha256)),
                ])
            })
            .collect::<Vec<_>>();
        let canonical = BTreeMap::from([
            ("files", serde_json::to_value(files)?),
            ("schema", serde_json::json!(self.schema)),
        ]);
        Ok(seeddesk_core::digest::hex(Sha256::digest(
            serde_json::to_vec(&canonical)?,
        )))
    }

    pub fn read(workspace: &Path, name: &str) -> Result<Self> {
        let bytes = read_below(workspace, name, MANIFEST_MAX_BYTES as u64)?;
        let manifest: Self =
            serde_json::from_slice(&bytes).context("read diagnostic input manifest")?;
        manifest.validate()?;
        Ok(manifest)
    }

    /// Freeze bytes before pool admission. Expected hashes survive restart;
    /// recovery refuses changed sources instead of repeating different input.
    pub fn snapshot(&self, workspace: &Path) -> Result<InputSnapshot> {
        self.validate()?;
        let mut files = Vec::new();
        for file in &self.files {
            let bytes = read_below(workspace, &file.source, file.size_bytes)?;
            ensure!(
                bytes.len() as u64 == file.size_bytes
                    && seeddesk_core::digest::hex(Sha256::digest(&bytes)) == file.sha256,
                "diagnostic input {} does not match its size and SHA256",
                file.name
            );
            files.push((file.name.clone(), sealed(INPUT_NAME, &bytes)?));
        }
        let manifest = serde_json::to_vec(self)?;
        files.push(("manifest.json".to_owned(), sealed(INPUT_NAME, &manifest)?));
        Ok(InputSnapshot { files })
    }
}

pub struct InputSnapshot {
    pub files: Vec<(String, File)>,
}

/// Scratch lives in the broker's private state, outside all repository roots.
/// Its only sandbox alias is the fixed scratch path. The namespace/process
/// lease must have ended before reclaiming an interrupted run's directory.
pub fn reclaim_scratch(private_state: &Path, identity: &str) -> Result<()> {
    let parent = private_state.join("diagnostic-scratch").join(identity);
    if !parent.try_exists()? {
        return Ok(());
    }
    scratch_parent(private_state, identity)?;
    for entry in fs::read_dir(parent)? {
        let entry = entry?;
        ensure!(
            entry.file_name().to_string_lossy().starts_with("run-"),
            "unexpected diagnostic scratch entry"
        );
        // remove_dir_all never follows symlinks. A sandbox cannot rename its
        // mount root, reach this parent or change its directory entries.
        remove_scratch_tree(&entry.path())?;
    }
    Ok(())
}

fn scratch_parent(private_state: &Path, identity: &str) -> Result<std::path::PathBuf> {
    ensure!(
        crate::is_chat_identity(identity),
        "diagnostic scratch requires a chat identity"
    );
    let store = private_state.join("diagnostic-scratch");
    ensure_private_directory(&store)?;
    let parent = store.join(identity);
    ensure_private_directory(&parent)?;
    Ok(parent)
}

fn ensure_private_directory(parent: &Path) -> Result<()> {
    match fs::DirBuilder::new().mode(0o700).create(parent) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error).context("create private diagnostic scratch store"),
    }
    let metadata = fs::symlink_metadata(parent)?;
    ensure!(
        metadata.is_dir()
            && !metadata.file_type().is_symlink()
            && metadata.uid() == unsafe { libc::geteuid() }
            && metadata.mode() & 0o777 == 0o700,
        "diagnostic scratch store must be an owned private real directory"
    );
    Ok(())
}

fn remove_scratch_tree(root: &Path) -> Result<()> {
    let mut pending = vec![root.to_path_buf()];
    while let Some(path) = pending.pop() {
        let metadata = fs::symlink_metadata(&path)?;
        if metadata.is_dir() {
            fs::set_permissions(&path, fs::Permissions::from_mode(0o700))?;
            for entry in fs::read_dir(path)? {
                pending.push(entry?.path());
            }
        }
    }
    if fs::symlink_metadata(root)?.is_dir() {
        fs::remove_dir_all(root)?;
    } else {
        fs::remove_file(root)?;
    }
    Ok(())
}

pub struct DiagnosticScratch(tempfile::TempDir);

impl DiagnosticScratch {
    pub fn path(&self) -> &Path {
        self.0.path()
    }
    pub fn clear(&self) -> Result<()> {
        if self.path().try_exists()? {
            remove_scratch_tree(self.path())?;
        }
        Ok(())
    }
}

impl Drop for DiagnosticScratch {
    fn drop(&mut self) {
        let _ = self.clear();
    }
}

/// The kind of a disk's filesystem (ext4), which a test's scratch names.
const TESTED_FILESYSTEM: u64 = 0xef53;

pub fn scratch(private_state: &Path, identity: &str) -> Result<DiagnosticScratch> {
    let parent = scratch_parent(private_state, identity)?;
    let descriptor = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&parent)?;
    let mut observed = std::mem::MaybeUninit::<libc::statfs>::uninit();
    ensure!(
        unsafe { libc::fstatfs(descriptor.as_raw_fd(), observed.as_mut_ptr()) } == 0,
        "inspect diagnostic scratch filesystem: {}",
        std::io::Error::last_os_error()
    );
    let observed = unsafe { observed.assume_init() };
    // A sealed test keeps every file in memory, so a broker it runs could
    // never take inputs. The kinds refused here are `scratch_on`'s to judge,
    // and its own test hands it each of them.
    let filesystem = if cfg!(test) {
        TESTED_FILESYSTEM
    } else {
        (observed.f_type as u64) & u64::from(u32::MAX)
    };
    scratch_on(private_state, identity, filesystem)
}

fn scratch_on(private_state: &Path, identity: &str, filesystem: u64) -> Result<DiagnosticScratch> {
    ensure!(
        !matches!(filesystem, 0x01021994 | 0x858458f6 | 0x65735546),
        "diagnostic scratch requires a local disk-backed filesystem, not tmpfs, ramfs or FUSE"
    );
    Ok(DiagnosticScratch(
        tempfile::Builder::new()
            .prefix("run-")
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in(scratch_parent(private_state, identity)?)?,
    ))
}

/// What `/proc` calls a diagnostic input.
const INPUT_NAME: &std::ffi::CStr = c"seeddesk-diagnostic-input";

pub(crate) fn sealed(name: &std::ffi::CStr, bytes: &[u8]) -> Result<File> {
    // Anonymous and sealed: no workspace alias, host staging file or crash
    // cleanup debt. Bubblewrap closes its inherited copies after binding.
    let descriptor =
        unsafe { libc::memfd_create(name.as_ptr(), libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING) };
    ensure!(
        descriptor >= 0,
        "create anonymous sealed file: {}",
        std::io::Error::last_os_error()
    );
    let mut file = unsafe { File::from_raw_fd(descriptor) };
    file.write_all(bytes)?;
    file.rewind()?;
    let result = unsafe {
        libc::fcntl(
            file.as_raw_fd(),
            libc::F_ADD_SEALS,
            libc::F_SEAL_WRITE | libc::F_SEAL_GROW | libc::F_SEAL_SHRINK | libc::F_SEAL_SEAL,
        )
    };
    ensure!(
        result == 0,
        "seal anonymous file: {}",
        std::io::Error::last_os_error()
    );
    Ok(file)
}

/// Resolve every component from an open workspace descriptor, refusing links,
/// special files, hardlinks, host escape and mutation, including same-size writes.
fn read_below(workspace: &Path, name: &str, maximum: u64) -> Result<Vec<u8>> {
    read_below_observed(workspace, name, maximum, || {})
}

fn read_below_observed(
    workspace: &Path,
    name: &str,
    maximum: u64,
    after_read: impl FnOnce(),
) -> Result<Vec<u8>> {
    ensure!(
        relative(name),
        "diagnostic input path must be relative to this chat's workspace"
    );
    let mut directory = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(workspace)?;
    let parts: Vec<_> = name.split('/').collect();
    for (index, part) in parts.iter().enumerate() {
        let last = index + 1 == parts.len();
        let part = CString::new(*part)?;
        let descriptor = unsafe {
            libc::openat(
                directory.as_raw_fd(),
                part.as_ptr(),
                libc::O_RDONLY
                    | libc::O_NOFOLLOW
                    | libc::O_CLOEXEC
                    | libc::O_NONBLOCK
                    | if last { 0 } else { libc::O_DIRECTORY },
            )
        };
        ensure!(
            descriptor >= 0,
            "open diagnostic input {name}: {}",
            std::io::Error::last_os_error()
        );
        let file = unsafe { File::from_raw_fd(descriptor) };
        if !last {
            directory = file;
            continue;
        }
        let before = file.metadata()?;
        ensure!(
            before.is_file()
                && before.nlink() == 1
                && before.uid() == unsafe { libc::geteuid() }
                && before.len() <= maximum,
            "diagnostic input {name} must be an owned bounded regular file without hardlinks"
        );
        let mut bytes = Vec::new();
        (&file).take(maximum + 1).read_to_end(&mut bytes)?;
        after_read();
        let after = file.metadata()?;
        let identity = |metadata: &fs::Metadata| {
            (
                metadata.dev(),
                metadata.ino(),
                metadata.len(),
                metadata.mtime(),
                metadata.mtime_nsec(),
                metadata.ctime(),
                metadata.ctime_nsec(),
                metadata.nlink(),
            )
        };
        ensure!(
            bytes.len() as u64 <= maximum && identity(&before) == identity(&after),
            "diagnostic input {name} changed while it was read"
        );
        // Reopen the name through the pinned parent to reject replacement too.
        let current = unsafe {
            libc::openat(
                directory.as_raw_fd(),
                part.as_ptr(),
                libc::O_PATH | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        ensure!(
            current >= 0,
            "diagnostic input {name} disappeared while it was read"
        );
        let current = unsafe { File::from_raw_fd(current) };
        ensure!(
            identity(&current.metadata()?) == identity(&after),
            "diagnostic input {name} was replaced while it was read"
        );
        return Ok(bytes);
    }
    unreachable!("relative paths are nonempty")
}

#[cfg(test)]
#[path = "diagnostic_inputs_tests.rs"]
mod tests;
