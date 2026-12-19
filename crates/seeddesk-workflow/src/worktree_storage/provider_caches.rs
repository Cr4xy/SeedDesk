//! Rebuildable caches a provider keeps in an archived chat's retained home.
//!
//! Each entry names one provider's exact path; nothing is chosen by pattern.
//! Every new chat's home starts without these paths and its provider creates
//! them, so a provider that finds one missing on Restore fetches it again the
//! way it does in a new chat. The conversation, the databases and their
//! journals, credentials, configuration, installed plugins and every other
//! entry stay exactly as they are. Callers hold the archive authority that
//! [`super::catalogs::slim_archived_provider_state`] describes.

use super::catalogs::{child, pinned};
use anyhow::{bail, ensure, Context, Result};
use std::{
    ffi::{CStr, CString, OsStr, OsString},
    fs::{self, File},
    io,
    os::{
        fd::AsRawFd,
        unix::{ffi::OsStrExt, fs::MetadataExt},
    },
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shape {
    Directory,
    File,
}

struct Cache {
    /// The start of the model directory's name, which is its context key:
    /// the backend's name, a colon and the provider's model.
    provider: &'static str,
    /// The path below the model directory, by `/`-separated real directories.
    path: &'static str,
    shape: Shape,
}

const CACHES: [Cache; 3] = [
    // Claude Code official plugin marketplace clone: when missing, Claude Code logs a
    // missing/corrupted cache and re-clones from `plugins/known_marketplaces.json`; enabled plugins
    // run from Mutator's read-only `plugins/cache` mount.
    Cache {
        provider: "claude:",
        path: "plugins/marketplaces/claude-plugins-official",
        shape: Shape::Directory,
    },
    // Codex fetched model list, valid only per client version and short TTL ("models cache: cache
    // is stale", "cache version mismatch", "no usable cache entry"); re-fetched automatically when
    // absent.
    Cache {
        provider: "codex:",
        path: "models_cache.json",
        shape: Shape::File,
    },
    // Codex's listing of its apps server's tools, one file per account
    // identity, which it lists from the server again when absent.
    Cache {
        provider: "codex:",
        path: "cache/codex_apps_tools",
        shape: Shape::Directory,
    },
];

/// Chat-level staging folder unseen by providers: caches are moved here in one rename and emptied
/// here so a partial pass never leaves half a cache in a restored provider.
pub(super) const REMOVAL_DIRECTORY: &str = ".seeddesk-cache-removal";

// Bounds are on metadata work. A marketplace clone holds about 900 entries.
const MAX_MODELS: usize = 256;
const MAX_TREE_ENTRIES: usize = 65_536;
const MAX_TREE_DEPTH: usize = 64;

fn c_name(name: &[u8]) -> Result<CString> {
    CString::new(name).context("provider cache name holds a NUL byte")
}

/// The entry `name` in `directory`, without following a link at it.
fn entry_status(directory: &File, name: &CStr) -> Result<Option<libc::stat>> {
    let mut status = std::mem::MaybeUninit::<libc::stat>::uninit();
    let result = unsafe {
        libc::fstatat(
            directory.as_raw_fd(),
            name.as_ptr(),
            status.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    if result != 0 {
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::NotFound {
            return Ok(None);
        }
        return Err(error).context("inspect provider cache entry");
    }
    Ok(Some(unsafe { status.assume_init() }))
}

fn unlink_entry(directory: &File, name: &CStr, flags: libc::c_int) -> Result<()> {
    if unsafe { libc::unlinkat(directory.as_raw_fd(), name.as_ptr(), flags) } != 0 {
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::NotFound {
            return Err(error).context("remove provider cache entry");
        }
    }
    Ok(())
}

fn kind_of(mode: libc::mode_t) -> &'static str {
    match mode & libc::S_IFMT {
        libc::S_IFREG => "file",
        libc::S_IFDIR => "directory",
        libc::S_IFLNK => "symbolic link",
        libc::S_IFIFO => "named pipe",
        libc::S_IFSOCK => "socket",
        libc::S_IFCHR | libc::S_IFBLK => "device",
        _ => "entry of unknown type",
    }
}

/// The model directories of a chat whose name says which provider owns them.
/// Everything else at the chat level, links included, is never entered.
pub(super) fn provider_models(chat: &File) -> Result<Vec<(String, File)>> {
    let mut models = Vec::new();
    for (scanned, entry) in fs::read_dir(pinned(chat))?.enumerate() {
        ensure!(
            scanned < MAX_MODELS,
            "provider state holds more entries than a chat has models; left as it is"
        );
        let entry = entry?;
        let Some(name) = entry.file_name().to_str().map(ToOwned::to_owned) else {
            continue;
        };
        if name.starts_with('.') || !entry.file_type()?.is_dir() {
            continue;
        }
        if let Some(directory) = child(chat, name.as_ref(), true)? {
            models.push((name, directory));
        }
    }
    models.sort_by(|left, right| left.0.cmp(&right.0));
    Ok(models)
}

/// The real directory holding a listed path's last component, if every
/// directory on the way exists.
fn parent_of(model: &File, path: &str) -> Result<Option<(File, CString)>> {
    let mut components = path.split('/').collect::<Vec<_>>();
    let leaf = components.pop().context("empty provider cache path")?;
    let mut directory = model.try_clone()?;
    for component in components {
        match child(&directory, component.as_ref(), true)? {
            Some(next) => directory = next,
            None => return Ok(None),
        }
    }
    Ok(Some((directory, c_name(leaf.as_bytes())?)))
}

enum Found {
    Absent,
    Expected,
    Unexpected(String),
}

fn inspect(parent: &File, leaf: &CStr, shape: Shape) -> Result<Found> {
    let Some(status) = entry_status(parent, leaf)? else {
        return Ok(Found::Absent);
    };
    let kind = status.st_mode & libc::S_IFMT;
    let owned = status.st_uid == unsafe { libc::geteuid() };
    let expected = owned
        && match shape {
            Shape::File => kind == libc::S_IFREG && status.st_nlink == 1,
            Shape::Directory => kind == libc::S_IFDIR,
        };
    if expected {
        return Ok(Found::Expected);
    }
    let wanted = match shape {
        Shape::File => "a file with one name",
        Shape::Directory => "a directory",
    };
    Ok(Found::Unexpected(if !owned {
        format!("it belongs to another user, not {wanted} of this user's")
    } else if kind == libc::S_IFREG && shape == Shape::File {
        format!("it is a file with {} names, not {wanted}", status.st_nlink)
    } else {
        format!("it is a {}, not {wanted}", kind_of(status.st_mode))
    }))
}

fn left_alone(model: &str, cache: &Cache, why: &str) -> String {
    format!(
        "left the provider cache {model}/{} in place: {why}",
        cache.path
    )
}

/// Whether a pass would remove something: a listed cache in its expected
/// shape, or a removal an earlier pass left unfinished. A listed path holding
/// anything else is an error that names it.
pub(super) fn present(chat: &File) -> Result<bool> {
    if entry_status(chat, &c_name(REMOVAL_DIRECTORY.as_bytes())?)?.is_some() {
        return Ok(true);
    }
    let mut found = false;
    let mut problems = Vec::new();
    for (model, directory) in provider_models(chat)? {
        for cache in CACHES
            .iter()
            .filter(|cache| model.starts_with(cache.provider))
        {
            let Some((parent, leaf)) = parent_of(&directory, cache.path)? else {
                continue;
            };
            match inspect(&parent, &leaf, cache.shape)? {
                Found::Absent => {}
                Found::Expected => found = true,
                Found::Unexpected(why) => problems.push(left_alone(&model, cache, &why)),
            }
        }
    }
    if !problems.is_empty() {
        bail!("{}", problems.join("; "));
    }
    Ok(found)
}

/// Remove allow-listed caches of expected shape and finish prior removals, returning removed count;
/// unexpected entries at listed paths are left alone and reported after the rest finishes.
pub(super) fn remove(chat: &File) -> Result<usize> {
    let device = chat.metadata()?.dev();
    let mut removed = 0;
    let mut problems = Vec::new();
    // Whether something in the removal folder could not be removed; the
    // folder is then left for the next pass, which reports it again.
    let mut stuck = false;
    if let Err(error) = empty_removal_directory(chat, device) {
        stuck = true;
        problems.push(format!("{error:#}"));
    }
    for (model, directory) in provider_models(chat)? {
        for (index, cache) in CACHES.iter().enumerate() {
            if !model.starts_with(cache.provider) {
                continue;
            }
            let result = (|| -> Result<bool> {
                let Some((parent, leaf)) = parent_of(&directory, cache.path)? else {
                    return Ok(false);
                };
                match inspect(&parent, &leaf, cache.shape)? {
                    Found::Absent => Ok(false),
                    Found::Unexpected(why) => bail!("{}", left_alone(&model, cache, &why)),
                    Found::Expected if cache.shape == Shape::File => {
                        unlink_entry(&parent, &leaf, 0)?;
                        Ok(true)
                    }
                    Found::Expected => {
                        let removal = removal_directory(chat)?;
                        let name = c_name(format!("{model}.{index}").as_bytes())?;
                        rename_out(&parent, &leaf, &removal, &name)?;
                        if let Err(error) = remove_tree(&removal, &name, device, 0, &mut 0) {
                            stuck = true;
                            problems.push(format!("{error:#}"));
                        }
                        Ok(true)
                    }
                }
            })();
            match result {
                Ok(true) => removed += 1,
                Ok(false) => {}
                Err(error) => problems.push(format!("{error:#}")),
            }
        }
    }
    if !stuck {
        if let Err(error) = empty_removal_directory(chat, device) {
            problems.push(format!("{error:#}"));
        }
    }
    if !problems.is_empty() {
        bail!("{}", problems.join("; "));
    }
    Ok(removed)
}

fn removal_directory(chat: &File) -> Result<File> {
    let name = c_name(REMOVAL_DIRECTORY.as_bytes())?;
    if unsafe { libc::mkdirat(chat.as_raw_fd(), name.as_ptr(), 0o700) } != 0 {
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::AlreadyExists {
            return Err(error).context("create the provider cache removal folder");
        }
    }
    child(chat, REMOVAL_DIRECTORY.as_ref(), true)?.context("provider cache removal folder vanished")
}

/// Move a cache directory out of the provider's home in one step, never over
/// anything already at the destination.
fn rename_out(parent: &File, leaf: &CStr, removal: &File, name: &CStr) -> Result<()> {
    let result = unsafe {
        libc::renameat2(
            parent.as_raw_fd(),
            leaf.as_ptr(),
            removal.as_raw_fd(),
            name.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if result != 0 {
        return Err(io::Error::last_os_error())
            .context("move a provider cache out of the provider's home");
    }
    Ok(())
}

fn empty_removal_directory(chat: &File, device: u64) -> Result<()> {
    let Some(removal) = child(chat, REMOVAL_DIRECTORY.as_ref(), true)? else {
        return Ok(());
    };
    ensure!(
        removal.metadata()?.dev() == device,
        "the provider cache removal folder is on another filesystem; left in place"
    );
    let mut budget = 0;
    let names = list(&removal, &mut budget)?;
    for name in names {
        remove_entry(&removal, &c_name(name.as_bytes())?, device, 0, &mut budget)?;
    }
    unlink_entry(
        chat,
        &c_name(REMOVAL_DIRECTORY.as_bytes())?,
        libc::AT_REMOVEDIR,
    )
}

fn list(directory: &File, budget: &mut usize) -> Result<Vec<OsString>> {
    let mut names = Vec::new();
    for entry in fs::read_dir(pinned(directory))? {
        *budget += 1;
        ensure!(
            *budget <= MAX_TREE_ENTRIES,
            "a provider cache holds more entries than any cache this removes; left in place"
        );
        names.push(entry?.file_name());
    }
    Ok(names)
}

fn remove_entry(
    directory: &File,
    name: &CStr,
    device: u64,
    depth: usize,
    budget: &mut usize,
) -> Result<()> {
    let Some(status) = entry_status(directory, name)? else {
        return Ok(());
    };
    match status.st_mode & libc::S_IFMT {
        libc::S_IFDIR => remove_tree(directory, name, device, depth + 1, budget),
        // Unlinking a link removes the link, never what it names.
        libc::S_IFREG | libc::S_IFLNK => unlink_entry(directory, name, 0),
        _ => bail!(
            "a removed provider cache holds a {} at {}; left in place",
            kind_of(status.st_mode),
            String::from_utf8_lossy(name.to_bytes())
        ),
    }
}

/// Empty and remove one directory already outside the provider's home,
/// entering only real directories on the same filesystem.
fn remove_tree(
    parent: &File,
    name: &CStr,
    device: u64,
    depth: usize,
    budget: &mut usize,
) -> Result<()> {
    ensure!(
        depth <= MAX_TREE_DEPTH,
        "a removed provider cache is nested deeper than any cache; left in place"
    );
    let Some(directory) = child(parent, OsStr::from_bytes(name.to_bytes()), true)? else {
        return Ok(());
    };
    ensure!(
        directory.metadata()?.dev() == device,
        "a removed provider cache crosses into another filesystem; left in place"
    );
    for entry in list(&directory, budget)? {
        remove_entry(
            &directory,
            &c_name(entry.as_bytes())?,
            device,
            depth,
            budget,
        )?;
    }
    unlink_entry(parent, name, libc::AT_REMOVEDIR)
}

#[cfg(test)]
#[path = "provider_caches_tests.rs"]
mod tests;
