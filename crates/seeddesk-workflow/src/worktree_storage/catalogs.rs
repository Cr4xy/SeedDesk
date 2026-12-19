//! The disposable and foldable parts of an archived chat's retained native
//! provider state: downloaded plugin catalogs here, the provider caches in
//! `provider_caches`, and unfinished database journals in `journal_fold`.
//! Callers hold the chat owner, process-exclusion and workspace-lifecycle
//! claims and check current archive/restore intent. Neither discovery nor a
//! missing PID grants permission to delete. No profile directory or
//! conversation is retired here.

use super::artifacts::validate_identity;
use anyhow::{ensure, Context, Result};
use std::{
    ffi::CString,
    fs::{self, File, OpenOptions},
    io,
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{
            ffi::OsStrExt,
            fs::{MetadataExt, OpenOptionsExt},
        },
    },
    path::{Component, Path, PathBuf},
};

// Bounds are on metadata work, never catalog bytes. An ordinary pass unlinks
// at most this many snapshots; the remaining leaves retain their own discovery.
const MAX_REMOVALS: usize = 64;
const MAX_ENTRIES: usize = 8192;

pub(super) fn pinned(directory: &File) -> PathBuf {
    // descriptor-path: in-process every caller lists or opens below this process's own pinned
    // directory
    PathBuf::from(format!("/proc/self/fd/{}", directory.as_raw_fd()))
}

pub(super) fn child(parent: &File, name: &std::ffi::OsStr, owned: bool) -> Result<Option<File>> {
    let name = CString::new(name.as_bytes())?;
    #[allow(clippy::disallowed_methods)]
    // host-open: O_DIRECTORY opens only a folder, which never waits
    let fd = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::NotFound {
            return Ok(None);
        }
        return Err(error).context("open real catalog storage directory");
    }
    let directory = unsafe { File::from_raw_fd(fd) };
    ensure!(
        !owned || directory.metadata()?.uid() == unsafe { libc::geteuid() },
        "catalog storage is not owned by this user"
    );
    Ok(Some(directory))
}

pub(super) fn chat_directory(common: &Path, identity: &str) -> Result<Option<File>> {
    validate_identity(identity)?;
    ensure!(
        common.is_absolute(),
        "catalog storage path must be absolute"
    );
    #[allow(clippy::disallowed_methods)]
    // host-open: O_DIRECTORY opens only a folder, which never waits
    let mut directory = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open("/")?;
    // Open every ancestor without following links; subsequent lookups use only
    // pinned descriptors, so renaming a parent cannot redirect an unlink.
    for component in common.components() {
        match component {
            Component::RootDir => {}
            Component::Normal(name) => match child(&directory, name, false)? {
                Some(next) => directory = next,
                None => return Ok(None),
            },
            _ => anyhow::bail!("catalog storage path must be normalized"),
        }
    }
    ensure!(
        directory.metadata()?.uid() == unsafe { libc::geteuid() },
        "common Git directory is not owned by this user"
    );
    for name in ["seeddesk", "mutator-provider-state", identity] {
        match child(&directory, name.as_ref(), true)? {
            Some(next) => directory = next,
            None => return Ok(None),
        }
    }
    Ok(Some(directory))
}

fn visit(common: &Path, identity: &str, mut leaf: impl FnMut(&Path) -> Result<bool>) -> Result<()> {
    let Some(chat) = chat_directory(common, identity)? else {
        return Ok(());
    };
    let mut scanned = 0;
    let mut first_error = None;
    for model in fs::read_dir(pinned(&chat))? {
        scanned += 1;
        ensure!(
            scanned <= MAX_ENTRIES,
            "catalog metadata scan limit reached; remaining state retained"
        );
        let model = model?;
        // Unknown non-directories, including links, are never followed.
        if !model.file_type()?.is_dir() {
            continue;
        }
        let result = (|| -> Result<bool> {
            let Some(mut directory) = child(&chat, &model.file_name(), true)? else {
                return Ok(false);
            };
            for name in ["cache", "remote_plugin_catalog"] {
                match child(&directory, name.as_ref(), true)? {
                    Some(next) => directory = next,
                    None => return Ok(false),
                }
            }
            for entry in fs::read_dir(pinned(&directory))? {
                scanned += 1;
                ensure!(
                    scanned <= MAX_ENTRIES,
                    "catalog metadata scan limit reached; remaining state retained"
                );
                let entry = entry?;
                if !entry.file_name().as_bytes().ends_with(b".json") {
                    continue;
                }
                let metadata = match fs::symlink_metadata(entry.path()) {
                    Ok(metadata) => metadata,
                    Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                    Err(error) => return Err(error).context("inspect catalog leaf"),
                };
                if metadata.is_file()
                    && metadata.uid() == unsafe { libc::geteuid() }
                    && metadata.nlink() == 1
                    && leaf(&entry.path())?
                {
                    return Ok(true);
                }
            }
            Ok(false)
        })();
        match result {
            Ok(true) => return Ok(()),
            Ok(false) => {}
            Err(error) => {
                if first_error.is_none() {
                    first_error = Some(error);
                }
            }
        }
    }
    match first_error {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

/// Discovery is independent of placement records, checkouts, Git registration,
/// and other artifacts. Unknown entries and native history are never opened.
pub fn remote_plugin_catalogs_present(common: &Path, identity: &str) -> Result<bool> {
    let mut present = false;
    visit(common, identity, |_| {
        present = true;
        Ok(true)
    })?;
    Ok(present)
}

/// Unlink only owned, single-link regular `*.json` leaves in each model's
/// exact `cache/remote_plugin_catalog` directory. The caller supplies archive
/// authority. A partial pass preserves every directory and restoration record.
pub fn clear_remote_plugin_catalogs(common: &Path, identity: &str) -> Result<usize> {
    let mut removed = 0;
    visit(common, identity, |path| {
        match fs::remove_file(path) {
            Ok(()) => removed += 1,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error).context("unlink archived remote plugin catalog"),
        }
        Ok(removed >= MAX_REMOVALS)
    })?;
    Ok(removed)
}

/// Reports whether an archived chat has catalogs, rebuildable caches, or an unfinished DB journal
/// to reclaim, reading only metadata. Unexpected cache entry types and unsafe journal folds return
/// errors so reapers surface them.
pub fn archived_provider_state_reclaimable(common: &Path, identity: &str) -> Result<bool> {
    if remote_plugin_catalogs_present(common, identity)? {
        return Ok(true);
    }
    let Some(chat) = chat_directory(common, identity)? else {
        return Ok(false);
    };
    super::journal_fold::refuse_after_failure(&chat)?;
    Ok(super::provider_caches::present(&chat)? || super::journal_fold::present(&chat)?)
}

/// Refuse to let a provider use a chat's state while a journal fold of one of
/// its databases is unfinished: only the archive reapers, under the chat's
/// claims, may finish or undo it. The error names the folder for the person.
pub fn refuse_unfinished_journal_fold(common: &Path, identity: &str) -> Result<()> {
    // Provider state exists only under a valid chat identity.
    if validate_identity(identity).is_err() {
        return Ok(());
    }
    let chat = common
        .join("seeddesk")
        .join("mutator-provider-state")
        .join(identity);
    let folder = chat.join(super::journal_fold::FOLD_DIRECTORY);
    match fs::symlink_metadata(&folder) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(error).context("inspect the chat's provider state for an unfinished fold")
        }
        Ok(_) => {}
    }
    // A record beside the folder is the explanation a pass wrote for the
    // person, saying what to do; without one, a pass is folding or was
    // stopped, and the next pass finishes or writes such a record.
    let record = chat.join(super::journal_fold::FAILURE_RECORD);
    let mut text = String::new();
    #[allow(clippy::disallowed_methods)]
    // host-open: the fold's failure record at the top of the chat's provider-state folder, which no sandbox mounts
    let explained = match File::open(&record) {
        Ok(file) => io::Read::read_to_string(&mut io::Read::take(file, 16 * 1024), &mut text)
            .map(|_| true)
            .unwrap_or(false),
        Err(_) => false,
    };
    let text = if explained {
        format!(
            "This chat cannot be restored or started yet. {}",
            text.trim()
        )
    } else {
        format!(
            "This chat cannot be restored or started yet: a cleanup pass was folding the \
             journal of one of its provider databases and has not finished, and the safety copy \
             it took is in {}. Keep the chat archived (archive it again if it is not): the next \
             cleanup pass finishes the fold, or puts the copy back, or explains here what a \
             person must look at.",
            folder.display()
        )
    };
    Err(anyhow::Error::new(RestoreRefused(text)))
}

/// Why a chat may not be restored or handed to a provider yet. Restore and
/// the archive reapers' settling of a queued Restore recognise it, so a
/// refused Restore is consumed and reported rather than applied.
#[derive(Debug)]
pub struct RestoreRefused(pub String);

impl std::fmt::Display for RestoreRefused {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for RestoreRefused {}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProviderStateSlimming {
    pub caches_removed: usize,
    pub journals_folded: usize,
}

impl ProviderStateSlimming {
    pub fn progressed(self) -> bool {
        self.caches_removed > 0 || self.journals_folded > 0
    }
}

/// Removes rebuildable provider caches and folds a bounded byte count of unfinished DB journals
/// (check [`archived_provider_state_reclaimable`] for more), leaving conversations and other files
/// untouched. Caller must hold owner, process-exclusion, and lifecycle claims with archive settled,
/// chat archived, and integration/repair excluded.
pub fn slim_archived_provider_state(
    common: &Path,
    identity: &str,
) -> Result<ProviderStateSlimming> {
    let Some(chat) = chat_directory(common, identity)? else {
        return Ok(ProviderStateSlimming::default());
    };
    super::journal_fold::refuse_after_failure(&chat)?;
    let caches = super::provider_caches::remove(&chat);
    // The chat directory was opened through pinned real directories; SQLite
    // opens by name and refuses any link on the way (`SQLITE_OPEN_NOFOLLOW`).
    let path = common
        .join("seeddesk")
        .join("mutator-provider-state")
        .join(identity);
    let journals =
        super::journal_fold::fold(&chat, &path, super::journal_fold::MAX_FOLD_BYTES_PER_PASS);
    match (caches, journals) {
        (Ok(caches_removed), Ok(journals_folded)) => Ok(ProviderStateSlimming {
            caches_removed,
            journals_folded,
        }),
        (Err(error), Ok(_)) | (Ok(_), Err(error)) => Err(error),
        (Err(caches), Err(journals)) => Err(caches.context(format!("{journals:#}"))),
    }
}

#[cfg(test)]
#[path = "catalogs_tests.rs"]
mod tests;
